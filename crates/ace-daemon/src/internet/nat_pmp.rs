//! TCP leases for RFC 6886 gateways. portmapper 0.20.3 releases NAT-PMP
//! leases using UDP opcode 1 even when the mapping is TCP. Keep this path
//! separate so turning off ACE never deletes an unrelated UDP mapping.
use anyhow::{Context, Result, ensure};
use netwatch::interfaces::HomeRouter;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;
use tokio::{net::UdpSocket, time::timeout};

pub(super) struct Lease {
    socket: UdpSocket,
    port: u16,
    external: u16,
}
impl Lease {
    pub async fn connect(port: u16) -> Result<Self> {
        let gateway = HomeRouter::new().context("No gateway")?.gateway;
        ensure!(gateway.is_ipv4(), "No IPv4 gateway");
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        socket.connect((gateway, 5351)).await?;
        Ok(Self {
            socket,
            port,
            external: 0,
        })
    }

    fn map_request(&self, suggestion: u16, seconds: u32) -> [u8; 12] {
        let mut packet = [0; 12];
        packet[1] = 2; // TCP
        packet[4..6].copy_from_slice(&self.port.to_be_bytes());
        packet[6..8].copy_from_slice(&suggestion.to_be_bytes());
        packet[8..].copy_from_slice(&seconds.to_be_bytes());
        packet
    }

    async fn exchange<const N: usize>(&self, request: &[u8]) -> Result<[u8; N]> {
        let mut bytes = [0; 32];
        for ms in [250, 500, 1000] {
            self.socket.send(request).await?;
            if let Ok(result) =
                timeout(Duration::from_millis(ms), self.socket.recv(&mut bytes)).await
            {
                let len = result?;
                ensure!(
                    len == N && bytes[..4] == [0, 128 + request[1], 0, 0],
                    "Invalid gateway reply"
                );
                return Ok(bytes[..N].try_into().expect("checked NAT-PMP length"));
            }
        }
        anyhow::bail!("No NAT-PMP response")
    }

    pub async fn renew(&mut self) -> Result<(SocketAddrV4, Duration)> {
        let addr = self.exchange::<12>(&[0, 0]).await?;
        let ip = Ipv4Addr::new(addr[8], addr[9], addr[10], addr[11]);
        if !super::external_v4(ip) {
            // Carrier NAT. Do not open a port on the inner router.
            return Ok((SocketAddrV4::new(ip, 0), Duration::from_secs(60)));
        }
        let suggested = if self.external == 0 {
            self.port
        } else {
            self.external
        };
        let reply = self
            .exchange::<16>(&self.map_request(suggested, 7200))
            .await?;
        let port = u16::from_be_bytes([reply[10], reply[11]]);
        let lifetime = u32::from_be_bytes(reply[12..16].try_into().unwrap());
        ensure!(
            reply[8..10] == self.port.to_be_bytes() && port != 0 && lifetime > 1,
            "Invalid TCP lease"
        );
        self.external = port;
        Ok((
            SocketAddrV4::new(ip, port),
            Duration::from_secs(u64::from(lifetime / 2)),
        ))
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if self.external != 0 {
            let _ = self.socket.try_send(&self.map_request(0, 0));
        }
    }
}
