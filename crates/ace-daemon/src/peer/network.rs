//! One socket per advertised interface, including when the app and host
//! reached the rendezvous service over different networks.
use anyhow::{Context, Result, ensure};
use ipnet::Ipv4Net;
use netwatch::interfaces::{IpNet, State};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    task::Poll,
    time::Duration,
};
use str0m::{Candidate, Rtc};
use tokio::{io::ReadBuf, net::UdpSocket, time::timeout};

pub(super) struct Sockets {
    bound: Vec<(SocketAddr, UdpSocket)>,
    // Invitations and explicitly LAN-only sessions check both directions.
    lan: Option<Vec<Ipv4Net>>,
    peer: Option<Ipv4Addr>,
}

fn private_lan(net: &Ipv4Net) -> bool {
    net.prefix_len() <= 30 && net.network().is_private() && net.broadcast().is_private()
}

// Enforce the observed UDP path on both directions, even on an ICE
// re-nomination. An advertised SDP address is not proof of locality.
fn on_link(nets: &[Ipv4Net], local: IpAddr, remote: IpAddr) -> bool {
    let (IpAddr::V4(local), IpAddr::V4(remote)) = (local, remote) else {
        return false;
    };
    nets.iter().any(|n| {
        n.addr() == local && n.contains(&remote) && remote != n.network() && remote != n.broadcast()
    })
}

// Keep a predictable, already permitted UDP path opt-in. It must never
// silently widen to other addresses, routed peers or unrelated ports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LanUdp {
    local: SocketAddrV4,
    last: u16,
    peer: Option<Ipv4Addr>,
}

impl LanUdp {
    pub(crate) fn parse(bind: Option<&str>, peer: Option<&str>) -> Result<Option<Self>> {
        let Some(bind) = bind else {
            ensure!(peer.is_none(), "ACE_WEB_LAN_PEER requires ACE_WEB_LAN_UDP");
            return Ok(None);
        };
        let (first, end) = bind
            .split_once('-')
            .map_or((bind, None), |(a, b)| (a, Some(b)));
        let local: SocketAddrV4 = first.parse().context("Expected private IPv4:port")?;
        let last = end.map(str::parse).transpose()?.unwrap_or(local.port());
        ensure!(
            local.ip().is_private()
                && local.port() >= 1024
                && last >= local.port()
                && last - local.port() < 16,
            "Use a private IPv4 address and 1–16 consecutive UDP ports above 1023"
        );
        let peer = peer.map(str::parse::<Ipv4Addr>).transpose()?;
        if let Some(remote) = peer {
            ensure!(
                remote.is_private() && remote != *local.ip(),
                "Expected another private IPv4 address"
            );
        }
        Ok(Some(Self { local, last, peer }))
    }

    pub(crate) fn description(&self) -> String {
        let mut path = self.local.to_string();
        if self.last != self.local.port() {
            path.push_str(&format!("-{}", self.last));
        }
        if let Some(peer) = self.peer {
            path.push_str(&format!(" · Only {peer}"));
        }
        path
    }

    fn eligible(&self, nets: &[Ipv4Net], ip: IpAddr) -> bool {
        ip == IpAddr::V4(*self.local.ip())
            && on_link(nets, ip, self.peer.map(IpAddr::V4).unwrap_or(ip))
    }
}

// Only these non-sensitive failures are returned to a verified peer.
// Raw socket errors and local interface details stay on the computer.
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectionIssue {
    NoLan,
    LanUnavailable,
    UdpBusy,
    UdpUnavailable,
    AtCapacity,
}

impl std::fmt::Display for ConnectionIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WebRTC connection unavailable ({self:?})")
    }
}

impl std::error::Error for ConnectionIssue {}

// These are ordering hints only. Never add an address based on its name.
// A VPN or Ethernet default route can coexist with a usable Wi-Fi LAN.
fn priority(name: &str, default: Option<&str>) -> u8 {
    if Some(name) == default {
        return 0;
    }
    let name = name.to_ascii_lowercase();
    if ["wl", "wi-fi", "wifi"].iter().any(|p| name.starts_with(p)) {
        1
    } else if ["br-", "docker", "veth", "virbr", "podman", "cni", "lxcbr"]
        .iter()
        .any(|p| name.starts_with(p))
    {
        3
    } else {
        2
    }
}

struct Interfaces {
    addrs: Vec<IpAddr>,
    lan: Option<Vec<Ipv4Net>>,
}

impl Interfaces {
    async fn collect(local_only: bool, pin: Option<LanUdp>) -> Self {
        let state = State::new().await;
        let mut lan = (local_only || pin.is_some()).then(Vec::new);
        let mut ranks = std::collections::HashMap::<IpAddr, u8>::new();
        for iface in state.interfaces.values().filter(|i| i.is_up()) {
            let rank = priority(iface.name(), state.default_route_interface.as_deref());
            for net in iface.addrs() {
                ranks
                    .entry(net.addr())
                    .and_modify(|r| *r = (*r).min(rank))
                    .or_insert(rank);
                if let Some(nets) = &mut lan
                    && let IpNet::V4(v4) = net
                    && private_lan(&v4)
                {
                    nets.push(v4);
                }
            }
        }
        let mut addrs = state.local_addresses.regular;
        addrs.dedup();
        addrs.retain(|ip| {
            !ip.is_loopback()
                && lan.as_ref().is_none_or(|nets| {
                    on_link(nets, *ip, *ip) && pin.is_none_or(|p| p.eligible(nets, *ip))
                })
        });
        addrs.sort_by_key(|ip| ranks.get(ip).copied().unwrap_or(2));
        Self { addrs, lan }
    }
}

pub(crate) async fn preferred_lan(pin: Option<LanUdp>) -> Option<IpAddr> {
    Interfaces::collect(true, pin)
        .await
        .addrs
        .into_iter()
        .next()
}

async fn bind_udp(ip: IpAddr, pin: Option<LanUdp>) -> std::io::Result<UdpSocket> {
    let ports = pin.map_or(0..=0, |p| p.local.port()..=p.last);
    let last = *ports.end();
    for port in ports {
        match UdpSocket::bind(SocketAddr::new(ip, port)).await {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && port < last => continue,
            result => return result,
        }
    }
    unreachable!("validated nonempty UDP range")
}

impl Sockets {
    pub fn single(socket: UdpSocket) -> Result<Self> {
        Ok(Self {
            bound: vec![(socket.local_addr()?, socket)],
            lan: None,
            peer: None,
        })
    }

    pub async fn gather(
        rtc: &mut Rtc,
        stun: Option<SocketAddr>,
        local_only: bool,
        pin: Option<LanUdp>,
    ) -> Result<Self> {
        let Interfaces { mut addrs, lan } = Interfaces::collect(local_only, pin).await;
        // Do not let the STUN route reintroduce a filtered address.
        ensure!(
            lan.is_none() || stun.is_none(),
            "STUN disabled for local sessions"
        );
        if lan.is_some() && addrs.is_empty() {
            return Err(if pin.is_some() {
                ConnectionIssue::LanUnavailable
            } else {
                ConnectionIssue::NoLan
            }
            .into());
        }
        let route = if let Some(addr) = stun {
            default_ip(addr).await.ok()
        } else {
            None
        };
        if let Some(ip) = route {
            addrs.retain(|a| *a != ip);
            addrs.insert(0, ip);
        }
        let mut sockets = Vec::new();
        for ip in addrs {
            if sockets.len() == 12 {
                break;
            }
            if ip.is_loopback() {
                continue;
            }
            let socket = match bind_udp(ip, pin).await {
                Ok(socket) => socket,
                Err(e) if pin.is_some() && e.kind() == std::io::ErrorKind::AddrInUse => {
                    return Err(ConnectionIssue::UdpBusy.into());
                }
                Err(_) => continue,
            };
            let addr = socket.local_addr()?;
            let Ok(candidate) = Candidate::host(addr, "udp") else {
                continue;
            };
            rtc.add_local_candidate(candidate);
            if let Some(server) = stun
                && Some(ip) == route
                && let Ok(Ok(mapped)) =
                    timeout(Duration::from_millis(900), binding(&socket, server)).await
                && addr != mapped
                && let Ok(candidate) = Candidate::server_reflexive(mapped, addr, "udp")
            {
                rtc.add_local_candidate(candidate);
            }
            sockets.push((addr, socket));
        }
        if sockets.is_empty() {
            return Err(ConnectionIssue::UdpUnavailable.into());
        }
        Ok(Self {
            bound: sockets,
            lan,
            peer: pin.and_then(|p| p.peer),
        })
    }

    pub fn permits(&self, local: SocketAddr, remote: SocketAddr) -> bool {
        self.peer.is_none_or(|peer| remote.ip() == IpAddr::V4(peer))
            && self
                .lan
                .as_ref()
                .is_none_or(|nets| on_link(nets, local.ip(), remote.ip()))
    }

    pub async fn send(&self, src: SocketAddr, dst: SocketAddr, data: &[u8]) -> Result<()> {
        if !self.permits(src, dst) {
            return Ok(());
        }
        let (_, socket) = self
            .bound
            .iter()
            .find(|(addr, _)| *addr == src)
            .context("Unknown ICE interface")?;
        // One unreachable path shouldn't kill ICE on other interfaces.
        if let Err(e) = socket.send_to(data, dst).await
            && self.bound.len() == 1
            && !matches!(
                e.kind(),
                std::io::ErrorKind::NetworkUnreachable | std::io::ErrorKind::HostUnreachable
            )
        {
            return Err(e.into());
        }
        Ok(())
    }

    pub async fn receive(
        &self,
        buf: &mut [u8],
    ) -> std::io::Result<(usize, SocketAddr, SocketAddr)> {
        std::future::poll_fn(|cx| {
            let mut buf = ReadBuf::new(buf);
            for (addr, socket) in &self.bound {
                if let Poll::Ready(src) = socket.poll_recv_from(cx, &mut buf) {
                    return Poll::Ready(src.map(|s| (buf.filled().len(), s, *addr)));
                }
            }
            Poll::Pending
        })
        .await
    }
}

async fn default_ip(server: SocketAddr) -> Result<IpAddr> {
    let probe = UdpSocket::bind(if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await?;
    probe.connect(server).await?;
    Ok(probe.local_addr()?.ip())
}

// RFC 8489 unauthenticated Binding, only to the configured service's
// address. str0m's ICE parser requires MESSAGE-INTEGRITY for ICE checks.
async fn binding(socket: &UdpSocket, server: SocketAddr) -> Result<SocketAddr> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut req = [0; 20];
    req[..8].copy_from_slice(&[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
    SystemRandom::new()
        .fill(&mut req[8..])
        .map_err(|_| anyhow::anyhow!("No random source"))?;
    socket.send_to(&req, server).await?;
    let mut buf = [0; 1024];
    loop {
        let (n, from) = socket.recv_from(&mut buf).await?;
        if from == server
            && let Some(mapped) = parse_binding(&req, &buf[..n])
        {
            return Ok(mapped);
        }
    }
}

fn parse_binding(req: &[u8; 20], resp: &[u8]) -> Option<SocketAddr> {
    if resp.len() < 20
        || resp[..2] != [1, 1]
        || resp[4..20] != req[4..]
        || resp.len() != 20 + u16::from_be_bytes([resp[2], resp[3]]) as usize
    {
        return None;
    }
    let mut attrs = &resp[20..];
    while attrs.len() >= 4 {
        let len = u16::from_be_bytes([attrs[2], attrs[3]]) as usize;
        let body = attrs.get(4..4 + len)?;
        if attrs[..2] == [0, 0x20] && (len == 8 || len == 20) {
            let port = u16::from_be_bytes([body[2] ^ req[4], body[3] ^ req[5]]);
            let mut ip = [0; 16];
            for (i, b) in body[4..].iter().enumerate() {
                ip[i] = b ^ req[i + 4]
            }
            let addr = match (body[1], len) {
                (1, 8) => IpAddr::from([ip[0], ip[1], ip[2], ip[3]]),
                (2, 20) => IpAddr::from(ip),
                _ => return None,
            };
            return (port != 0).then_some(SocketAddr::new(addr, port));
        }
        attrs = attrs.get(4 + len.next_multiple_of(4)..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefer_default_and_wireless_over_bridges() {
        let mut ifaces = vec!["br-test"; 16];
        ifaces.extend(["wlp2s0", "Wi-Fi", "en0", "eth0"]);
        ifaces.sort_by_key(|name| priority(name, Some("eth0")));
        assert_eq!(&ifaces[..4], &["eth0", "wlp2s0", "Wi-Fi", "en0"]);
        assert!(priority("wlan0", None) < priority("docker0", None));
        assert!(priority("eth0", None) < priority("virbr1", None));
    }

    #[test]
    fn fixed_udp_requires_bounded_private_endpoints() {
        assert_eq!(LanUdp::parse(None, None).unwrap(), None);
        assert!(LanUdp::parse(None, Some("192.168.1.5")).is_err());
        for bind in [
            "",
            "0.0.0.0:3000",
            "127.0.0.1:3000",
            "8.8.8.8:5000",
            "[::]:9000",
            "10.0.0.1:0",
            "10.0.0.1:1023",
            "10.0.0.1:3000-2999",
            "10.0.0.1:3000-3016",
            "10.0.0.1:65535-65536",
            "10.0.0.1:3000-",
        ] {
            assert!(LanUdp::parse(Some(bind), None).is_err(), "{bind}");
        }
        let local = Some("192.168.8.7:65520-65535");
        for peer in ["192.168.8.7", "example.org", "8.8.8.8", "::1"] {
            assert!(LanUdp::parse(local, Some(peer)).is_err());
        }
        let lan = ["192.168.8.7/24".parse().unwrap()];
        let ip = IpAddr::from([192, 168, 8, 7]);
        for peer in ["192.168.8.0", "192.168.8.255", "192.168.9.1"] {
            assert!(
                !LanUdp::parse(local, Some(peer))
                    .unwrap()
                    .unwrap()
                    .eligible(&lan, ip)
            );
        }
        let pin = LanUdp::parse(local, Some("192.168.8.8")).unwrap().unwrap();
        assert!(pin.eligible(&lan, ip));
        assert!(!pin.eligible(&lan, IpAddr::from([192, 168, 8, 6])));
        assert!(!pin.eligible(&[], ip));
        let sockets = Sockets {
            bound: vec![],
            lan: Some(lan.to_vec()),
            peer: pin.peer,
        };
        let addr = SocketAddr::new(ip, 65520);
        assert!(sockets.permits(addr, "192.168.8.8:4521".parse().unwrap()));
        assert!(!sockets.permits(addr, "192.168.8.9:4521".parse().unwrap()));
    }

    #[test]
    fn invitation_requires_an_actual_local_subnet() {
        let lan = "192.168.8.7/23".parse::<Ipv4Net>().unwrap();
        assert!(private_lan(&lan));
        for prefix in ["100.64.2.2/24", "8.8.8.8/24", "10.1.2.3/7", "10.1.2.3/32"] {
            assert!(!private_lan(&prefix.parse().unwrap()));
        }
        let local = IpAddr::V4(lan.addr());
        assert!(on_link(&[lan], local, "192.168.9.45".parse().unwrap()));
        for ip in [
            "192.168.10.7",
            "192.168.8.0",
            "192.168.9.255",
            "::1",
            "10.0.1.1",
        ] {
            assert!(!on_link(&[lan], local, ip.parse().unwrap()));
        }
        assert!(!on_link(&[lan], "192.168.9.9".parse().unwrap(), local));
        assert!(!on_link(&[], local, local));
    }

    #[test]
    fn binding_requires_matching_transaction_and_length() {
        let req = [0; 20];
        let mut msg = vec![0; 20];
        msg[..4].copy_from_slice(&[1, 1, 0, 12]);
        msg.extend_from_slice(&[0, 32, 0, 8, 0, 1, 1, 2, 10, 0, 0, 4]);
        assert_eq!(
            parse_binding(&req, &msg),
            Some("10.0.0.4:258".parse().unwrap())
        );
        for n in 0..msg.len() {
            assert_eq!(parse_binding(&req, &msg[..n]), None)
        }
        msg[10] = 1;
        assert_eq!(parse_binding(&req, &msg), None);
    }
}
