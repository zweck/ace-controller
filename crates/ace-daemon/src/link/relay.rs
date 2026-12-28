//! Stateless rendezvous across restarts. One outbound WSS connection per
//! computer, short-lived HTTPS requests from browsers. No host HTTP proxy.
use super::crypto::{Packet, valid_id};
use crate::pwa::{Https, Origin, PwaOptions};
use ace_core::auth::hash_token;
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    time::{Instant, timeout},
};

pub(super) const LIMIT: usize = 64 * 1024;
const WAIT: Duration = Duration::from_secs(8);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Register {
    pub registration: String,
    #[serde(default)]
    pub lan_only: bool,
    pub epoch: String,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Ready {
    pub room: String,
    pub stun_port: Option<u16>,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Forward {
    pub tag: u64,
    pub packet: Packet,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Reply {
    pub tag: u64,
    pub answer: Option<String>,
}

struct Pending(Packet, oneshot::Sender<Option<String>>);
#[derive(Clone)]
struct Room {
    epoch: String,
    stun_port: Option<u16>,
    sender: mpsc::Sender<Pending>,
}
struct Relay {
    rooms: Mutex<HashMap<String, Room>>,
    hosts: Arc<Semaphore>,
    stun_port: Option<u16>,
}

pub async fn serve_web(options: PwaOptions, stun_port: Option<u16>) -> Result<()> {
    ensure!(stun_port != Some(0), "Invalid STUN port");
    // This origin has no corresponding admin listener.
    let https = Https::bind(options, "127.0.0.1:0".parse()?)
        .await?
        .context("Configure the shared HTTPS origin")?;
    let relay = Arc::new(Relay {
        rooms: Default::default(),
        hosts: Arc::new(Semaphore::new(256)),
        stun_port,
    });
    let app = Router::new()
        .route("/signal/host", get(upgrade))
        .route("/signal", post(signal))
        .fallback(get(crate::static_ui::launcher))
        .layer(DefaultBodyLimit::max(LIMIT))
        .layer(middleware::from_fn(policy))
        .with_state(relay);
    https.serve(app).await;
    Ok(())
}

async fn policy(Extension(origin): Extension<Origin>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let path = req.uri().path();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let browser = headers.contains_key(header::ORIGIN);
    if host != origin.0.strip_prefix("https://")
        || headers
            .get_all(header::ORIGIN)
            .iter()
            .any(|h| h != origin.0.as_str())
        || (req.method() == Method::POST && !browser)
        || (path == "/signal/host" && browser)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let signal = path.starts_with("/signal");
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    if signal {
        headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    let csp = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; connect-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; media-src 'self' blob: data:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    headers.insert(header::CONTENT_SECURITY_POLICY, csp.parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    room: String,
    packet: Option<Packet>,
}

async fn signal(State(relay): State<Arc<Relay>>, Json(msg): Json<Signal>) -> Response {
    let Some(room) = relay.rooms.lock().get(&msg.room).cloned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(packet) = msg.packet else {
        return Json(serde_json::json!({"epoch":room.epoch,"stun_port":room.stun_port}))
            .into_response();
    };
    if !packet.valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let (tx, rx) = oneshot::channel();
    if room.sender.try_send(Pending(packet, tx)).is_err() {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    match timeout(WAIT, rx).await {
        Ok(Ok(Some(answer))) => Json(serde_json::json!({"answer":answer})).into_response(),
        Ok(Ok(None)) => StatusCode::UNAUTHORIZED.into_response(),
        _ => StatusCode::GATEWAY_TIMEOUT.into_response(),
    }
}

async fn upgrade(State(relay): State<Arc<Relay>>, ws: WebSocketUpgrade) -> Response {
    let Ok(permit) = relay.hosts.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    ws.max_message_size(LIMIT)
        .max_frame_size(LIMIT)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            let Ok(Some(Ok(Message::Text(raw)))) = timeout(WAIT, socket.recv()).await else {
                return;
            };
            let Ok(reg) = serde_json::from_str::<Register>(&raw) else {
                return;
            };
            if !valid_id(&reg.registration, 64) || !valid_id(&reg.epoch, 32) {
                return;
            }
            // Knowing the public room name doesn't allow claiming its socket.
            let room = hash_token(&reg.registration);
            // Avoid asking a returning browser to gather mapped addresses
            // for a host configured to accept local traffic only.
            let stun_port = if reg.lan_only { None } else { relay.stun_port };
            let (sender, rx) = mpsc::channel(8);
            relay.rooms.lock().insert(
                room.clone(),
                Room {
                    epoch: reg.epoch,
                    stun_port,
                    sender: sender.clone(),
                },
            );
            let ready = Ready {
                room: room.clone(),
                stun_port,
            };
            let _ = exchange(socket, rx, ready).await;
            let mut rooms = relay.rooms.lock();
            if rooms
                .get(&room)
                .is_some_and(|r| r.sender.same_channel(&sender))
            {
                rooms.remove(&room);
            }
        })
}

async fn exchange(
    mut socket: WebSocket,
    mut rx: mpsc::Receiver<Pending>,
    ready: Ready,
) -> Result<()> {
    timeout(
        WAIT,
        socket.send(Message::Text(serde_json::to_string(&ready)?.into())),
    )
    .await??;
    let mut next = 0u64;
    let mut waiting = HashMap::<u64, oneshot::Sender<Option<String>>>::new();
    let mut last = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                ensure!(last.elapsed() < Duration::from_secs(45),"Host idle");
                waiting.retain(|_,tx| !tx.is_closed());
            }
            pending = rx.recv() => {
                let Some(Pending(packet,tx)) = pending else {break};
                if tx.is_closed() || waiting.len() >= 8 {continue}
                next += 1;
                waiting.insert(next,tx);
                let req = serde_json::to_string(&Forward{tag:next,packet})?;
                timeout(WAIT,socket.send(Message::Text(req.into()))).await??;
            }
            incoming = socket.recv() => {
                last = Instant::now();
                match incoming {
                    Some(Ok(Message::Text(raw))) => {
                        let reply:Reply = serde_json::from_str(&raw)?;
                        if let Some(tx) = waiting.remove(&reply.tag) {let _ = tx.send(reply.answer);}
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    _ => break,
                }
            }
        }
    }
    Ok(())
}
