use crate::chat::{
    Review,
    permissions::{Permissions, Source},
};
use crate::providers::{build_provider_command, which_binary};
use crate::worktree::create_isolated_worktree;
use ace_protocol::{AgentProviderKind, AgentSession, AgentStatus, SpawnAgentRequest};
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use uuid::Uuid;

pub type LogCallback = Arc<dyn Fn(Uuid, String, String) + Send + Sync>;
pub type UpdateCallback = Arc<dyn Fn(AgentSession) + Send + Sync>;
pub type WatchdogCallback = Arc<dyn Fn(Uuid, String, String) + Send + Sync>;

/// Manages live async CLI agent subprocesses with Active Watchdog stall detection,
/// bounded output streaming, and automatic hung-process recovery.
pub struct AgentManager {
    permissions: Arc<Permissions>,
    sessions: Mutex<HashMap<Uuid, AgentSession>>,
    cancellers: Mutex<HashMap<Uuid, oneshot::Sender<()>>>,
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// Cap the temporary line as well as the log ring. A tool can stream
// arbitrarily many bytes without a newline.
async fn drain_log(
    pipe: impl AsyncRead + Unpin,
    last: Arc<AtomicU64>,
    log: LogCallback,
    id: Uuid,
    level: &'static str,
) -> u32 {
    let mut reader = BufReader::new(pipe);
    let mut count = 0u32;
    let mut buf = Vec::new();
    let mut continuation = false;
    loop {
        buf.clear();
        match (&mut reader).take(4096).read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return count,
            Ok(_) => {
                last.store(unix_now_secs(), Ordering::Relaxed);
                if !continuation {
                    count = count.saturating_add(1);
                    let line = String::from_utf8_lossy(&buf);
                    log(
                        id,
                        level.into(),
                        line.trim_end_matches(['\r', '\n'])
                            .chars()
                            .take(600)
                            .collect(),
                    );
                }
                continuation = !buf.ends_with(b"\n");
            }
        }
    }
}

impl AgentManager {
    pub fn new(initial: Vec<AgentSession>, permissions: Arc<Permissions>) -> Self {
        let mut map = HashMap::new();
        for mut s in initial {
            if s.status == AgentStatus::Running || s.status == AgentStatus::Stalled {
                s.status = AgentStatus::Stopped;
            }
            map.insert(s.id, s);
        }
        Self {
            sessions: Mutex::new(map),
            permissions,
            cancellers: Mutex::new(HashMap::new()),
        }
    }

    pub fn list(&self) -> Vec<AgentSession> {
        let mut items: Vec<_> = self.sessions.lock().values().cloned().collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
        items
    }

    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .values()
            .filter(|a| {
                matches!(
                    a.status,
                    AgentStatus::Running | AgentStatus::Stalled | AgentStatus::WaitingApproval
                )
            })
            .count()
    }

    pub fn stop(&self, id: Uuid, on_update: &UpdateCallback) -> Option<AgentSession> {
        if let Some(tx) = self.cancellers.lock().remove(&id) {
            let _ = tx.send(());
        }
        let mut sessions = self.sessions.lock();
        if let Some(s) = sessions.get_mut(&id) {
            s.status = AgentStatus::Stopped;
            s.updated_at = Utc::now();
            let cloned = s.clone();
            drop(sessions);
            on_update(cloned.clone());
            return Some(cloned);
        }
        None
    }

    pub fn stop_all(&self, on_update: &UpdateCallback) -> usize {
        let ids: Vec<Uuid> = self
            .sessions
            .lock()
            .values()
            .filter(|a| a.status == AgentStatus::Running || a.status == AgentStatus::Stalled)
            .map(|a| a.id)
            .collect();
        let count = ids.len();
        for id in ids {
            self.stop(id, on_update);
        }
        count
    }

    pub fn spawn(
        self: &Arc<Self>,
        req: SpawnAgentRequest,
        loop_id: Option<Uuid>,
        on_log: LogCallback,
        on_update: UpdateCallback,
        on_watchdog: WatchdogCallback,
    ) -> AgentSession {
        let id = Uuid::new_v4();
        let name = req
            .name
            .clone()
            .unwrap_or_else(|| format!("{}-{}", req.provider, &id.to_string()[..4]));

        let wt = if req.isolate_worktree {
            create_isolated_worktree(&req.workspace_path, &name, id).ok()
        } else {
            None
        };

        let (worktree_path, branch, run_dir) = match wt {
            Some(handle) if handle.isolated => (
                Some(handle.path.to_string_lossy().to_string()),
                Some(handle.branch),
                handle.path.to_string_lossy().to_string(),
            ),
            _ => (None, None, req.workspace_path.clone()),
        };

        let now = Utc::now();
        let stall_timeout_secs = req.stall_timeout_secs.max(1);
        let auto_recover = req.auto_recover;

        let session = AgentSession {
            id,
            name: name.clone(),
            provider: req.provider.clone(),
            mode: req.mode.clone(),
            status: AgentStatus::Running,
            workspace_path: req.workspace_path.clone(),
            worktree_path,
            branch,
            prompt: req.prompt.clone(),
            loop_id,
            context_pressure_pct: 8,
            stall_timeout_secs,
            auto_recover,
            last_activity_at: now,
            created_at: now,
            updated_at: now,
        };

        self.sessions.lock().insert(id, session.clone());
        on_update(session.clone());

        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        self.cancellers.lock().insert(id, cancel_tx);

        let mgr = Arc::clone(self);
        let provider = req.provider;
        let prompt = req.prompt;

        tokio::spawn(async move {
            let Some((binary, args)) = build_provider_command(&provider, &prompt) else {
                on_log(
                    id,
                    "warn".into(),
                    "Use a context to run a custom provider".into(),
                );
                mgr.finish_session(id, AgentStatus::Failed, 15, &on_update);
                return;
            };

            if which_binary(&binary).is_none() && provider != AgentProviderKind::Shell {
                on_log(
                    id,
                    "warn".into(),
                    format!(
                        "Provider binary '{}' not installed on host PATH. Install it or switch provider in ACE settings.",
                        binary
                    ),
                );
                mgr.finish_session(id, AgentStatus::Failed, 15, &on_update);
                return;
            }

            let permit = tokio::select! {
                biased;
                _ = &mut cancel_rx => {
                    mgr.finish_session(id, AgentStatus::Stopped, 0, &on_update);
                    return;
                }
                permit = crate::memory::Permit::acquire(ace_protocol::Workload::Agent { agent_id: id }) => permit,
            };
            on_log(
                id,
                "info".into(),
                format!(
                    "Launching {} in {} (watchdog: {}s silence limit, auto-recover: {})",
                    binary, run_dir, stall_timeout_secs, auto_recover
                ),
            );

            if provider == AgentProviderKind::Antigravity || req.mode.is_some() {
                let target = ace_protocol::ChatTarget::from_mode(provider, req.mode);
                let review = Review {
                    permissions: mgr.permissions.clone(),
                    source: Source::Agent {
                        agent_id: id,
                        title: name,
                    },
                };
                let watch_mgr = mgr.clone();
                let watch_update = on_update.clone();
                let stalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let triggered = stalled.clone();
                let label = target.provider.to_string();
                let watchdog = crate::chat::Watchdog {
                    limit: Duration::from_secs(stall_timeout_secs),
                    on_stall: Some(Box::new(move || {
                        triggered.store(true, Ordering::Relaxed);
                        watch_mgr.mark_stalled(id, &watch_update);
                        on_watchdog(
                            id,
                            format!("{label} stalled"),
                            format!("{label} has been silent for {stall_timeout_secs} seconds."),
                        );
                        auto_recover
                    })),
                };
                let result = crate::chat::run_iteration(
                    permit,
                    std::path::Path::new(&run_dir),
                    &prompt,
                    &target,
                    None,
                    review,
                    watchdog,
                    async {
                        let _ = cancel_rx.await;
                        Ok(())
                    },
                )
                .await;
                let status = match result {
                    Ok(Some(text)) => {
                        for line in text.lines() {
                            on_log(id, "info".into(), line.chars().take(600).collect());
                        }
                        AgentStatus::Completed
                    }
                    Ok(None) => AgentStatus::Stopped,
                    Err(e) => {
                        on_log(id, "error".into(), e.to_string());
                        if auto_recover && stalled.load(Ordering::Relaxed) {
                            AgentStatus::Stalled
                        } else {
                            AgentStatus::Failed
                        }
                    }
                };
                mgr.finish_session(id, status, 15, &on_update);
                return;
            }
            let mut cmd = Command::new(&binary);
            cmd.args(&args)
                .current_dir(&run_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            #[cfg(unix)]
            cmd.process_group(0);
            let Ok(mut child) = permit.configure(&mut cmd).and_then(|()| Ok(cmd.spawn()?)) else {
                on_log(
                    id,
                    "error".into(),
                    format!("Failed to spawn process '{}'", binary),
                );
                mgr.finish_session(id, AgentStatus::Failed, 20, &on_update);
                return;
            };

            let last_activity = Arc::new(AtomicU64::new(unix_now_secs()));
            let mut out_task = tokio::spawn(drain_log(
                child.stdout.take().unwrap(),
                last_activity.clone(),
                on_log.clone(),
                id,
                "info",
            ));
            let mut err_task = tokio::spawn(drain_log(
                child.stderr.take().unwrap(),
                last_activity.clone(),
                on_log.clone(),
                id,
                "warn",
            ));

            // Active Watchdog timer: detects silent/hung subprocesses automatically
            let (stall_tx, mut stall_rx) = oneshot::channel::<u64>();
            let watch_act = Arc::clone(&last_activity);
            let watch_mgr = Arc::clone(&mgr);
            let watch_upd = Arc::clone(&on_update);
            let watch_alert = Arc::clone(&on_watchdog);
            let watch_name = name.clone();
            let watchdog_task = tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_millis(500));
                let mut alerted = false;
                loop {
                    ticker.tick().await;
                    let silent_for =
                        unix_now_secs().saturating_sub(watch_act.load(Ordering::Relaxed));
                    if silent_for >= stall_timeout_secs {
                        if !alerted {
                            alerted = true;
                            watch_mgr.mark_stalled(id, &watch_upd);
                            let msg = if auto_recover {
                                format!(
                                    "Watchdog caught stalled agent {} after {} seconds of silence and terminated the hung process.",
                                    watch_name, silent_for
                                )
                            } else {
                                format!(
                                    "Heads up: agent {} has been silent for {} seconds. Say stop or inspect to intervene.",
                                    watch_name, silent_for
                                )
                            };
                            watch_alert(id, format!("Agent {} stalled", watch_name), msg);
                        }
                        if auto_recover {
                            let _ = stall_tx.send(silent_for);
                            break;
                        }
                    }
                }
            });

            let final_status = tokio::select! {
                _ = &mut cancel_rx => {
                    crate::chat::terminate(&mut child).await;
                    on_log(id, "warn".into(), "Agent stopped by user".into());
                    AgentStatus::Stopped
                }
                Ok(silent_secs) = &mut stall_rx => {
                    crate::chat::terminate(&mut child).await;
                    on_log(
                        id,
                        "error".into(),
                        format!(
                            "Active Watchdog terminated hung agent after {}s of zero output",
                            silent_secs
                        ),
                    );
                    AgentStatus::Stalled
                }
                res = child.wait() => {
                    match res {
                        Ok(st) if st.success() => {
                            on_log(id, "info".into(), "Agent completed cleanly (exit 0)".into());
                            AgentStatus::Completed
                        }
                        Ok(st) => {
                            on_log(id, "error".into(), format!("Agent exited with status {}", st));
                            AgentStatus::Failed
                        }
                        Err(err) => {
                            on_log(id, "error".into(), format!("Process wait error: {}", err));
                            AgentStatus::Failed
                        }
                    }
                }
            };

            watchdog_task.abort();
            let final_status =
                if let Err(error) = permit.finish(final_status == AgentStatus::Completed).await {
                    on_log(id, "error".into(), error.to_string());
                    AgentStatus::Failed
                } else {
                    final_status
                };
            // A detached service can keep the inherited pipes open.
            let line_count = tokio::time::timeout(Duration::from_secs(1), async {
                let (lines, _) = tokio::join!(&mut out_task, &mut err_task);
                lines.unwrap_or(0)
            })
            .await
            .unwrap_or(0);
            out_task.abort();
            err_task.abort();
            let pressure = ((line_count / 6) + 12).min(95) as u8;
            mgr.finish_session(id, final_status, pressure, &on_update);
        });

        session
    }

    fn mark_stalled(&self, id: Uuid, on_update: &UpdateCallback) {
        let mut sessions = self.sessions.lock();
        if let Some(s) = sessions.get_mut(&id)
            && s.status == AgentStatus::Running
        {
            s.status = AgentStatus::Stalled;
            s.updated_at = Utc::now();
            let cloned = s.clone();
            drop(sessions);
            on_update(cloned);
        }
    }

    fn finish_session(
        &self,
        id: Uuid,
        status: AgentStatus,
        pressure: u8,
        on_update: &UpdateCallback,
    ) {
        self.cancellers.lock().remove(&id);
        let mut sessions = self.sessions.lock();
        if let Some(s) = sessions.get_mut(&id) {
            s.status = status;
            s.context_pressure_pct = pressure;
            s.last_activity_at = Utc::now();
            s.updated_at = Utc::now();
            let cloned = s.clone();
            drop(sessions);
            on_update(cloned);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn oversized_log_line_is_drained_and_following_lines_are_kept() {
        let mut input = vec![b'x'; 1024 * 1024];
        input.extend_from_slice(b"\nnext\n");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let lines = captured.clone();
        let count = drain_log(
            &input[..],
            Arc::new(AtomicU64::new(0)),
            Arc::new(move |_, _, text| lines.lock().push(text)),
            Uuid::nil(),
            "info",
        )
        .await;
        assert_eq!(count, 2);
        assert_eq!(*captured.lock(), ["x".repeat(600), "next".to_owned()]);
    }

    #[tokio::test]
    async fn active_watchdog_terminates_hung_agent() {
        let mgr = Arc::new(AgentManager::new(
            vec![],
            Permissions::new(tokio::sync::broadcast::channel(8).0),
        ));
        let alerted = Arc::new(AtomicBool::new(false));
        let alerted_cb = Arc::clone(&alerted);

        let on_log: LogCallback = Arc::new(|_, _, _| {});
        let on_upd: UpdateCallback = Arc::new(|_| {});
        let on_watch: WatchdogCallback = Arc::new(move |_, _, _| {
            alerted_cb.store(true, Ordering::SeqCst);
        });

        let sess = mgr.spawn(
            SpawnAgentRequest {
                name: Some("hung-test".into()),
                provider: AgentProviderKind::Shell,
                mode: None,
                workspace_path: "/tmp".into(),
                prompt: "sleep 30".into(),
                isolate_worktree: false,
                stall_timeout_secs: 1,
                auto_recover: true,
            },
            None,
            on_log,
            on_upd,
            on_watch,
        );

        // Watchdog should kill `sleep 30` in ~1–1.5s, never waiting 30s
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert!(
            alerted.load(Ordering::SeqCst),
            "watchdog should have alerted"
        );
        let current = mgr.list().into_iter().find(|s| s.id == sess.id).unwrap();
        assert_eq!(current.status, AgentStatus::Stalled);
    }
}
