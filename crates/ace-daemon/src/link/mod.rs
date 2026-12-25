//! Opt-in standalone web transport. Only the loopback dashboard can issue an
//! invitation. The host dials out, with no public dashboard or HTTP tunnel.
mod crypto;
mod relay;
pub use relay::serve_web;

use crate::{
    chats::{Error, bad, internal},
    pairing::Access,
    peer,
    state::AppState,
};
use ace_core::auth::{hash_token, pairing_info};
use anyhow::{Context, Result, bail, ensure};
use axum::{Extension, Json, extract::State, http::HeaderMap};
use crypto::{Identity, Packet, random, token};
use futures_util::{SinkExt, StreamExt};
use relay::{Forward, Ready, Register, Reply};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{Instant, timeout},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs},
};
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

pub(crate) struct Link {
    origin: String,
    room: String,
    identity: Identity,
    online: AtomicBool,
    lan_udp: Option<peer::LanUdp>,
}
type Config = Option<Arc<Link>>;

fn parse_origin(origin: &str) -> Result<String> {
    let url = url::Url::parse(origin)?;
    ensure!(
        url.scheme() == "https"
            && url.domain().is_some_and(|name| !name.ends_with('.'))
            && url.origin().ascii_serialization() == origin.trim_end_matches('/')
            && url.as_str() == format!("{}/", url.origin().ascii_serialization()),
        "ACE_WEB_ORIGIN must be a canonical HTTPS origin with no path, credentials, query or fragment"
    );
    Ok(url.origin().ascii_serialization())
}

pub(crate) fn configured_origin(admin: SocketAddr) -> Result<Option<String>> {
    let Some(value) = std::env::var_os("ACE_WEB_ORIGIN") else {
        return Ok(None);
    };
    ensure!(
        admin.ip().is_loopback(),
        "Keep the ACE dashboard on loopback for web pairing"
    );
    Ok(Some(parse_origin(
        value.to_str().context("Invalid web origin")?,
    )?))
}

pub(crate) fn start(state: Arc<AppState>, origin: Option<String>) -> Result<Config> {
    let Some(origin) = origin else {
        return Ok(None);
    };
    let setting = |name| match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => bail!("Invalid {name}"),
    };
    let lan_udp = peer::LanUdp::parse(
        setting("ACE_WEB_LAN_UDP")?.as_deref(),
        setting("ACE_WEB_LAN_PEER")?.as_deref(),
    )
    .context("Invalid ACE Web LAN configuration")?;
    let seed = state.store.web_link_seed(&random()?)?;
    let identity = Identity::new(&seed);
    let registration = hex::encode(identity.key(&origin, "registration", ""));
    let link = Arc::new(Link {
        origin,
        room: hash_token(&registration),
        identity,
        online: AtomicBool::new(false),
        lan_udp,
    });
    let host = link.clone();
    tokio::spawn(async move {
        let mut delay = 1;
        loop {
            let _ = listen(&state, &host, &registration).await;
            if host.online.swap(false, Ordering::Relaxed) {
                delay = 1;
            }
            tracing::warn!("Web pairing service disconnected. Retrying in {delay}s");
            tokio::time::sleep(Duration::from_secs(delay)).await;
            delay = (delay * 2).min(30);
        }
    });
    Ok(Some(link))
}

pub(crate) async fn status(
    State(state): State<Arc<AppState>>,
    Extension(cfg): Extension<Config>,
) -> Result<Json<Value>, Error> {
    Ok(Json(match cfg {
        Some(link) => json!({
            "origin":link.origin,
            "preferred_lan":peer::preferred_lan(link.lan_udp).await,
            "lan_udp":link.lan_udp.map(|v| v.description()),
            "online":link.online.load(Ordering::Relaxed),
            "pending_code":state.store.cancellable_web_invite(&link.room).map_err(internal)?,
        }),
        None => json!({"origin":null,"online":false}),
    }))
}

#[derive(serde::Deserialize)]
pub(crate) struct Cancellation {
    code: String,
}

pub(crate) async fn cancel(
    State(state): State<Arc<AppState>>,
    Extension(cfg): Extension<Config>,
    headers: HeaderMap,
    Json(request): Json<Cancellation>,
) -> Result<Json<Value>, Error> {
    if !headers.contains_key("origin") || !crypto::valid_id(&request.code, 32) {
        return Err(bad("Use the local dashboard"));
    }
    // Cancellation works offline. A stale dashboard cannot cancel a newer code.
    let link = cfg.ok_or_else(|| bad("Web pairing is disabled"))?;
    let cancelled = state
        .store
        .cancel_web_invite(&link.room, &request.code)
        .map_err(internal)?;
    Ok(Json(json!({"cancelled":cancelled})))
}

fn store_id(kind: &str, key: &[u8; 32]) -> String {
    format!("web-link-v1:{kind}:{}", hash_token(&hex::encode(key)))
}

pub(crate) async fn invite(
    State(state): State<Arc<AppState>>,
    Extension(cfg): Extension<Config>,
    headers: HeaderMap,
) -> Result<Json<Value>, Error> {
    // The browser must have originated this request on the local dashboard.
    if !headers.contains_key("origin") {
        return Err(bad("Use the local dashboard"));
    }
    let link = cfg
        .filter(|l| l.online.load(Ordering::Relaxed))
        .ok_or_else(|| bad("Web pairing is offline"))?;
    let id = token().map_err(internal)?;
    let key = link.identity.key(&link.origin, "invite", &id);
    let secret = hex::encode(key);
    let url = format!("{}/#ace-v1={}.{}.{}", link.origin, link.room, id, secret);
    let mut info = pairing_info(url, secret, vec![], None);
    info.expires_at = chrono::Utc::now() + chrono::Duration::minutes(5);
    state
        .store
        .issue_web_invite(&link.room, &id, info.expires_at.timestamp())
        .map_err(internal)?;
    let mut response = json!(info);
    response["code"] = json!(id);
    Ok(Json(response))
}

async fn listen(state: &Arc<AppState>, link: &Link, registration: &str) -> Result<()> {
    let url = url::Url::parse(&link.origin)?;
    let host = url.domain().context("Missing host")?;
    let port = url.port_or_known_default().context("Missing port")?;
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let epoch = token()?;
    let connect = async {
        let tcp = TcpStream::connect((host, port)).await?;
        let remote = tcp.peer_addr()?;
        let stream = TlsConnector::from(Arc::new(tls))
            .connect(host.to_owned().try_into()?, tcp)
            .await?;
        let ws = format!("wss://{}/signal/host", &link.origin[8..]);
        let config = WebSocketConfig::default()
            .max_message_size(Some(relay::LIMIT))
            .max_frame_size(Some(relay::LIMIT));
        let (mut socket, _) = client_async_with_config(ws, stream, Some(config)).await?;
        let reg = Register {
            registration: registration.to_owned(),
            lan_only: link.lan_udp.is_some(),
            epoch: epoch.clone(),
        };
        socket
            .send(Message::Text(serde_json::to_string(&reg)?.into()))
            .await?;
        let reply = socket.next().await.context("No service greeting")??;
        let ready: Ready = serde_json::from_str(reply.to_text()?)?;
        ensure!(
            ready.room == link.room && ready.stun_port != Some(0),
            "Invalid service greeting"
        );
        let stun = ready
            .stun_port
            .map(|port| SocketAddr::new(remote.ip(), port));
        anyhow::Ok((socket, stun))
    };
    let (mut socket, stun) = timeout(Duration::from_secs(12), connect).await??;
    link.online.store(true, Ordering::Relaxed);
    let mut session = Session {
        epoch,
        seen: HashSet::new(),
        stun,
    };
    let mut tick = tokio::time::interval(Duration::from_secs(12));
    let mut last_pong = Instant::now();
    loop {
        let outbound = tokio::select! {
            _ = tick.tick() => {
                ensure!(last_pong.elapsed()<Duration::from_secs(40),"Signalling timed out");
                Message::Ping(Default::default())
            }
            incoming = socket.next() => match incoming.context("Service closed")?? {
                Message::Text(raw) => {
                    let Forward{tag,packet} = serde_json::from_str(&raw)?;
                    let answer = session.negotiate(state,link,packet).await.ok();
                    let res = Reply { tag, answer };
                    Message::Text(serde_json::to_string(&res)?.into())
                }
                Message::Pong(_) => { last_pong = Instant::now(); continue }
                Message::Ping(_) => continue,
                _ => bail!("Service closed"),
            }
        };
        timeout(Duration::from_secs(5), socket.send(outbound)).await??;
        // Rotate both epoch and replay set together. Never evict a nonce
        // while a packet authenticated under this epoch can still be accepted.
        if session.seen.len() >= 4096 {
            return Ok(());
        }
    }
}

struct Session {
    epoch: String,
    seen: HashSet<String>,
    stun: Option<SocketAddr>,
}

impl Session {
    async fn negotiate(
        &mut self,
        state: &Arc<AppState>,
        link: &Link,
        packet: Packet,
    ) -> Result<String> {
        ensure!(
            packet.valid() && !self.seen.contains(&packet.request),
            "Invalid packet"
        );
        let key = link.identity.key(&link.origin, &packet.kind, &packet.id);
        let clear = packet.offer(&link.origin, &link.room, &self.epoch, &key)?;
        self.seen.insert(packet.request.clone());
        let offer = serde_json::from_slice(&clear)?;
        let hash = store_id(&packet.kind, &key);
        let initial = packet.kind == "invite";
        let valid = if initial {
            state.store.current_web_invite(&link.room)?.as_deref() == Some(&packet.id)
        } else {
            state.store.check_device(&hash)?
        };
        let result = if valid {
            let (access, enrollment) = if initial {
                let id = token()?;
                let device = link.identity.key(&link.origin, "device", &id);
                (
                    Access(Some(store_id("device", &device))),
                    Some(Enrollment {
                        room: link.room.clone(),
                        invite: packet.id.clone(),
                        id,
                        key: device,
                    }),
                )
            } else {
                (Access(Some(hash)), None)
            };
            match peer::web_offer(
                state.clone(),
                access,
                enrollment,
                offer,
                self.stun,
                link.lan_udp,
            )
            .await
            {
                Ok(answer) => serde_json::to_vec(&answer)?,
                Err(error) => match error.downcast::<peer::ConnectionIssue>() {
                    Ok(issue) => serde_json::to_vec(&json!({"connection_issue":issue}))?,
                    Err(other) => return Err(other),
                },
            }
        } else {
            // Only the authenticated holder learns that a pairing was revoked.
            serde_json::to_vec(&json!({"denied":true}))?
        };
        packet.answer(&link.origin, &link.room, &self.epoch, &key, result)
    }
}

pub(crate) struct Enrollment {
    room: String,
    invite: String,
    id: String,
    key: [u8; 32],
}

impl Enrollment {
    /// ICE failure leaves a code usable. Opening the authenticated channel
    /// spends it, but neither this channel nor the new key has user access yet.
    pub(crate) fn reserve(&self, state: &AppState, access: &Access) -> Result<Value> {
        let hash = access.0.as_deref().context("Missing device")?;
        ensure!(
            state
                .store
                .reserve_web_invite(&self.room, &self.invite, hash)?,
            "Invitation expired or already used"
        );
        Ok(json!({"type":"web_provisional","id":self.id,"key":hex::encode(self.key)}))
    }

    pub(crate) fn confirm(self, state: &AppState, access: &Access, line: &[u8]) -> Result<()> {
        let hash = access.0.as_deref().context("Missing device")?;
        let receipt: Value = serde_json::from_slice(line)?;
        ensure!(
            receipt == json!({"web_stored":self.id}),
            "Missing storage confirmation"
        );
        let label = format!("ACE Web · {}", &self.id[..6]);
        ensure!(
            state
                .store
                .confirm_web_device(&self.room, &self.invite, hash, &label)?,
            "Invitation cancelled or expired"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_web_origin() {
        assert_eq!(
            parse_origin("https://ace.test:3210/").unwrap(),
            "https://ace.test:3210"
        );
        for value in [
            "http://ace.test",
            "https://user@ace.test",
            "https://ace.test/a",
            "https://ace.test/#x",
            "https://ace.test?x",
            "https://ace.test.",
            "https://127.0.0.1",
        ] {
            assert!(parse_origin(value).is_err(), "{value}");
        }
    }
    #[test]
    fn web_invite_replacement_is_scoped_and_cancellation_is_conditional() -> Result<()> {
        let db = ace_core::store::AceStore::open_in_memory()?;
        let expires = chrono::Utc::now().timestamp() + 60;
        db.issue_invite("web-link-v1:invite:old", expires)?;
        db.issue_invite("native", expires)?;
        assert_eq!(db.web_link_seed(&[1; 32])?, db.web_link_seed(&[2; 32])?);
        assert!(!db.redeem("web-link-v1:invite:old", "old", "Old")?);
        db.issue_web_invite("a", "first", expires)?;
        db.issue_web_invite("b", "other", expires)?;
        db.issue_web_invite("a", "new", expires)?;
        assert!(!db.cancel_web_invite("a", "first")?);
        assert!(!db.reserve_web_invite("a", "first", "late")?);
        assert_eq!(db.current_web_invite("a")?.as_deref(), Some("new"));
        assert!(db.cancel_web_invite("a", "new")?);
        assert!(!db.reserve_web_invite("a", "new", "late")?);
        assert_eq!(db.current_web_invite("b")?.as_deref(), Some("other"));
        assert!(db.redeem("native", "native-device", "Native")?);
        Ok(())
    }

    #[test]
    fn only_the_reserved_device_can_confirm_once_before_expiry() -> Result<()> {
        let db = ace_core::store::AceStore::open_in_memory()?;
        let now = chrono::Utc::now().timestamp();
        db.web_link_seed(&[1; 32])?;
        db.issue_web_invite("a", "expired", now - 1)?;
        assert_eq!(db.current_web_invite("a")?, None);
        assert!(!db.reserve_web_invite("a", "expired", "device")?);
        db.issue_web_invite("a", "new", now + 60)?;
        assert!(!db.confirm_web_device("a", "new", "first", "First")?);
        assert!(db.reserve_web_invite("a", "new", "first")?);
        assert!(!db.reserve_web_invite("a", "new", "second")?);
        assert_eq!(db.current_web_invite("a")?, None);
        assert!(!db.confirm_web_device("a", "new", "second", "Wrong")?);
        assert!(!db.device_valid("first") && db.devices()?.is_empty());
        assert!(db.confirm_web_device("a", "new", "first", "First")?);
        assert!(!db.confirm_web_device("a", "new", "first", "Replay")?);
        assert!(db.device_valid("first"));
        assert_eq!(db.devices()?.len(), 1);
        Ok(())
    }

    #[test]
    fn replacing_or_cancelling_an_in_progress_enrolment_blocks_confirmation() -> Result<()> {
        let db = ace_core::store::AceStore::open_in_memory()?;
        db.web_link_seed(&[1; 32])?;
        let expires = chrono::Utc::now().timestamp() + 60;
        db.issue_web_invite("a", "first", expires)?;
        assert!(db.reserve_web_invite("a", "first", "one")?);
        db.issue_web_invite("a", "second", expires)?;
        assert!(!db.confirm_web_device("a", "first", "one", "One")?);
        assert!(db.reserve_web_invite("a", "second", "two")?);
        assert!(db.cancel_web_invite("a", "second")?);
        assert!(!db.confirm_web_device("a", "second", "two", "Two")?);
        assert!(db.devices()?.is_empty());
        Ok(())
    }

    #[test]
    fn identities_are_scoped() {
        let id = Identity::new(&[9; 32]);
        let key = id.key("https://a.test", "invite", "1");
        assert_ne!(key, id.key("https://a.test", "device", "1"));
        assert_ne!(key, id.key("https://b.test", "invite", "1"));
        assert_ne!(key, id.key("https://a.test", "invite", "2"));
    }
}
