//! A paired browser and the agent host are the two WebRTC peers. The authenticated
//! offer exchanges fingerprints. All chat traffic then uses the ordered channel.
mod network;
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
use futures_util::{
    StreamExt,
    future::{AbortHandle, abortable},
    stream::FuturesUnordered,
};
use network::Sockets;
pub(crate) use network::{ConnectionIssue, LanUdp, preferred_lan};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig,
    change::{SdpAnswer, SdpOffer},
    net::{Protocol, Receive},
};
use tokio::{net::UdpSocket, sync::Semaphore};
use tower::ServiceExt;
use uuid::Uuid;

static SLOTS: Semaphore = Semaphore::const_new(16);
const CHUNK: usize = 16 * 1024;
pub(crate) const MAX_READS: usize = 4;
pub(crate) const MAX_HEAVY_READS: usize = 2;
pub(crate) const MAX_WAITING: usize = 64;
const MAX_QUEUED_EVENTS: usize = 128;
const MAX_COALESCED_DELTA_BYTES: usize = 16 * 1024;

pub fn is_chat(event: &ServerEvent) -> bool {
    matches!(
        event,
        ServerEvent::ChatCatalogChanged
            | ServerEvent::ChatWorkspaceUnread { .. }
            | ServerEvent::ChatSchedulesChanged
            | ServerEvent::ChatPermissionsChanged { .. }
            | ServerEvent::ChatUpdated(_)
            | ServerEvent::ChatVoicePlan { .. }
            | ServerEvent::ChatDelta { .. }
            | ServerEvent::ChatActivity { .. }
            | ServerEvent::ChatAdjustment { .. }
            | ServerEvent::ChatSummary { .. }
            | ServerEvent::ChatFinished { .. }
            | ServerEvent::ChatAssumedIntentReminder { .. }
            | ServerEvent::ChatSubagentApprovalRequested { .. }
            | ServerEvent::HandoffStateChanged { .. }
            | ServerEvent::TerminalUpdated(_)
            | ServerEvent::TerminalOutput { .. }
            | ServerEvent::TerminalClosed { .. }
            | ServerEvent::TerminalRemoved { .. }
    )
}

#[derive(Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Focus {
    #[serde(default)]
    pub(crate) chat_id: Option<Uuid>,
    #[serde(default)]
    pub(crate) terminal_id: Option<Uuid>,
}

/// Filter high-volume streaming events to the conversation/terminal the client
/// is currently viewing. Global sidebar, notification and lifecycle events are
/// always delivered.
pub(crate) fn should_deliver_event(event: &ServerEvent, focus: Option<&Focus>) -> bool {
    let Some(focus) = focus else {
        return true;
    };
    match event {
        ServerEvent::ChatVoicePlan { chat_id, .. }
        | ServerEvent::ChatDelta { chat_id, .. }
        | ServerEvent::ChatActivity { chat_id, .. }
        | ServerEvent::ChatSummary { chat_id, .. }
        | ServerEvent::ChatAdjustment { chat_id, .. } => focus.chat_id == Some(*chat_id),
        ServerEvent::TerminalOutput { id, .. } => focus.terminal_id == Some(*id),
        _ => true,
    }
}

/// Bounded per-session event queue that coalesces redundant snapshots and
/// adjacent text deltas so slow links never fall behind or trigger lag kills.
#[derive(Default)]
pub(crate) struct EventQueue {
    items: VecDeque<ServerEvent>,
}

impl EventQueue {
    pub(crate) fn pop_front(&mut self) -> Option<ServerEvent> {
        self.items.pop_front()
    }

    pub(crate) fn on_lagged(&mut self) {
        self.push(ServerEvent::ChatCatalogChanged);
    }

    pub(crate) fn push(&mut self, event: ServerEvent) {
        match &event {
            ServerEvent::ChatCatalogChanged => {
                if self
                    .items
                    .iter()
                    .any(|e| matches!(e, ServerEvent::ChatCatalogChanged))
                {
                    return;
                }
            }
            ServerEvent::ChatWorkspaceUnread { workspace_id, .. } => {
                self.items.retain(|e| {
                    !matches!(e, ServerEvent::ChatWorkspaceUnread { workspace_id: id, .. } if id == workspace_id)
                });
            }
            ServerEvent::ChatSchedulesChanged => {
                if self
                    .items
                    .iter()
                    .any(|e| matches!(e, ServerEvent::ChatSchedulesChanged))
                {
                    return;
                }
            }
            ServerEvent::Telemetry(_) => {
                if let Some(slot) = self
                    .items
                    .iter_mut()
                    .find(|e| matches!(e, ServerEvent::Telemetry(_)))
                {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::Prism { .. } => {
                if let Some(slot) = self
                    .items
                    .iter_mut()
                    .find(|e| matches!(e, ServerEvent::Prism { .. }))
                {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::HandoffStateChanged { .. } => {
                if let Some(slot) = self
                    .items
                    .iter_mut()
                    .find(|e| matches!(e, ServerEvent::HandoffStateChanged { .. }))
                {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::ChatUpdated(chat) => {
                let id = chat.id;
                if let Some(slot) = self
                    .items
                    .iter_mut()
                    .find(|e| matches!(e, ServerEvent::ChatUpdated(c) if c.id == id))
                {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::TerminalUpdated(session) => {
                let id = session.id;
                if let Some(slot) = self
                    .items
                    .iter_mut()
                    .find(|e| matches!(e, ServerEvent::TerminalUpdated(t) if t.id == id))
                {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::TerminalRemoved { id } => {
                let target = *id;
                self.items.retain(|e| {
                    !matches!(
                        e,
                        ServerEvent::TerminalUpdated(t) if t.id == target
                    ) && !matches!(
                        e,
                        ServerEvent::TerminalOutput { id, .. } if *id == target
                    )
                });
                if self
                    .items
                    .iter()
                    .any(|e| matches!(e, ServerEvent::TerminalRemoved { id } if *id == target))
                {
                    return;
                }
            }
            ServerEvent::ChatSummary {
                chat_id,
                message_id,
                ..
            } => {
                let (cid, mid) = (*chat_id, *message_id);
                if let Some(slot) = self.items.iter_mut().find(|e| {
                    matches!(
                        e,
                        ServerEvent::ChatSummary {
                            chat_id: c,
                            message_id: m,
                            ..
                        } if *c == cid && *m == mid
                    )
                }) {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::ChatActivity {
                chat_id,
                message_id,
                ..
            } => {
                let (cid, mid) = (*chat_id, *message_id);
                if let Some(slot) = self.items.iter_mut().find(|e| {
                    matches!(
                        e,
                        ServerEvent::ChatActivity {
                            chat_id: c,
                            message_id: m,
                            ..
                        } if *c == cid && *m == mid
                    )
                }) {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::ChatAdjustment {
                chat_id,
                message_id,
                ..
            } => {
                let (cid, mid) = (*chat_id, *message_id);
                if let Some(slot) = self.items.iter_mut().find(|e| {
                    matches!(
                        e,
                        ServerEvent::ChatAdjustment {
                            chat_id: c,
                            message_id: m,
                            ..
                        } if *c == cid && *m == mid
                    )
                }) {
                    *slot = event;
                    return;
                }
            }
            ServerEvent::ChatDelta {
                chat_id,
                message_id,
                offset,
                text,
                progress,
            } => {
                let (cid, mid, next_offset) = (*chat_id, *message_id, *offset);
                if let Some(ServerEvent::ChatDelta {
                    offset: prev_offset,
                    text: prev_text,
                    progress: prev_progress,
                    ..
                }) = self.items.iter_mut().rev().find(|e| {
                    matches!(
                        e,
                        ServerEvent::ChatDelta {
                            chat_id: c,
                            message_id: m,
                            ..
                        } if *c == cid && *m == mid
                    )
                }) && *prev_offset + prev_text.encode_utf16().count() == next_offset
                    && prev_text.len() + text.len() <= MAX_COALESCED_DELTA_BYTES
                {
                    prev_text.push_str(text);
                    if progress.is_some() {
                        *prev_progress = progress.clone();
                    }
                    return;
                }
            }
            _ => {}
        }

        if self.items.len() >= MAX_QUEUED_EVENTS {
            if let Some(pos) = self.items.iter().position(|e| {
                matches!(
                    e,
                    ServerEvent::ChatDelta { .. }
                        | ServerEvent::ChatActivity { .. }
                        | ServerEvent::ChatSummary { .. }
                        | ServerEvent::Telemetry(_)
                        | ServerEvent::Prism { .. }
                )
            }) {
                self.items.remove(pos);
            } else {
                self.items.pop_front();
            }
        }
        self.items.push_back(event);
    }

    pub(crate) fn prune_for_focus(&mut self, focus: &Focus) {
        self.items
            .retain(|event| should_deliver_event(event, Some(focus)));
    }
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
        .set_sctp_max_buffered_amount(256 * 1024)
        .build(Instant::now());
    let addr = socket.local_addr().map_err(unavailable)?;
    rtc.add_local_candidate(Candidate::host(addr, "udp").map_err(unavailable)?);
    let answer = rtc
        .sdp_api()
        .accept_offer(offer)
        .map_err(|_| err(StatusCode::BAD_REQUEST, "Unsupported WebRTC offer"))?;
    let sockets = Sockets::single(socket).map_err(unavailable)?;
    tokio::spawn(async move {
        let _slot = slot;
        if let Err(reason) = drive(state, access, rtc, sockets, Mode::Dashboard).await {
            tracing::debug!("Direct connection ended: {reason}");
        }
    });
    Ok(Json(answer))
}

enum Mode {
    Dashboard,
    Web(Option<crate::link::Enrollment>),
}

pub(crate) async fn web_offer(
    state: Arc<AppState>,
    access: Access,
    enrollment: Option<crate::link::Enrollment>,
    offer: SdpOffer,
    stun: Option<SocketAddr>,
    pin: Option<LanUdp>,
) -> Result<SdpAnswer> {
    ensure!(access.0.is_some(), "A device is required");
    let slot = SLOTS
        .try_acquire()
        .map_err(|_| ConnectionIssue::AtCapacity)?;
    // Ordinary paired devices retain normal ICE. A fixed LAN binding
    // restricts saved sessions as well as first pairing to the same subnet.
    let local_only = enrollment.is_some() || pin.is_some();
    let stun = if local_only { None } else { stun };
    let mut rtc = RtcConfig::new()
        .set_fingerprint_verification(true)
        .set_ice_lite(stun.is_none())
        .set_sctp_max_buffered_amount(256 * 1024)
        .build(Instant::now());
    let sockets = Sockets::gather(&mut rtc, stun, local_only, pin).await?;
    let answer = rtc.sdp_api().accept_offer(offer)?;
    tokio::spawn(async move {
        let _slot = slot;
        let _ = drive(state, access, rtc, sockets, Mode::Web(enrollment)).await;
    });
    Ok(answer)
}

fn unavailable(e: impl std::fmt::Display) -> Error {
    tracing::warn!("Peer socket unavailable: {e}");
    err(
        StatusCode::SERVICE_UNAVAILABLE,
        "Cannot open a direct UDP socket",
    )
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Inbound {
    Call(Call),
    Cancel { cancel: u32 },
    Focus { focus: Focus },
}

#[derive(Deserialize)]
pub(crate) struct Call {
    pub(crate) id: u32,
    pub(crate) path: String,
    method: MethodName,
    body: Option<Value>,
}

impl Call {
    pub(crate) fn independent_read(&self) -> bool {
        // Keep the resume probe responsive even if every read slot is busy.
        // Speech synthesis and recognition use POST without changing settings.
        match self.method {
            MethodName::Get => self.path != "metrics",
            MethodName::Post => {
                self.path == "voice/speak"
                    || self.path == "voice/transcribe"
                    || self.path.ends_with("/frame")
                    || self.path.ends_with("/linked-file/asset")
            }
            _ => false,
        }
    }

    /// Heavy background reads (CLI model scans, base64 media blobs, folder
    /// searches, TTS synthesis) are capped to a subset of read slots so chat
    /// navigation and message loads always have spare capacity.
    pub(crate) fn is_heavy(&self) -> bool {
        self.path.starts_with("media?")
            || self.path.split('?').next() == Some("stats")
            || self.path.starts_with("providers/")
            || self.path == "voice/speak"
            || self.path == "voice/transcribe"
            || self.path.starts_with("voice/whisper-model")
            || self.path.starts_with("folders?")
            || self.path.ends_with("/linked-file/asset")
    }
}

/// Pop the highest-priority eligible read from `waiting`, reserving at least
/// `MAX_READS - MAX_HEAVY_READS` slots for interactive chat/navigation reads.
pub(crate) fn pop_next_read(waiting: &mut VecDeque<Call>, active_heavy: usize) -> Option<Call> {
    if let Some(pos) = waiting.iter().position(|c| !c.is_heavy()) {
        return waiting.remove(pos);
    }
    if active_heavy < MAX_HEAVY_READS {
        return waiting.pop_front();
    }
    None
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

type WriteFuture = Pin<Box<dyn Future<Output = Result<(u32, Vec<u8>)>> + Send>>;

async fn drive(
    state: Arc<AppState>,
    access: Access,
    mut rtc: Rtc,
    sockets: Sockets,
    mut mode: Mode,
) -> Result<()> {
    let mut device_changes = state.device_changes.subscribe();
    let allowed = || {
        access
            .0
            .as_ref()
            .is_none_or(|hash| state.store.device_valid(hash))
    };
    let web = matches!(mode, Mode::Web(_));
    let mut sent_ui = false;
    let mut pending = matches!(mode, Mode::Web(Some(_)));
    let hello = || ServerEvent::Hello {
        version: env!("CARGO_PKG_VERSION").into(),
        hardware: state.hardware.clone(),
        voice: state.voice.config(),
        transport_controls: true,
    };
    ensure!(pending || allowed(), "Unpaired");
    let mut events = state.events.subscribe();
    let mut buf = vec![0; 65536];
    let mut channel = None;
    let mut inbound = Vec::new();
    let mut frame = Vec::new();
    let mut offset = 0;

    // Concurrent prioritized read pool + strictly ordered write queue +
    // focus-filtered coalesced event queue. Never block SCTP polling.
    let mut waiting_reads: VecDeque<Call> = VecDeque::new();
    let mut reads = FuturesUnordered::new();
    let mut active_reads: HashMap<u32, AbortHandle> = HashMap::new();
    let mut active_heavy: usize = 0;

    let mut waiting_writes: VecDeque<Call> = VecDeque::new();
    let mut active_write: Option<WriteFuture> = None;

    let mut pending_responses: VecDeque<(u32, Vec<u8>)> = VecDeque::new();
    let mut event_queue = EventQueue::default();
    let mut focus: Option<Focus> = None;

    // Standalone devices carry all user RPC here. Dashboard peers have
    // their existing control socket. Neither route set includes admin APIs.
    let routes = if web {
        crate::server::user_routes()
            .route("/api/web-ui", axum::routing::get(crate::static_ui::web_ui))
    } else {
        chats::routes()
            .merge(crate::terminals::routes())
            .merge(crate::media::routes())
            .merge(crate::server::transcription_routes())
    }
    .layer(Extension(access.clone()))
    .with_state(state.clone());

    let mut open_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while rtc.is_alive() {
        let next = match rtc.poll_output()? {
            Output::Timeout(t) => t,
            Output::Transmit(t) => {
                sockets.send(t.source, t.destination, &t.contents).await?;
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
                        if let Mode::Web(Some(invite)) = &mode {
                            frame = serde_json::to_vec(&invite.reserve(&state, &access)?)?;
                            frame.push(b'\n');
                            open_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                        } else if web {
                            ensure!(allowed(), "Revoked");
                            event_queue.push(hello());
                        }
                        channel = Some(id);
                    }
                    Event::ChannelData(d) if Some(d.id) == channel => {
                        ensure!(
                            inbound.len() + d.data.len() <= 512 * 1024,
                            "Request too large"
                        );
                        inbound.extend_from_slice(&d.data);
                        while let Some(nl) = inbound.iter().position(|&b| b == b'\n') {
                            let line: Vec<u8> = inbound.drain(..=nl).collect();
                            // No RPC, focus changes, hello or host events until the
                            // browser has committed its key on this exact channel.
                            if let Mode::Web(enrollment) = &mut mode
                                && let Some(invite) = enrollment.take()
                            {
                                ensure!(frame.is_empty(), "Premature confirmation");
                                invite.confirm(&state, &access, &line)?;
                                pending = false;
                                events = state.events.subscribe();
                                event_queue.push(hello());
                                continue;
                            }
                            let msg: Inbound = serde_json::from_slice(&line)?;
                            match msg {
                                Inbound::Focus { focus: next_focus } => {
                                    event_queue.prune_for_focus(&next_focus);
                                    focus = Some(next_focus);
                                }
                                Inbound::Cancel { cancel } => {
                                    waiting_reads.retain(|c| c.id != cancel);
                                    if let Some(handle) = active_reads.remove(&cancel) {
                                        handle.abort();
                                    }
                                    pending_responses.retain(|(id, _)| *id != cancel);
                                }
                                Inbound::Call(call) => {
                                    if web && call.path.split('?').next() == Some("web-ui") {
                                        ensure!(!sent_ui && allowed(), "UI unavailable");
                                        sent_ui = true;
                                    }
                                    if call.independent_read() {
                                        ensure!(waiting_reads.len() < MAX_WAITING, "Busy peer");
                                        waiting_reads.push_back(call);
                                    } else {
                                        ensure!(waiting_writes.len() < MAX_WAITING, "Busy peer");
                                        waiting_writes.push_back(call);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }
        };

        while reads.len() < MAX_READS {
            let Some(call) = pop_next_read(&mut waiting_reads, active_heavy) else {
                break;
            };
            ensure!(allowed(), "Revoked");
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

        if active_write.is_none()
            && let Some(call) = waiting_writes.pop_front()
        {
            ensure!(allowed(), "Revoked");
            let id = call.id;
            let routes_clone = routes.clone();
            active_write = Some(Box::pin(async move {
                let bytes = dispatch(routes_clone, call).await?;
                Ok((id, bytes))
            }));
        }

        if frame.is_empty() && channel.is_some() {
            if let Some((_, response)) = pending_responses.pop_front() {
                frame = response;
                offset = 0;
            } else if let Some(event) = event_queue.pop_front() {
                frame = serde_json::to_vec(&event)?;
                frame.push(b'\n');
                offset = 0;
            }
        }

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
            _ = device_changes.changed() => ensure!(pending || allowed(), "Revoked"),
            _ = tokio::time::sleep_until(open_deadline), if channel.is_none() || pending => break,
            _ = tokio::time::sleep_until(next.into()) => rtc.handle_input(Input::Timeout(Instant::now()))?,
            packet = sockets.receive(&mut buf) => {
                let (len, source, addr) = packet?;
                if !sockets.permits(addr,source) { continue; }
                if let Ok(contents) = buf[..len].try_into() {
                    let packet = Receive { proto: Protocol::Udp, source, destination: addr, contents };
                    let input = Input::Receive(Instant::now(), packet);
                    if rtc.accepts(&input) { rtc.handle_input(input)?; }
                }
            }
            Some((id, heavy, outcome)) = reads.next(), if !reads.is_empty() => {
                if heavy {
                    active_heavy = active_heavy.saturating_sub(1);
                }
                let still_active = active_reads.remove(&id).is_some();
                if let Ok(res) = outcome {
                    let bytes = res?;
                    if still_active {
                        pending_responses.push_back((id, bytes));
                    }
                }
            }
            outcome = async {
                active_write.as_mut().expect("guarded").await
            }, if active_write.is_some() => {
                active_write = None;
                let (id, bytes) = outcome?;
                pending_responses.push_back((id, bytes));
            }
            evt = events.recv(), if channel.is_some() && !pending => {
                match evt {
                    Ok(event) => {
                        if (web || is_chat(&event)) && should_deliver_event(&event, focus.as_ref()) {
                            event_queue.push(event);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!("WebRTC event stream lagged by {skipped} events; resyncing");
                        event_queue.on_lagged();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_protocol::{TaskAction, TaskActivity, TaskProgress};
    use chrono::Utc;

    fn make_call(id: u32, path: &str) -> Call {
        Call {
            id,
            path: path.into(),
            method: MethodName::Get,
            body: None,
        }
    }

    #[test]
    fn focus_filter_blocks_background_stream_but_keeps_global_events() {
        let focused = Uuid::new_v4();
        let other = Uuid::new_v4();
        let term = Uuid::new_v4();
        let f = Focus {
            chat_id: Some(focused),
            terminal_id: Some(term),
        };
        let active_delta = ServerEvent::ChatDelta {
            chat_id: focused,
            message_id: 1,
            offset: 0,
            text: "hi".into(),
            progress: None,
        };
        let bg_delta = ServerEvent::ChatDelta {
            chat_id: other,
            message_id: 2,
            offset: 0,
            text: "noise".into(),
            progress: None,
        };
        let bg_summary = ServerEvent::ChatSummary {
            chat_id: other,
            message_id: 2,
            summary: "big summary".into(),
        };
        let bg_finished = ServerEvent::ChatFinished {
            chat_id: other,
            message_id: 2,
            task_id: None,
            status: ace_protocol::ReplyStatus::Completed,
            is_check: false,
            turn_done: true,
            needs_input: false,
            requires_approval: false,
            title: Some("Other".into()),
            summary: Some("Done".into()),
            failure_verdict: None,
        };
        let bg_term = ServerEvent::TerminalOutput {
            id: Uuid::new_v4(),
            seq: 1,
            data: "spam".into(),
        };
        let active_term = ServerEvent::TerminalOutput {
            id: term,
            seq: 1,
            data: "ok".into(),
        };

        assert!(should_deliver_event(&active_delta, Some(&f)));
        assert!(!should_deliver_event(&bg_delta, Some(&f)));
        assert!(!should_deliver_event(&bg_summary, Some(&f)));
        assert!(should_deliver_event(&bg_finished, Some(&f)));
        assert!(!should_deliver_event(&bg_term, Some(&f)));
        assert!(should_deliver_event(&active_term, Some(&f)));
        // Before any focus packet arrives, everything is delivered for compatibility.
        assert!(should_deliver_event(&bg_delta, None));
    }

    #[test]
    fn event_queue_coalesces_snapshots_and_adjacent_deltas() {
        let cid = Uuid::new_v4();
        let mut q = EventQueue::default();

        q.push(ServerEvent::ChatSummary {
            chat_id: cid,
            message_id: 7,
            summary: "step 1".into(),
        });
        q.push(ServerEvent::ChatSummary {
            chat_id: cid,
            message_id: 7,
            summary: "step 1\n\nstep 2".into(),
        });
        q.push(ServerEvent::ChatActivity {
            chat_id: cid,
            message_id: 7,
            activity: TaskActivity {
                action: TaskAction::ReadFiles,
                finished: false,
                at: Utc::now(),
            },
            progress: Some(TaskProgress {
                revision: 1,
                ..Default::default()
            }),
        });
        q.push(ServerEvent::ChatActivity {
            chat_id: cid,
            message_id: 7,
            activity: TaskActivity {
                action: TaskAction::ReadFiles,
                finished: true,
                at: Utc::now(),
            },
            progress: Some(TaskProgress {
                revision: 2,
                ..Default::default()
            }),
        });
        q.push(ServerEvent::ChatDelta {
            chat_id: cid,
            message_id: 7,
            offset: 0,
            text: "hello ".into(),
            progress: None,
        });
        q.push(ServerEvent::ChatDelta {
            chat_id: cid,
            message_id: 7,
            offset: 6,
            text: "world".into(),
            progress: None,
        });
        q.push(ServerEvent::ChatCatalogChanged);
        q.push(ServerEvent::ChatCatalogChanged);

        let drained: Vec<_> = std::iter::from_fn(|| q.pop_front()).collect();
        assert_eq!(drained.len(), 4);
        assert!(matches!(
            &drained[0],
            ServerEvent::ChatSummary { summary, .. } if summary == "step 1\n\nstep 2"
        ));
        assert!(matches!(
            &drained[1],
            ServerEvent::ChatActivity { progress: Some(p), .. } if p.revision == 2
        ));
        assert!(matches!(
            &drained[2],
            ServerEvent::ChatDelta { offset: 0, text, .. } if text == "hello world"
        ));
        assert!(matches!(&drained[3], ServerEvent::ChatCatalogChanged));
    }

    #[test]
    fn workspace_unread_keeps_the_latest_total_per_workspace() {
        let mut queue = EventQueue::default();
        for (workspace_id, unread_chats) in [(1, 4), (2, 3), (1, 0)] {
            let event = ServerEvent::ChatWorkspaceUnread {
                workspace_id,
                unread_chats,
            };
            assert!(is_chat(&event));
            assert!(should_deliver_event(&event, Some(&Focus::default())));
            queue.push(event);
        }
        let mut totals = Vec::new();
        while let Some(ServerEvent::ChatWorkspaceUnread {
            workspace_id,
            unread_chats,
        }) = queue.pop_front()
        {
            totals.push((workspace_id, unread_chats));
        }
        totals.sort_unstable();
        assert_eq!(totals, [(1, 0), (2, 3)]);
    }

    #[test]
    fn read_scheduler_reserves_slots_for_navigation_ahead_of_heavy_reads() {
        let mut waiting = VecDeque::from([
            make_call(1, "media?path=a.png&encoding=base64"),
            make_call(2, "providers/antigravity/models?details=true"),
            make_call(3, "chats/abc/messages"),
        ]);
        let first = pop_next_read(&mut waiting, 0).unwrap();
        assert_eq!(
            first.id, 3,
            "chat messages should jump ahead of media/models"
        );
        let second = pop_next_read(&mut waiting, 0).unwrap();
        assert_eq!(second.id, 1);
        let third = pop_next_read(&mut waiting, 1).unwrap();
        assert_eq!(third.id, 2);
        waiting.push_back(make_call(4, "media?path=b.png&encoding=base64"));
        assert!(
            pop_next_read(&mut waiting, MAX_HEAVY_READS).is_none(),
            "heavy reads must not consume the reserved navigation slots"
        );
    }

    #[test]
    fn inbound_parses_calls_cancellations_and_focus() {
        let cid = Uuid::new_v4();
        let cancel: Inbound = serde_json::from_str(r#"{"cancel":42}"#).unwrap();
        assert!(matches!(cancel, Inbound::Cancel { cancel: 42 }));
        let focus: Inbound =
            serde_json::from_str(&format!(r#"{{"focus":{{"chat_id":"{cid}"}}}}"#)).unwrap();
        assert!(matches!(
            focus,
            Inbound::Focus { focus: Focus { chat_id: Some(c), terminal_id: None } } if c == cid
        ));
        let call: Inbound =
            serde_json::from_str(r#"{"id":7,"path":"chats","method":"GET"}"#).unwrap();
        assert!(matches!(call, Inbound::Call(Call { id: 7, .. })));
    }

    #[test]
    fn terminal_removed_is_delivered_globally_and_prunes_stale_terminal_events() {
        let tid = Uuid::new_v4();
        let other = Uuid::new_v4();
        let focus = Focus {
            chat_id: None,
            terminal_id: Some(other),
        };
        let removed = ServerEvent::TerminalRemoved { id: tid };
        assert!(is_chat(&removed));
        assert!(should_deliver_event(&removed, Some(&focus)));

        let mut q = EventQueue::default();
        let now = Utc::now();
        q.push(ServerEvent::TerminalUpdated(
            ace_protocol::TerminalSession {
                id: tid,
                title: "Shell".into(),
                workspace_id: Some(1),
                workspace_path: "/tmp".into(),
                kind: ace_protocol::TerminalKind::Shell,
                provider: None,
                launcher: None,
                status: ace_protocol::TerminalStatus::Running,
                exit_code: None,
                cols: 80,
                rows: 24,
                created_at: now,
                updated_at: now,
            },
        ));
        q.push(ServerEvent::TerminalOutput {
            id: tid,
            seq: 1,
            data: "hello".into(),
        });
        q.push(ServerEvent::TerminalOutput {
            id: other,
            seq: 1,
            data: "keep".into(),
        });
        q.push(ServerEvent::TerminalRemoved { id: tid });
        q.push(ServerEvent::TerminalRemoved { id: tid });

        let drained: Vec<_> = std::iter::from_fn(|| q.pop_front()).collect();
        assert_eq!(drained.len(), 2);
        assert!(matches!(
            &drained[0],
            ServerEvent::TerminalOutput { id, .. } if *id == other
        ));
        assert!(matches!(
            &drained[1],
            ServerEvent::TerminalRemoved { id } if *id == tid
        ));
    }
}
