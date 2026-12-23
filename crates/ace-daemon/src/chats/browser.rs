//! Opt-in local demo. The private task channel owns the tab for its entire
//! lifetime. Dropping the request, stopping the task or losing the viewer
//! ends the session. Only an explicit handback can produce a success result.
mod cdp;

use super::{
    App, AppState, Error, RunId, ServerEvent, TaskAction, TaskActivity, announce, bad, err, find,
    send_desktop_notification,
    subagent_approvals::{CreateApproval, Resolution},
};
use crate::{pairing::Access, pwa};
use ace_agents::chat::browser::Task;
use ace_protocol::SubagentApproval;
use axum::{
    Extension, Router,
    extract::{
        ConnectInfo, Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

pub fn routes(s: &AppState) -> Router<Arc<AppState>> {
    if s.permissions.browser.get().is_none() {
        return Router::new();
    }
    Router::new().route("/api/chats/{chat}/browser-handoff/{id}", get(claim))
}

/// Pin one existing HTTPS pairing at boot. There is no HTTP operation to
/// designate a viewer, replace a revoked device or start an agent handoff.
pub fn enable(s: &Arc<AppState>, status: &pwa::Status) -> anyhow::Result<()> {
    if std::env::var("ACE_BROWSER_HANDOFF").as_deref() != Ok("1") {
        return Ok(());
    }
    anyhow::ensure!(
        cfg!(target_os = "linux") && status.local_only,
        "Browser Handoff requires Linux and loopback HTTPS"
    );
    let id = std::env::var("ACE_BROWSER_VIEWER")
        .ok()
        .and_then(|id| id.parse::<Uuid>().ok())
        .ok_or_else(|| anyhow::anyhow!("Set ACE_BROWSER_VIEWER to the paired HTTPS device ID"))?;
    let device = s
        .store
        .device_hash(id)?
        .filter(|d| d.starts_with("pwa-device:"))
        .ok_or_else(|| anyhow::anyhow!("Browser Handoff needs a valid HTTPS pairing"))?;
    let (tx, mut rx) = mpsc::channel::<Task>(8);
    anyhow::ensure!(s.permissions.browser.set(tx).is_ok(), "Viewer already set");
    let weak = Arc::downgrade(s);
    tokio::spawn(async move {
        while let Some(task) = rx.recv().await {
            let Some(state) = weak.upgrade() else { break };
            let viewer = device.clone();
            tokio::spawn(async move {
                // A malformed request closes the private channel without
                // logging provider bytes or forwarding any browser errors.
                let _ = request(state, task, viewer).await;
            });
        }
    });
    Ok(())
}

/// Revoke any pending handoff before the daemon drains requests.
pub(crate) fn shutdown(s: &AppState) {
    for ((chat, _), run) in s.chat_runs.lock().iter_mut() {
        if let Some(id) = run.waiting_approval
            && let Some(a) = s.subagent_approvals.peek_pending(*chat, id)
            && a.browser_handoff
        {
            s.subagent_approvals
                .cancel_for_task(*chat, a.task_id, "Host shutting down");
        }
        run.browser = None;
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Handoff {
        reason: String,
        browser: cdp::Browser,
    },
    Finish {},
}

// One bounded request and at most one fixed follow-up. Neither request
// supplies a task, context, device, URL, target ID, CDP method or script.
async fn receive(stream: &mut UnixStream) -> Option<Request> {
    let size = usize::from(stream.read_u16().await.ok()?);
    if size > 1024 {
        return None;
    }
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn respond(stream: &mut UnixStream, result: Value) -> std::io::Result<()> {
    let bytes = result.to_string();
    stream.write_u16(bytes.len() as u16).await?;
    stream.write_all(bytes.as_bytes()).await
}

pub(super) struct Slot {
    device: String,
    claim: oneshot::Sender<WebSocket>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Returned,
    Cancelled,
    Expired,
    Revoked,
    Disconnected,
    Failed,
}

struct Waiting<'a> {
    state: &'a AppState,
    approval: SubagentApproval,
}

impl Waiting<'_> {
    fn hand_back(&self) -> anyhow::Result<()> {
        let a = &self.approval;
        let mut runs = self.state.chat_runs.lock();
        let Some(run) = runs
            .get_mut(&(a.chat_id, RunId::Task(a.task_id)))
            .filter(|r| {
                r.waiting_approval == Some(a.id) && r.cancel.is_some() && r.message == a.message_id
            })
        else {
            anyhow::bail!("Task ended")
        };
        anyhow::ensure!(
            self.state
                .subagent_approvals
                .return_handoff(a.chat_id, a.id)
        );
        run.waiting_approval = None;
        self.activity(run, true);
        Ok(())
    }

    fn activity(&self, run: &mut super::Run, finished: bool) {
        run.idle_paused.send_replace(!finished);
        let activity = TaskActivity {
            action: TaskAction::WaitApproval,
            at: Utc::now(),
            finished,
        };
        run.activity = Some(activity);
        let _ = self.state.events.send(ServerEvent::ChatActivity {
            chat_id: self.approval.chat_id,
            message_id: self.approval.message_id,
            activity,
            progress: None,
        });
        if let Ok(chat) = find(self.state, self.approval.chat_id) {
            announce(self.state, &chat);
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let a = &self.approval;
        let mut runs = self.state.chat_runs.lock();
        if let Some(run) = runs.get_mut(&(a.chat_id, RunId::Task(a.task_id)))
            && run.waiting_approval == Some(a.id)
        {
            self.state.subagent_approvals.cancel_for_task(
                a.chat_id,
                a.task_id,
                "Browser handoff ended",
            );
            run.browser = None;
            run.waiting_approval = None;
            self.activity(run, true);
        }
    }
}

async fn request(s: Arc<AppState>, task: Task, device: String) -> Result<(), Error> {
    let Task {
        chat: chat_id,
        task: task_id,
        message,
        mut stream,
    } = task;
    let Ok(Some(Request::Handoff { reason, browser })) =
        timeout(Duration::from_secs(30), receive(&mut stream)).await
    else {
        return Ok(());
    };
    let reason = reason.trim();
    if reason.is_empty() || reason.len() > 180 || reason.contains(char::is_control) {
        return Err(bad("Provide a short public reason (up to 180 bytes)."));
    }
    let mut changes = s.device_changes.subscribe();
    let revoked =
        async { while s.store.device_valid(&device) && changes.changed().await.is_ok() {} };
    tokio::pin!(revoked);
    if !s.store.device_valid(&device) {
        return Ok(());
    }
    let (tx, rx) = oneshot::channel();
    let (waiting, mut stop, mut resolved, title) = {
        let mut runs = s.chat_runs.lock();
        let chat = find(&s, chat_id)?;
        let run = runs
            .get_mut(&(chat_id, RunId::Task(task_id)))
            .filter(|r| {
                !chat.archived
                    && r.message == message
                    && r.cancel.is_some()
                    && r.waiting_approval.is_none()
                    && !r.checking
                    && !r.consulting
                    && r.pending.is_none()
                    && r.in_flight.is_none()
            })
            .ok_or_else(|| err(StatusCode::CONFLICT, "This task cannot request a handoff."))?;
        let approval = s
            .subagent_approvals
            .create_handoff(CreateApproval {
                chat_id,
                task_id,
                message_id: run.message,
                title: "Browser handoff · Practice only".into(),
                question: reason.into(),
                detail: Some(
                    "Offline simulation. Never enter personal information or real credentials."
                        .into(),
                ),
                orchestrator_note: None,
            })
            .map_err(|_| err(StatusCode::CONFLICT, "Another request is pending."))?;
        let (_, resolved) = s
            .subagent_approvals
            .subscribe(chat_id, approval.id, Some(task_id))
            .ok_or_else(|| err(StatusCode::CONFLICT, "Request expired."))?;
        run.waiting_approval = Some(approval.id);
        run.browser = Some(Slot {
            device: device.clone(),
            claim: tx,
        });
        let waiting = Waiting {
            state: &s,
            approval,
        };
        waiting.activity(run, false);
        (waiting, run.stop_signal.subscribe(), resolved, chat.title)
    };
    let a = &waiting.approval;
    let _ = s.events.send(ServerEvent::ChatSubagentApprovalRequested {
        id: a.id,
        chat_id,
        task_id,
        message_id: a.message_id,
        chat_title: Some(title),
        title: a.title.clone(),
        summary: Some("Browser handoff".into()),
    });
    if !cfg!(test) && std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_none() {
        send_desktop_notification(
            task_id,
            "ACE · Browser handoff".into(),
            "Open the paired local viewer for a simulated sign-in.".into(),
            false,
        );
    }
    let limit = (a.expires_at - Utc::now()).to_std().unwrap_or_default();
    let (outcome, returned) = tokio::select! {
        biased;
        _ = stop.changed() => (Outcome::Cancelled, None),
        _ = &mut revoked => (Outcome::Revoked, None),
        // EOF and pipelined commands both invalidate the session.
        _ = stream.read_u8() => return Ok(()),
        resolution = resolved.wait_for(|state| !matches!(state, Resolution::Pending)) => {
            (if resolution.is_ok_and(|r| *r == Resolution::Expired) { Outcome::Expired } else { Outcome::Cancelled }, None)
        },
        _ = tokio::time::sleep(limit) => (Outcome::Expired, None),
        result = run_demo(browser, rx) => match result {
            Ok((Outcome::Returned, Some((tab, socket)))) if s.store.device_valid(&device)
                && waiting.hand_back().is_ok() => (Outcome::Returned, Some((tab, socket))),
            Ok((Outcome::Returned, _)) => (Outcome::Cancelled, None),
            Ok(other) => other,
            Err(_) => (Outcome::Failed, None),
        },
    };
    drop(waiting);
    let reply = json!({"action": outcome, "simulated_sign_in": returned.is_some()});
    let Some((mut tab, mut socket)) = returned else {
        let _ = respond(&mut stream, reply).await;
        return Ok(());
    };
    // The same private channel, device and task must still be alive. Even
    // after explicit return, never expose the tab or a general CDP interface.
    tokio::select! {
        biased;
        _ = stop.changed() => {},
        _ = &mut revoked => {},
        _ = tokio::time::sleep(Duration::from_secs(30)) => {},
        _ = async {
            let _ = timeout(Duration::from_secs(1), socket.send(Message::Text("returned".into()))).await;
            drop(socket);
            if respond(&mut stream, reply).await.is_ok()
                && matches!(receive(&mut stream).await, Some(Request::Finish {}))
                && s.store.device_valid(&device)
            {
                let completed = tab.finish().await.unwrap_or(false);
                let _ = respond(&mut stream, json!({"completed": completed})).await;
            }
        } => {},
    }
    tab.close().await;
    Ok(())
}

async fn claim(
    State(s): App,
    Path((chat, id)): Path<(Uuid, Uuid)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Extension(access): Extension<Access>,
    origin: Option<Extension<pwa::Origin>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<impl IntoResponse, StatusCode> {
    // The pairing middleware validated the HTTPS host, origin and cookie.
    // A WebSocket GET must also explicitly carry the expected Origin.
    let (Some(Extension(origin)), Some(device)) = (origin, access.0) else {
        return Err(StatusCode::FORBIDDEN);
    };
    if !peer.ip().is_loopback()
        || headers
            .get(header::ORIGIN)
            .is_none_or(|v| v != origin.0.as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut runs = s.chat_runs.lock();
    let pending = s
        .subagent_approvals
        .peek_pending(chat, id)
        .filter(|a| a.browser_handoff)
        .ok_or(StatusCode::GONE)?;
    // Atomic claim. Only this socket gets access, even if another paired
    // device or a second tab races the upgrade. No grant in URLs or events.
    let slot = runs
        .get_mut(&(chat, RunId::Task(pending.task_id)))
        .filter(|run| {
            run.message == pending.message_id
                && run.cancel.is_some()
                && run.waiting_approval == Some(id)
        })
        .filter(|run| {
            run.browser
                .as_ref()
                .is_some_and(|slot| slot.device == device)
        })
        .and_then(|run| run.browser.take())
        .ok_or(StatusCode::CONFLICT)?;
    Ok(upgrade
        .max_message_size(512)
        .max_frame_size(512)
        .on_upgrade(move |socket| async move {
            let _ = slot.claim.send(socket);
        }))
}

async fn run_demo(
    browser: cdp::Browser,
    rx: oneshot::Receiver<WebSocket>,
) -> anyhow::Result<(Outcome, Option<(cdp::Tab, WebSocket)>)> {
    // No browser resources or page until the assigned viewer claims.
    let mut socket = rx.await?;
    let mut tab = timeout(Duration::from_secs(12), cdp::Tab::launch(browser)).await??;
    let result = interact(&mut tab, &mut socket).await?;
    if result == Outcome::Returned {
        Ok((result, Some((tab, socket))))
    } else {
        tab.close().await;
        Ok((result, None))
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    Frame {
        low_data: bool,
        #[serde(default)]
        refresh: bool,
    },
    Tap {
        x: u32,
        y: u32,
    },
    Scroll {
        delta: i32,
    },
    Digits {
        text: String,
    },
    Backspace {},
    Enter {},
    Handback {
        confirmation: Option<Uuid>,
    },
    Cancel {},
}

async fn send(socket: &mut WebSocket, message: Message) -> anyhow::Result<()> {
    timeout(Duration::from_secs(5), socket.send(message)).await??;
    Ok(())
}

async fn interact(tab: &mut cdp::Tab, socket: &mut WebSocket) -> anyhow::Result<Outcome> {
    let mut last = bytes::Bytes::new();
    let mut next_frame = Instant::now();
    let mut confirmation = None;
    let mut window = Instant::now();
    let mut messages = 0;
    loop {
        let Ok(Some(Ok(Message::Text(data)))) =
            timeout(Duration::from_secs(30), socket.recv()).await
        else {
            return Ok(Outcome::Disconnected);
        };
        if window.elapsed() >= Duration::from_secs(1) {
            window = Instant::now();
            messages = 0;
        }
        messages += 1;
        anyhow::ensure!(messages <= 120, "Viewer input limit exceeded");
        match serde_json::from_str::<Input>(&data)? {
            Input::Cancel {} => return Ok(Outcome::Cancelled),
            Input::Handback {
                confirmation: received,
            } => {
                if let Some(expected) = confirmation {
                    anyhow::ensure!(received == Some(expected) && tab.signed_in().await?);
                    return Ok(Outcome::Returned);
                }
                send(socket, Message::Text("incomplete".into())).await?;
            }
            Input::Frame { low_data, refresh } => {
                // Pull only, at most one capture in flight. Skip identical images.
                sleep_until(next_frame).await;
                next_frame =
                    Instant::now() + Duration::from_millis(if low_data { 500 } else { 160 });
                let image = bytes::Bytes::from(tab.capture(low_data).await?);
                if !refresh && image == last {
                    send(socket, Message::Text("same".into())).await?;
                } else {
                    last = image;
                    send(socket, Message::Binary(last.clone())).await?;
                    if confirmation.is_none() && tab.signed_in().await? {
                        // A command queued before sign-in or copied from an
                        // earlier session cannot release this task.
                        let token = Uuid::new_v4();
                        confirmation = Some(token);
                        send(socket, Message::Text(format!("ready:{token}").into())).await?;
                    }
                }
            }
            _ if confirmation.is_some() => continue,
            Input::Tap { x, y } => tab.tap(x, y).await?,
            Input::Digits { text } => tab.type_digits(&text).await?,
            Input::Scroll { delta } => tab.scroll(delta).await?,
            Input::Backspace {} => tab.key(false).await?,
            Input::Enter {} => tab.key(true).await?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn task_channel_is_bounded_and_has_no_caller_selected_target() {
        let (mut worker, mut host) = UnixStream::pair().unwrap();
        for extra in [
            json!({"task_id": Uuid::new_v4()}),
            json!({"url": "about:blank"}),
            json!({"profile": "/tmp"}),
            json!({"method": "Page.navigate"}),
            json!({"device": "other"}),
        ] {
            let mut message = json!({"action":"handoff", "reason":"practice", "browser":"brave"});
            message
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            respond(&mut worker, message).await.unwrap();
            assert!(receive(&mut host).await.is_none());
        }
        respond(&mut worker, json!({"action":"finish","script":"ignored"}))
            .await
            .unwrap();
        assert!(receive(&mut host).await.is_none());
        worker.write_u16(1025).await.unwrap();
        drop(worker);
        assert!(receive(&mut host).await.is_none());
    }

    #[test]
    fn viewer_rejects_extra_fields_and_unrecognized_actions() {
        for value in [
            json!({"type":"handback","script":"ignored"}),
            json!({"type":"enter","text":"abc"}),
            json!({"type":"digits","text":"1","key":1}),
            json!({"type":"frame","low_data":false,"target":"another-tab"}),
            json!({"type":"Runtime.evaluate"}),
        ] {
            assert!(serde_json::from_value::<Input>(value).is_err());
        }
    }
}
