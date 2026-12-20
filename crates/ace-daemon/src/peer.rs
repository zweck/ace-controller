//! A paired browser and the agent host are the two WebRTC peers. The authenticated
//! offer exchanges fingerprints. All chat traffic then uses the ordered channel.
use crate::{
    chats::{self, Error, err},
    pairing::Access,
    state::AppState,
};
use ace_protocol::ServerEvent;
use anyhow::{Result, ensure};
use axum::{
    Extension, Json, Router,
    body::{self, Body},
    extract::{ConnectInfo, State},
    http::{Method, Request, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig,
    change::{SdpAnswer, SdpOffer},
    net::{Protocol, Receive},
};
use tokio::{
    net::UdpSocket,
    sync::{Semaphore, mpsc},
};
use tower::ServiceExt;

static SLOTS: Semaphore = Semaphore::const_new(16);
const CHUNK: usize = 12 * 1024;

pub fn is_chat(event: &ServerEvent) -> bool {
    matches!(
        event,
        ServerEvent::ChatCatalogChanged
            | ServerEvent::ChatSchedulesChanged
            | ServerEvent::ChatPermissionsChanged { .. }
            | ServerEvent::ChatUpdated(_)
            | ServerEvent::ChatDelta { .. }
            | ServerEvent::ChatActivity { .. }
            | ServerEvent::ChatSummary { .. }
            | ServerEvent::ChatFinished { .. }
            | ServerEvent::ChatAssumedIntentReminder { .. }
            | ServerEvent::TerminalUpdated(_)
            | ServerEvent::TerminalOutput { .. }
            | ServerEvent::TerminalClosed { .. }
    )
}

pub async fn offer(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Extension(access): Extension<Access>,
    Json(offer): Json<SdpOffer>,
) -> Result<Json<SdpAnswer>, Error> {
    let slot = SLOTS.try_acquire().map_err(|_| {
        err(
            StatusCode::TOO_MANY_REQUESTS,
            "Direct connection limit reached",
        )
    })?;
    // Pick the interface the kernel routes back to the paired client, including private VPNs.
    let probe = UdpSocket::bind(if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await
    .map_err(unavailable)?;
    probe.connect(peer).await.map_err(unavailable)?;
    let ip = probe.local_addr().map_err(unavailable)?.ip();
    let socket = UdpSocket::bind(SocketAddr::new(ip, 0))
        .await
        .map_err(unavailable)?;
    let mut rtc = RtcConfig::new()
        .set_ice_lite(true)
        .set_sctp_max_buffered_amount(64 * 1024)
        .build(Instant::now());
    let addr = socket.local_addr().map_err(unavailable)?;
    rtc.add_local_candidate(Candidate::host(addr, "udp").map_err(unavailable)?);
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|_| err(StatusCode::BAD_REQUEST, "Unsupported WebRTC offer"))?;
    tokio::spawn(async move {
        let _slot = slot;
        if let Err(reason) = drive(state, access, rtc, socket).await {
            tracing::debug!("Direct connection ended: {reason}");
        }
    });
    Ok(Json(answer))
}
fn unavailable(e: impl std::fmt::Display) -> Error {
    tracing::warn!("Peer socket unavailable: {e}");
    err(
        StatusCode::SERVICE_UNAVAILABLE,
        "Cannot open a direct UDP socket",
    )
}

#[derive(Deserialize)]
pub(crate) struct Call {
    id: u32,
    path: String,
    method: MethodName,
    body: Option<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum MethodName {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}
pub(crate) async fn dispatch(routes: Router, call: Call) -> Result<Vec<u8>> {
    let method = match call.method {
        MethodName::Get => Method::GET,
        MethodName::Post => Method::POST,
        MethodName::Put => Method::PUT,
        MethodName::Patch => Method::PATCH,
        MethodName::Delete => Method::DELETE,
    };
    let payload = call.body.map(|v| v.to_string()).unwrap_or_default();
    let req = Request::builder()
        .method(method)
        .uri(format!("/api/{}", call.path))
        .header("content-type", "application/json")
        .body(Body::from(payload))?;
    let response = routes.oneshot(req).await?;
    let status = response.status().as_u16();
    let data = body::to_bytes(response.into_body(), 16 * 1024 * 1024).await?;
    let mut frame = serde_json::to_vec(&json!({"id":call.id,"status":status}))?;
    frame.pop();
    frame.extend_from_slice(b",\"body\":");
    if data.is_empty() {
        frame.extend_from_slice(b"null")
    } else if data.starts_with(b"{") || data.starts_with(b"[") {
        frame.extend_from_slice(&data)
    } else {
        frame.extend(serde_json::to_vec(
            &json!({"error":String::from_utf8_lossy(&data)}),
        )?)
    }
    frame.extend_from_slice(b"}\n");
    Ok(frame)
}

async fn drive(
    state: Arc<AppState>,
    access: Access,
    mut rtc: Rtc,
    socket: UdpSocket,
) -> Result<()> {
    let mut device_changes = state.device_changes.subscribe();
    let allowed = || {
        access
            .0
            .as_ref()
            .is_none_or(|hash| state.store.device_valid(hash))
    };
    ensure!(allowed(), "Unpaired");
    let mut events = state.events.subscribe();
    let addr = socket.local_addr()?;
    let mut buf = vec![0; 65536];
    let mut channel = None;
    let mut inbound = Vec::new();
    let mut frame = Vec::new();
    let mut offset = 0;
    let (calls, mut work) = mpsc::channel::<Call>(16);
    let (completed, mut results) = mpsc::channel(2);
    // No general-purpose HTTP tunnel. Only business routes for chat, media & workspace terminals.
    let routes = chats::routes()
        .merge(crate::terminals::routes())
        .merge(crate::media::routes())
        .layer(Extension(access.clone()))
        .with_state(state.clone());
    let worker = async {
        while let Some(call) = work.recv().await {
            ensure!(allowed(), "Revoked");
            completed
                .send(dispatch(routes.clone(), call).await?)
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(worker);
    let open_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while rtc.is_alive() {
        let next = match rtc.poll_output()? {
            Output::Timeout(t) => t,
            Output::Transmit(t) => {
                socket.send_to(&t.contents, t.destination).await?;
                continue;
            }
            Output::Event(event) => {
                match event {
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected)
                    | Event::ChannelClose(_) => break,
                    Event::ChannelOpen(id, label) => {
                        ensure!(
                            label == "ace-chat" && channel.is_none(),
                            "Unexpected data channel"
                        );
                        channel = Some(id);
                    }
                    Event::ChannelData(d) if Some(d.id) == channel => {
                        ensure!(
                            inbound.len() + d.data.len() <= 512 * 1024,
                            "Request too large"
                        );
                        inbound.extend_from_slice(&d.data);
                        if inbound.last() == Some(&b'\n') {
                            let call = serde_json::from_slice(&inbound)?;
                            calls
                                .try_send(call)
                                .map_err(|_| anyhow::anyhow!("Busy peer"))?;
                            inbound.clear();
                        }
                    }
                    _ => {}
                }
                continue;
            }
        };
        // Never queue an entire history page in SCTP. Retry a blocked write after polling.
        if let Some(id) = channel
            && !frame.is_empty()
        {
            let end = (offset + CHUNK).min(frame.len());
            if let Some(mut ch) = rtc.channel(id)
                && ch.write(true, &frame[offset..end])?
            {
                offset = end;
                if offset == frame.len() {
                    frame = Vec::new();
                    offset = 0;
                }
                continue;
            }
        }
        tokio::select! {
            done=&mut worker=>return done,
            _=device_changes.changed()=>ensure!(allowed(),"Revoked"),
            _=tokio::time::sleep_until(open_deadline), if channel.is_none()=>break,
            _=tokio::time::sleep_until(next.into())=>rtc.handle_input(Input::Timeout(Instant::now()))?,
            packet=socket.recv_from(&mut buf)=>{
                let (len,source)=packet?;
                if let Ok(contents)=buf[..len].try_into(){
                    let packet=Receive{proto:Protocol::Udp,source,destination:addr,contents};
                    let input=Input::Receive(Instant::now(),packet);
                    if rtc.accepts(&input){rtc.handle_input(input)?;}
                }
            }
            Some(response)=results.recv(), if frame.is_empty()=>frame=response,
            evt=events.recv(), if frame.is_empty() && channel.is_some()=>{
                let event=evt?;
                if is_chat(&event){frame=serde_json::to_vec(&event)?;frame.push(b'\n');}
            }
        }
    }
    Ok(())
}
