//! Direct Android transport. One pinned TLS connection carries authentication,
//! RPC and events. Never expose HTTP, cookies, static content or local admin.
mod nat_pmp;

use crate::{
    chats::{App, Error, bad, internal},
    peer::{
        Call, EventQueue, Focus, Inbound, MAX_READS, MAX_WAITING, dispatch, pop_next_read,
        should_deliver_event,
    },
    server::user_routes,
    state::AppState,
};
use ace_core::{
    ace_home,
    auth::{generate_token, hash_token, pairing_info},
};
use ace_protocol::{PairingInfo, ServerEvent};
use anyhow::{Context, Result, ensure};
use axum::{Json, extract::State};
use bytes::Bytes;
use futures_util::{
    SinkExt, StreamExt,
    future::{AbortHandle, abortable},
    stream::FuturesUnordered,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::Write,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    num::NonZeroU16,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    },
};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

#[derive(Default, Clone, Serialize)]
pub struct Status {
    pub enabled: bool,
    managed: bool,
    endpoint: Option<String>,
    local: Option<String>,
    port: u16,
    message: String,
    #[serde(skip)]
    pin: String,
    interface: Option<String>,
    #[serde(skip)]
    connections: Arc<parking_lot::Mutex<Connections>>,
}

// Count only authenticated, live sockets. In particular, a successful router
// lease tells us nothing about a host firewall or the phone's path to us.
#[derive(Default, Clone, Serialize)]
struct Connections {
    private: usize,
    public: usize,
}

struct Connected {
    counts: Arc<parking_lot::Mutex<Connections>>,
    public: bool,
}

fn is_public_peer(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => external_v4(v4),
        IpAddr::V6(v6) => {
            (v6.segments()[0] & 0xe000) == 0x2000 && v6.segments()[..2] != [0x2001, 0x0db8]
        }
    }
}

impl Connected {
    fn register(state: &AppState, peer: IpAddr) -> Self {
        let counts = state.internet.lock().connections.clone();
        let public = is_public_peer(peer);
        if public {
            counts.lock().public += 1;
        } else {
            counts.lock().private += 1;
        }
        Self { counts, public }
    }
}

impl Drop for Connected {
    fn drop(&mut self) {
        if self.public {
            self.counts.lock().public -= 1;
        } else {
            self.counts.lock().private -= 1;
        }
    }
}

#[derive(Serialize)]
pub struct Report {
    #[serde(flatten)]
    listener: Status,
    platform: &'static str,
    application: Option<PathBuf>,
    firewall: &'static str,
    connections: Connections,
}

fn report(state: &AppState) -> Report {
    let listener = state.internet.lock().clone();
    let connections = listener.connections.lock().clone();
    // Only the loopback admin UI can read this. No privileged commands or
    // firewall changes are performed by the daemon.
    let firewall = if cfg!(target_os = "linux") {
        if fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|file| {
            file.lines()
                .any(|line| line.trim().eq_ignore_ascii_case("ENABLED=yes"))
        }) {
            "ufw"
        } else if Path::new("/run/firewalld.pid").exists() || Path::new("/run/firewalld").is_dir() {
            "firewalld"
        } else {
            "unknown"
        }
    } else {
        "unknown"
    };
    Report {
        listener,
        connections,
        platform: std::env::consts::OS,
        firewall,
        application: if cfg!(target_os = "macos") {
            std::env::current_exe().ok()
        } else {
            None
        },
    }
}

#[derive(Deserialize)]
pub struct Setup {
    endpoint: Option<String>,
}

pub async fn setup(State(s): App, Json(req): Json<Setup>) -> Result<Json<Report>, Error> {
    let mut tasks = s.internet_task.lock().await;
    if s.internet.lock().managed {
        return Err(bad(
            "This connection is managed by the daemon launch settings",
        ));
    }
    let config = ace_home().join("internet-endpoint");
    if let Some(host) = req.endpoint {
        if tasks.is_some() {
            return Err(bad(
                "Turn off the existing listener before changing endpoints.",
            ));
        }
        let task = listen(s.clone(), &host, None, false).await.map_err(bad)?;
        if let Err(e) = fs::write(config, host) {
            task.abort();
            let _ = task.await;
            *s.internet.lock() = Status::default();
            return Err(internal(e));
        }
        *tasks = Some(task);
    } else {
        if let Err(e) = fs::remove_file(config)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(internal(e));
        }
        if let Some(task) = tasks.take() {
            task.abort();
            let _ = task.await;
        }
        *s.internet.lock() = Status::default();
    }
    Ok(Json(report(&s)))
}
pub async fn init(
    state: Arc<AppState>,
    value: Option<String>,
    bind: Option<SocketAddr>,
    local: bool,
) -> Result<()> {
    if !local {
        ensure!(
            value.is_none(),
            "Use a loopback HTTP listener with internet mode."
        );
        state.internet.lock().managed = true;
        return Ok(());
    }
    let task = if let Some(value) = value {
        Some(listen(state.clone(), &value, bind, true).await?)
    } else if let Ok(host) = fs::read_to_string(ace_home().join("internet-endpoint")) {
        match listen(state.clone(), host.trim(), None, false).await {
            Ok(task) => Some(task),
            Err(e) => {
                state.internet.lock().message = format!("Could not start internet access. {e}");
                None
            }
        }
    } else {
        None
    };
    *state.internet_task.lock().await = task;
    Ok(())
}

pub async fn status(State(s): App) -> Json<Report> {
    Json(report(&s))
}

pub async fn pair(State(s): App) -> Result<Json<PairingInfo>, Error> {
    let cfg = s.internet.lock().clone();
    let remote = cfg.endpoint.ok_or_else(|| {
        bad("No public endpoint is configured. Check internet access under Host.")
    })?;
    let token = generate_token();
    let mut url = url::Url::parse("ace://direct").expect("static URL");
    url.query_pairs_mut()
        .append_pair("endpoint", &remote)
        .append_pair("pin", &cfg.pin);
    if let Some(local) = cfg.local.filter(|l| l != &remote) {
        url.query_pairs_mut().append_pair("local", &local);
    }
    url.set_fragment(Some(&format!("pair={token}")));
    let info = pairing_info(url.into(), token, vec![], None);
    s.store
        .issue_invite(&invite_hash(&info.token), info.expires_at.timestamp())
        .map_err(internal)?;
    Ok(Json(info))
}
fn invite_hash(value: &str) -> String {
    hash_token(&format!("ace-tls-invite:{value}"))
}
fn device_hash(value: &str) -> String {
    hash_token(&format!("ace-tls-device:{value}"))
}

#[derive(Serialize, Deserialize)]
struct Identity {
    cert: Vec<u8>,
    key: Vec<u8>,
}
fn identity(path: &Path) -> Result<(TlsAcceptor, String)> {
    if !path.try_exists()? {
        let signed = rcgen::generate_simple_self_signed(vec!["ace.invalid".into()])?;
        let id = Identity {
            cert: signed.cert.der().to_vec(),
            key: signed.signing_key.serialize_der(),
        };
        let tmp = path.with_extension(uuid::Uuid::new_v4().to_string());
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(&serde_json::to_vec(&id)?)?;
        file.sync_all()?;
        drop(file);
        let result = fs::hard_link(&tmp, path);
        fs::remove_file(&tmp)?;
        if let Err(e) = result
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
    }
    let id: Identity = serde_json::from_slice(&fs::read(path)?)?;
    let pin = hex::encode(Sha256::digest(&id.cert));
    let provider = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider();
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(id.cert)],
            PrivatePkcs8KeyDer::from(id.key).into(),
        )?;
    Ok((TlsAcceptor::from(Arc::new(config)), pin))
}

fn endpoint(s: &str) -> Result<String> {
    let addr = s
        .parse::<axum::http::uri::Authority>()
        .context("Use auto or a hostname and port, e.g. home.example.org:7443")?;
    let port = addr
        .port_u16()
        .filter(|p| *p != 0)
        .context("Specify the public TCP port")?;
    let host = addr.host();
    ensure!(
        !s.contains('@')
            && !host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)),
        "Invalid internet host"
    );
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        ensure!(
            !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback(),
            "Use the externally reachable address"
        );
    } else {
        ensure!(
            !host.contains(['[', ']', ':']) && !host.eq_ignore_ascii_case("localhost"),
            "Invalid internet host"
        );
    }
    Ok(format!("{host}:{port}"))
}
fn external_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !(a == 100 && (64..=127).contains(&b))
        && !(a == 198 && (18..=19).contains(&b))
        && a != 0
        && a < 224
}
// A connected UDP socket selects a route without sending a packet.
fn route(v6: bool) -> Option<IpAddr> {
    let sock = UdpSocket::bind(if v6 { "[::]:0" } else { "0.0.0.0:0" }).ok()?;
    sock.connect(if v6 {
        "[2001:db8::1]:80"
    } else {
        "192.0.2.1:80"
    })
    .ok()?;
    Some(sock.local_addr().ok()?.ip())
}

struct Lease(portmapper::Client);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.deactivate();
        // The client's last handle aborts its worker. Keep it alive to
        // let the queued PCP or UPnP release reach the gateway.
        let client = self.0.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(client);
        });
    }
}

async fn automatic(state: Arc<AppState>, bound: SocketAddr) {
    let port = NonZeroU16::new(bound.port()).expect("listener bound");
    let auto = portmapper::Client::new(portmapper::Config {
        protocol: portmapper::Protocol::Tcp,
        enable_nat_pmp: false,
        ..Default::default()
    });
    let _lease = Lease(auto.clone());
    let mut changes = auto.watch_external_address();
    let mut pmp: Option<nat_pmp::Lease> = None;
    let mut pmp_address = None;
    let mut renew = tokio::time::Instant::now();
    let mut timer = tokio::time::interval(Duration::from_secs(30));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer.tick().await;
    loop {
        let v4 = route(false).and_then(|ip| match ip {
            IpAddr::V4(v) if external_v4(v) => Some(SocketAddr::new(ip, port.get())),
            _ => None,
        });
        let v6 = route(true)
            .filter(|ip| {
                matches!(ip,IpAddr::V6(v) if v.segments()[0]&0xe000==0x2000) && bound.is_ipv6()
            })
            .map(|ip| SocketAddr::new(ip, port.get()));
        let current = *changes.borrow_and_update();
        if current.is_none() && v4.is_none() && renew <= tokio::time::Instant::now() {
            if pmp.is_none() {
                pmp = nat_pmp::Lease::connect(port.get()).await.ok();
            }
            if let Some(lease) = pmp.as_mut() {
                match lease.renew().await {
                    Ok((addr, delay)) => {
                        pmp_address = Some(addr);
                        renew = tokio::time::Instant::now() + delay;
                    }
                    Err(_) => {
                        pmp = None;
                        pmp_address = None;
                    }
                }
            }
        }
        let mapped = current.or(pmp_address);
        let public = mapped.filter(|m| external_v4(*m.ip())).map(SocketAddr::V4);
        let remote = v4.or(public).or(v6);
        {
            let mut cfg = state.internet.lock();
            cfg.message = if public.is_some() {
                "Router mapping active. Test the internet link from mobile data."
            } else if remote.is_some() {
                "Public interface detected. Test the internet link from mobile data."
            } else if mapped.is_some() {
                "Your router has a private WAN address. Check for double NAT or carrier NAT. A public address is required."
            } else {
                "Waiting for your router. If no mapping appears, turn this off and set up a public address with a forwarded TCP port."
            }
            .to_owned();
            let next = remote.map(|a| a.to_string());
            if cfg.endpoint != next {
                tracing::info!("Internet endpoint changed. {}", cfg.message);
            }
            cfg.endpoint = next;
        }
        if mapped.is_none() && v4.is_none() {
            // Probe first so PCP-only gateways are discovered.
            let _ = timeout(Duration::from_secs(6), auto.probe()).await;
            auto.update_local_port(port);
        }
        tokio::select! {
            _=timer.tick()=>{},
            _=tokio::time::sleep_until(renew), if pmp_address.is_some() && v4.is_none() && current.is_none()=>{},
            result=changes.changed()=>if result.is_err(){return},
        }
    }
}

async fn listen(
    state: Arc<AppState>,
    value: &str,
    bind: Option<SocketAddr>,
    managed: bool,
) -> Result<JoinHandle<()>> {
    let manual = if value == "auto" {
        None
    } else {
        Some(endpoint(value)?)
    };
    if manual.is_none() {
        ensure!(
            bind.is_none_or(|b| b.ip().is_unspecified()),
            "Automatic mapping requires a wildcard TLS listener"
        );
    }
    ensure!(
        bind.is_none_or(|b| b.port() != state.port),
        "Direct TLS and HTTP need separate ports"
    );
    let listener = match bind {
        Some(a) => TcpListener::bind(a).await?,
        None => match TcpListener::bind("[::]:7443").await {
            Ok(l) => l,
            Err(_) => TcpListener::bind("0.0.0.0:7443").await?,
        },
    };
    let bound = listener.local_addr()?;
    ensure!(
        bound.port() != state.port,
        "Direct TLS and HTTP need separate ports"
    );
    let (tls, pin) = identity(&ace_home().join("internet-identity.json"))?;
    let ip = if bound.ip().is_unspecified() {
        route(false)
    } else {
        Some(bound.ip())
    };
    let local = ip
        .filter(|ip| matches!(ip,IpAddr::V4(a) if a.is_private()))
        .map(|a| SocketAddr::new(a, bound.port()).to_string());
    let auto = manual.is_none();
    let interface = if cfg!(target_os = "linux") && bound.ip().is_unspecified() {
        timeout(
            Duration::from_secs(1),
            netwatch::interfaces::default_route_interface(),
        )
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    *state.internet.lock() = Status {
        enabled: true,
        managed,
        endpoint: manual,
        connections: Default::default(),
        interface,
        local,
        port: bound.port(),
        pin,
        message: if auto {
            "Looking for a public address and a compatible router…"
        } else {
            "Manual address. Test the connection with your phone on mobile data."
        }
        .into(),
    };
    tracing::info!(
        "Direct TLS listening on {bound}. Pair from Host on localhost or run ace pair --internet."
    );
    Ok(tokio::spawn(async move {
        let mut sessions = JoinSet::new();
        let map = async {
            if auto {
                automatic(state.clone(), bound).await;
            }
            std::future::pending::<()>().await;
        };
        tokio::pin!(map);
        loop {
            tokio::select! {
                _=&mut map=>break,
                _=sessions.join_next(), if !sessions.is_empty()=>{},
                result=listener.accept()=>{
                    let Ok((stream,_))=result else{tokio::time::sleep(Duration::from_secs(1)).await;continue};
                    if sessions.len()>=24{continue;}
                    let (tls,state)=(tls.clone(),state.clone());
                    sessions.spawn(async move{
                        // Incoming frames can contain credentials. Keep them out of logs.
                        let _=session(state,tls,stream).await;
                    });
                }
            }
        }
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    v: u8,
    device: String,
    invite: Option<String>,
}

fn authenticate(store: &ace_core::store::AceStore, login: Login) -> Result<Option<String>> {
    ensure!(
        login.v == 1
            && login.device.len() == 64
            && login.device.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid login"
    );
    let key = device_hash(&login.device);
    if store.device_valid(&key) {
        return Ok(Some(key));
    }
    if let Some(token) = login.invite
        && token.len() == 48
        && store.redeem(&invite_hash(&token), &key, "Android · Direct TLS")?
    {
        return Ok(Some(key));
    }
    Ok(None)
}

async fn session(state: Arc<AppState>, tls: TlsAcceptor, tcp: TcpStream) -> Result<()> {
    tcp.set_nodelay(true)?;
    let peer = tcp.peer_addr()?.ip();
    let mut changes = state.device_changes.subscribe();
    let (mut socket, login) = timeout(Duration::from_secs(8), async {
        let stream = tls.accept(tcp).await?;
        let mut socket = LengthDelimitedCodec::builder()
            .max_frame_length(1024)
            .new_framed(stream);
        let first = socket.next().await.context("No login")??;
        let login = serde_json::from_slice(&first)?;
        Ok::<_, anyhow::Error>((socket, login))
    })
    .await??;
    let Some(key) = authenticate(&state.store, login)? else {
        timeout(
            Duration::from_secs(3),
            socket.send(Bytes::from_static(br#"{"denied":true}"#)),
        )
        .await??;
        return Ok(());
    };
    // Keep receive allocations small even when a history page is large.
    let stream = socket.into_inner();
    let (reader, writer) = tokio::io::split(stream);
    let recv = LengthDelimitedCodec::builder()
        .max_frame_length(512 * 1024)
        .new_read(reader);
    let mut send = LengthDelimitedCodec::builder()
        .max_frame_length(16 * 1024 * 1024 + 1024)
        .new_write(writer);
    let events = state.events.subscribe();
    let hello = ServerEvent::Hello {
        version: env!("CARGO_PKG_VERSION").into(),
        hardware: state.hardware.clone(),
        voice: state.voice.config(),
        transport_controls: true,
    };
    let routes = user_routes()
        .layer(axum::Extension(crate::pairing::Access(Some(key.clone()))))
        .with_state(state.clone());

    let session = async {
        send.send(Bytes::from_static(br#"{"ready":true}"#)).await?;
        let _connected = Connected::register(&state, peer);
        send.send(Bytes::from(serde_json::to_vec(&hello)?)).await?;
        exchange(recv, send, routes, events, || {
            state.store.device_valid(&key)
        })
        .await
    };
    tokio::pin!(session);
    loop {
        ensure!(state.store.device_valid(&key), "Revoked");
        tokio::select! {
            biased;
            _=changes.changed()=>continue,
            result=&mut session=>return result,
        }
    }
}

async fn exchange(
    mut recv: FramedRead<impl tokio::io::AsyncRead + Unpin, LengthDelimitedCodec>,
    mut send: FramedWrite<impl tokio::io::AsyncWrite + Unpin, LengthDelimitedCodec>,
    routes: axum::Router,
    mut events: tokio::sync::broadcast::Receiver<ServerEvent>,
    authorized: impl Fn() -> bool,
) -> Result<()> {
    // A model lookup, history long poll or TTS request can take seconds.
    // RPC IDs let those replies arrive later. Keep writes inline and ordered,
    // reserve read slots for chat navigation, support cancellation/focus, and
    // drop all queued work with the session on disconnect or revocation.
    let mut reads = FuturesUnordered::new();
    let mut active_reads: HashMap<u32, AbortHandle> = HashMap::new();
    let mut active_heavy: usize = 0;
    let mut waiting: VecDeque<Call> = VecDeque::new();
    let mut event_queue = EventQueue::default();
    let mut focus: Option<Focus> = None;
    loop {
        while reads.len() < MAX_READS {
            let Some(call) = pop_next_read(&mut waiting, active_heavy) else {
                break;
            };
            ensure!(authorized(), "Revoked");
            let id = call.id;
            let heavy = call.is_heavy();
            if heavy {
                active_heavy += 1;
            }
            let routes_clone = routes.clone();
            let (fut, handle) = abortable(async move { dispatch(routes_clone, call).await });
            active_reads.insert(id, handle);
            reads.push(async move { (id, heavy, fut.await) });
        }
        let payload = if let Some(event) = event_queue.pop_front() {
            serde_json::to_vec(&event)?
        } else {
            tokio::select! {
                frame = recv.next(), if waiting.len() < MAX_WAITING => {
                    let Some(frame) = frame else { break };
                    match serde_json::from_slice::<Inbound>(&frame?)? {
                        Inbound::Focus { focus: next_focus } => {
                            event_queue.prune_for_focus(&next_focus);
                            focus = Some(next_focus);
                            continue;
                        }
                        Inbound::Cancel { cancel } => {
                            waiting.retain(|c| c.id != cancel);
                            if let Some(handle) = active_reads.remove(&cancel) {
                                handle.abort();
                            }
                            continue;
                        }
                        Inbound::Call(call) => {
                            if call.independent_read() {
                                waiting.push_back(call);
                                continue;
                            }
                            ensure!(authorized(), "Revoked");
                            dispatch(routes.clone(), call).await?
                        }
                    }
                }
                Some((id, heavy, outcome)) = reads.next(), if !reads.is_empty() => {
                    if heavy {
                        active_heavy = active_heavy.saturating_sub(1);
                    }
                    let still_active = active_reads.remove(&id).is_some();
                    match outcome {
                        Ok(reply) => {
                            let bytes = reply?;
                            if still_active {
                                bytes
                            } else {
                                continue;
                            }
                        }
                        Err(_) => continue,
                    }
                }
                evt = events.recv() => {
                    match evt {
                        Ok(event) => {
                            if should_deliver_event(&event, focus.as_ref()) {
                                event_queue.push(event);
                            }
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::debug!("Direct TLS event stream lagged by {skipped} events; resyncing");
                            event_queue.on_lagged();
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        };
        timeout(Duration::from_secs(15), send.send(Bytes::from(payload))).await??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_decisions_pass_slow_reads_and_keep_write_order() {
        use axum::routing::{get, post};
        use serde_json::{Value, json};
        use tokio::sync::Notify;

        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let slow = {
            let started = started.clone();
            let release = release.clone();
            move || async move {
                started.notify_one();
                release.notified().await;
                Json(json!({"done":true}))
            }
        };
        let decide = |Json(body): Json<Value>| async move {
            if body["answer_to"] == 1 {
                tokio::task::yield_now().await;
            }
            Json(body)
        };
        let routes = axum::Router::new()
            .route("/api/providers/test/models", get(slow.clone()))
            .route("/api/voice/speak", post(slow.clone()))
            .route("/api/chats/test/messages", get(slow).post(decide));
        let (_events, rx) = tokio::sync::broadcast::channel(4);
        let (server, client) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(server);
        let pump = exchange(
            LengthDelimitedCodec::builder().new_read(reader),
            LengthDelimitedCodec::builder().new_write(writer),
            routes,
            rx,
            || true,
        );
        let client = async move {
            let mut socket = LengthDelimitedCodec::builder().new_framed(client);
            let send = |id, method: &str, path: &str| {
                Bytes::from(
                    json!({"id":id, "method":method, "path":path, "body":{"answer_to":id}})
                        .to_string(),
                )
            };
            for (method, path) in [
                ("GET", "providers/test/models"),
                ("POST", "voice/speak"),
                ("GET", "chats/test/messages?wait_ms=20000"),
            ] {
                socket.send(send(10, method, path)).await?;
                started.notified().await;
                for id in [1, 2] {
                    socket.send(send(id, "POST", "chats/test/messages")).await?;
                }
                for id in [1, 2] {
                    let reply: Value = serde_json::from_slice(&socket.next().await.unwrap()?)?;
                    assert_eq!(
                        reply,
                        json!({"id":id, "status":200, "body":{"answer_to":id}})
                    );
                }
                release.notify_one();
                let reply: Value = serde_json::from_slice(&socket.next().await.unwrap()?)?;
                assert_eq!(reply["id"], 10);
            }
            // Disconnect with an outstanding read. The session must exit
            // without waiting for that read or carrying it into a reconnect.
            socket
                .send(send(11, "GET", "providers/test/models"))
                .await?;
            started.notified().await;
            drop(socket);
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(2), async {
            tokio::try_join!(pump, client)
        })
        .await
        .expect("decision blocked by a slow RPC")
        .unwrap();
    }

    #[test]
    fn classify_direct_peers_on_dual_stack_sockets() {
        for ip in [
            "::ffff:192.168.1.99",
            "::ffff:100.71.2.4",
            "::1",
            "fe80::1",
            "fd33::1",
            "2001:db8::1",
        ] {
            assert!(!is_public_peer(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["::ffff:8.8.8.8", "2606:4700:4700::1111"] {
            assert!(is_public_peer(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn address_validation() {
        for input in [
            "localhost:7443",
            "127.0.0.1:1234",
            "https://bad",
            "host",
            "host:0",
            "a@b:999",
            "[::]:7443",
        ] {
            assert!(endpoint(input).is_err(), "{input}");
        }
        for input in ["home.example.org:443", "[2001:db8::1]:7443"] {
            assert_eq!(endpoint(input).unwrap(), input);
        }
        for ip in ["100.64.1.23", "10.12.30.10", "192.168.1.1", "172.31.0.1"] {
            assert!(!external_v4(ip.parse().unwrap()));
        }
    }
    #[test]
    fn direct_grants_are_single_use_and_protocol_scoped() {
        let db = ace_core::store::AceStore::open_in_memory().unwrap();
        let token = generate_token();
        let login = |device: &str| Login {
            v: 1,
            device: device.repeat(64),
            invite: Some(token.clone()),
        };
        db.issue_invite(&hash_token(&token), chrono::Utc::now().timestamp() + 900)
            .unwrap();
        assert!(authenticate(&db, login("1")).unwrap().is_none());
        db.issue_invite(&invite_hash(&token), chrono::Utc::now().timestamp() + 900)
            .unwrap();
        let key = authenticate(&db, login("1")).unwrap().unwrap();
        assert!(authenticate(&db, login("2")).unwrap().is_none());
        assert!(!db.device_valid(&hash_token(&"1".repeat(64))));
        assert!(db.device_valid(&key));
        db.revoke(db.devices().unwrap()[0].id).unwrap();
        assert!(authenticate(&db, login("1")).unwrap().is_none());
    }

    #[tokio::test]
    async fn direct_cancel_focus_and_lag_recovery_keep_session_alive() {
        use axum::routing::get;
        use serde_json::{Value, json};
        use tokio::sync::Notify;

        let started = Arc::new(Notify::new());
        let slow = {
            let started = started.clone();
            move || async move {
                started.notify_one();
                std::future::pending::<()>().await;
                Json(json!({"never": true}))
            }
        };
        let fast = || async { Json(json!({"ok": true})) };
        let routes = axum::Router::new()
            .route("/api/chats/slow/messages", get(slow))
            .route("/api/chats/fast/messages", get(fast));
        let (events_tx, events_rx) = tokio::sync::broadcast::channel(4);
        let (server, client) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(server);
        let pump = exchange(
            LengthDelimitedCodec::builder().new_read(reader),
            LengthDelimitedCodec::builder().new_write(writer),
            routes,
            events_rx,
            || true,
        );
        let focused = uuid::Uuid::new_v4();
        let background = uuid::Uuid::new_v4();
        let client_task = async move {
            let mut socket = LengthDelimitedCodec::builder().new_framed(client);
            // Set focus to `focused` chat so `background` deltas are dropped.
            socket
                .send(Bytes::from(
                    json!({"focus": {"chat_id": focused, "terminal_id": null}}).to_string(),
                ))
                .await?;
            // Start a stuck read, then cancel it and verify a fast read completes immediately.
            socket
                .send(Bytes::from(
                    json!({"id": 1, "method": "GET", "path": "chats/slow/messages"}).to_string(),
                ))
                .await?;
            started.notified().await;
            socket
                .send(Bytes::from(json!({"cancel": 1}).to_string()))
                .await?;
            socket
                .send(Bytes::from(
                    json!({"id": 2, "method": "GET", "path": "chats/fast/messages"}).to_string(),
                ))
                .await?;
            let reply: Value = serde_json::from_slice(&socket.next().await.unwrap()?)?;
            assert_eq!(reply, json!({"id": 2, "status": 200, "body": {"ok": true}}));

            // Background delta must be filtered out; focused delta arrives.
            let _ = events_tx.send(ServerEvent::ChatDelta {
                chat_id: background,
                message_id: 99,
                offset: 0,
                text: "ignored".into(),
                progress: None,
            });
            let _ = events_tx.send(ServerEvent::ChatDelta {
                chat_id: focused,
                message_id: 100,
                offset: 0,
                text: "delivered".into(),
                progress: None,
            });
            let evt: Value = serde_json::from_slice(&socket.next().await.unwrap()?)?;
            assert_eq!(evt["type"], "chat_delta");
            assert_eq!(evt["text"], "delivered");

            // Overflow the 4-slot broadcast channel to force RecvError::Lagged.
            // Session must survive and emit chat_catalog_changed instead of dying.
            for i in 0..16 {
                let _ = events_tx.send(ServerEvent::ChatDelta {
                    chat_id: focused,
                    message_id: 100,
                    offset: i,
                    text: "x".into(),
                    progress: None,
                });
            }
            socket
                .send(Bytes::from(
                    json!({"id": 3, "method": "GET", "path": "chats/fast/messages"}).to_string(),
                ))
                .await?;
            let mut saw_reply = false;
            for _ in 0..10 {
                let frame: Value = serde_json::from_slice(&socket.next().await.unwrap()?)?;
                if frame["id"] == 3 {
                    assert_eq!(frame["status"], 200);
                    saw_reply = true;
                    break;
                }
            }
            assert!(saw_reply, "session must remain alive after broadcast lag");
            drop(socket);
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(3), async {
            tokio::try_join!(pump, client_task)
        })
        .await
        .expect("cancel/focus/lag test timed out")
        .unwrap();
    }
}
