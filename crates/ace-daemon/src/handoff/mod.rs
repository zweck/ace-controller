//! Cross-platform built-in HITL handoff broker and backend trait.
//!
//! Phase 1 implements Native Screen Handoff across Linux (wlroots Wayland + X11)
//! and macOS (ScreenCaptureKit + CGEvent) behind a shared `HandoffBackend` trait
//! so Managed Browser (CDP) Handoff can plug into the exact same broker, CLI,
//! transport routes, and viewer next.

pub(crate) mod jpeg;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod synthetic;

use crate::{
    chats::{
        App, Error, RunId, announce_chat, bad, err, find_chat, internal, send_desktop_notification,
    },
    pairing::Access,
    state::AppState,
};
use ace_core::auth::generate_token;
use ace_protocol::{HandoffKind, ServerEvent, TaskAction, TaskActivity};
use anyhow::Result;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

const DEFAULT_TIMEOUT_SECS: u64 = 600;
const MAX_TIMEOUT_SECS: u64 = 900;
const MIN_TIMEOUT_SECS: u64 = 15;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 45;
const MAX_INPUT_BATCH: usize = 16;
const MAX_INPUT_EVENTS_PER_SEC: usize = 120;
const MAX_TEXT_BYTES: usize = 256;
const MAX_RESOLVED_RECORDS: usize = 32;
const RESOLVED_TTL_SECS: i64 = 300;
const NORMAL_FRAME_INTERVAL_MS: u64 = 120;
const LOW_DATA_FRAME_INTERVAL_MS: u64 = 450;

/// Describes one captureable display exposed by a host screen backend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Host preflight report shown in Host Settings and `$ACE_CLI handoff status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub platform: String,
    pub backend: String,
    pub available: bool,
    pub permissions_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_recording: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accessibility: Option<bool>,
    pub displays: Vec<DisplayInfo>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guidance: Vec<String>,
}

/// Pull request parameters passed to a `HandoffBackend`.
#[derive(Debug, Clone)]
pub struct FrameRequest {
    pub display_id: Option<String>,
    pub low_data: bool,
    #[allow(dead_code)]
    pub refresh: bool,
}

/// Encoded frame returned by a `HandoffBackend`.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub display_id: String,
    pub displays: Vec<DisplayInfo>,
    pub hash: u64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// Normalized interactive input events delivered from the authenticated viewer.
/// Pointer coordinates are normalized to `0.0..=1.0` across the active display
/// so Retina/HiDPI scaling and Low Data downscaling stay exact.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputEvent {
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerDown {
        x: f32,
        y: f32,
        #[serde(default)]
        button: MouseButton,
    },
    PointerUp {
        x: f32,
        y: f32,
        #[serde(default)]
        button: MouseButton,
    },
    Click {
        x: f32,
        y: f32,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        double: bool,
    },
    Scroll {
        x: f32,
        y: f32,
        dx: i32,
        dy: i32,
    },
    Text {
        text: String,
    },
    Key {
        key: String,
        #[serde(default)]
        ctrl: bool,
        #[serde(default)]
        alt: bool,
        #[serde(default)]
        meta: bool,
        #[serde(default)]
        shift: bool,
    },
}

/// Shared backend abstraction implemented by Native Screen backends (Linux
/// wlroots/X11, macOS ScreenCaptureKit/CGEvent) and future Managed Browser CDP.
pub trait HandoffBackend: Send + Sync {
    fn displays(&self) -> Vec<DisplayInfo>;
    fn capture(&self, req: &FrameRequest) -> Result<CapturedFrame>;
    fn send_input(&self, event: InputEvent) -> Result<()>;
    fn shutdown(&self) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffOutcome {
    Returned,
    Cancelled,
    Expired,
    Revoked,
    Disconnected,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveHandoffSummary {
    pub id: Uuid,
    pub chat_id: Uuid,
    pub task_id: Uuid,
    pub kind: HandoffKind,
    pub claimed: bool,
    pub claimed_by: Option<String>,
    pub reason: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct PersistedConfig {
    #[serde(default)]
    screen_enabled: bool,
}

struct ClaimedState {
    owner_key: Option<String>,
    owner_label: String,
    session_token: String,
    last_active: Instant,
    next_frame_at: Instant,
    last_hash: Option<u64>,
    last_display: Option<String>,
    frame_seq: u64,
    rate_window_start: Instant,
    rate_events: usize,
    backend: Arc<dyn HandoffBackend>,
}

enum SessionPhase {
    Pending,
    Claiming { owner_label: String },
    Claimed(Box<ClaimedState>),
}

struct ActiveSession {
    id: Uuid,
    chat_id: Uuid,
    task_id: Uuid,
    message_id: i64,
    run_key: RunId,
    kind: HandoffKind,
    reason: String,
    preferred_display: Option<String>,
    expires_at: DateTime<Utc>,
    phase: SessionPhase,
    outcome_tx: watch::Sender<Option<(HandoffOutcome, Option<String>)>>,
}

struct ResolvedRecord {
    id: Uuid,
    chat_id: Uuid,
    task_id: Uuid,
    outcome: HandoffOutcome,
    reason: Option<String>,
    resolved_at: DateTime<Utc>,
}

pub struct HandoffBroker {
    config_path: PathBuf,
    config: Mutex<PersistedConfig>,
    active: Mutex<Option<ActiveSession>>,
    resolved: Mutex<VecDeque<ResolvedRecord>>,
}

impl HandoffBroker {
    pub fn new(config_path: PathBuf) -> Self {
        let persisted = std::fs::read_to_string(&config_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedConfig>(&raw).ok())
            .unwrap_or_default();
        Self {
            config_path,
            config: Mutex::new(persisted),
            active: Mutex::new(None),
            resolved: Mutex::new(VecDeque::new()),
        }
    }

    fn env_override() -> Option<bool> {
        match std::env::var("ACE_SCREEN_HANDOFF").ok().as_deref() {
            Some("1") | Some("true") | Some("TRUE") => Some(true),
            Some("0") | Some("false") | Some("FALSE") => Some(false),
            _ => None,
        }
    }

    pub fn is_screen_enabled(&self) -> (bool, bool) {
        if let Some(env_val) = Self::env_override() {
            return (env_val, true);
        }
        (self.config.lock().screen_enabled, false)
    }

    fn set_screen_enabled(&self, enabled: bool) -> Result<()> {
        anyhow::ensure!(
            Self::env_override().is_none(),
            "Screen handoff is managed by the ACE_SCREEN_HANDOFF launch setting."
        );
        let cfg = PersistedConfig {
            screen_enabled: enabled,
        };
        save_config(&self.config_path, &cfg)?;
        *self.config.lock() = cfg;
        Ok(())
    }

    pub fn active_summary(&self) -> Option<ActiveHandoffSummary> {
        let guard = self.active.lock();
        guard.as_ref().map(|s| {
            let (claimed, claimed_by) = match &s.phase {
                SessionPhase::Pending => (false, None),
                SessionPhase::Claiming { owner_label, .. } => (true, Some(owner_label.clone())),
                SessionPhase::Claimed(st) => (true, Some(st.owner_label.clone())),
            };
            ActiveHandoffSummary {
                id: s.id,
                chat_id: s.chat_id,
                task_id: s.task_id,
                kind: s.kind,
                claimed,
                claimed_by,
                reason: s.reason.clone(),
                expires_at: s.expires_at,
            }
        })
    }

    fn finish_session(
        &self,
        state: &AppState,
        target_id: Option<Uuid>,
        outcome: HandoffOutcome,
        reason: Option<String>,
    ) -> Option<(Uuid, Uuid, Uuid, i64, RunId, HandoffKind)> {
        let removed = {
            let mut active = self.active.lock();
            match active.as_ref() {
                Some(s) if target_id.is_none_or(|id| s.id == id) => active.take(),
                _ => None,
            }
        }?;
        if let SessionPhase::Claimed(claimed) = &removed.phase {
            claimed.backend.shutdown();
        }
        let _ = removed.outcome_tx.send(Some((outcome, reason.clone())));
        {
            let now = Utc::now();
            let mut resolved = self.resolved.lock();
            resolved.push_back(ResolvedRecord {
                id: removed.id,
                chat_id: removed.chat_id,
                task_id: removed.task_id,
                outcome,
                reason: reason.clone(),
                resolved_at: now,
            });
            let cutoff = now - ChronoDuration::seconds(RESOLVED_TTL_SECS);
            resolved.retain(|r| r.resolved_at > cutoff);
            while resolved.len() > MAX_RESOLVED_RECORDS {
                resolved.pop_front();
            }
        }

        // Resolve the corresponding SubagentApproval and resume the paused run.
        let mut runs = state.chat_runs.lock();
        match outcome {
            HandoffOutcome::Returned => {
                let _ = state
                    .subagent_approvals
                    .return_handoff(removed.chat_id, removed.id);
            }
            HandoffOutcome::Expired => {
                let _ = state.subagent_approvals.expire_due();
                let _ = state.subagent_approvals.cancel_by_id(
                    removed.chat_id,
                    removed.id,
                    reason.as_deref().unwrap_or("Screen handoff expired."),
                );
            }
            _ => {
                let msg = reason.as_deref().unwrap_or(match outcome {
                    HandoffOutcome::Revoked => "Viewer pairing was revoked.",
                    HandoffOutcome::Disconnected => "Viewer disconnected before returning control.",
                    HandoffOutcome::Failed => "Screen handoff backend failed.",
                    _ => "Screen handoff cancelled.",
                });
                let _ = state
                    .subagent_approvals
                    .cancel_by_id(removed.chat_id, removed.id, msg);
            }
        }
        if let Some(run) = runs.get_mut(&(removed.chat_id, removed.run_key))
            && run.waiting_approval == Some(removed.id)
        {
            run.waiting_approval = None;
            let _ = run.idle_paused.send(false);
            let activity = TaskActivity {
                action: TaskAction::WaitApproval,
                at: Utc::now(),
                finished: true,
            };
            run.activity = Some(activity);
            let _ = state.events.send(ServerEvent::ChatActivity {
                chat_id: removed.chat_id,
                message_id: removed.message_id,
                activity,
                progress: None,
            });
        }
        drop(runs);

        if let Ok(updated) = find_chat(state, removed.chat_id) {
            announce_chat(state, &updated);
        }
        let _ = state.events.send(ServerEvent::HandoffStateChanged {
            active: false,
            id: Some(removed.id),
            chat_id: Some(removed.chat_id),
            kind: Some(removed.kind),
            claimed_by: None,
        });
        Some((
            removed.id,
            removed.chat_id,
            removed.task_id,
            removed.message_id,
            removed.run_key,
            removed.kind,
        ))
    }

    pub fn cancel_by_id(
        &self,
        state: &AppState,
        id: Uuid,
        outcome: HandoffOutcome,
        reason: &str,
    ) -> bool {
        self.finish_session(state, Some(id), outcome, Some(reason.to_string()))
            .is_some()
    }

    pub fn cancel_for_run(&self, state: &AppState, chat_id: Uuid, run_key: RunId, reason: &str) {
        let matching = {
            let active = self.active.lock();
            active
                .as_ref()
                .filter(|s| s.chat_id == chat_id && s.run_key == run_key)
                .map(|s| s.id)
        };
        if let Some(id) = matching {
            self.finish_session(
                state,
                Some(id),
                HandoffOutcome::Cancelled,
                Some(reason.to_string()),
            );
        }
    }

    pub fn expire_due(&self, state: &AppState) {
        let now = Utc::now();
        let idle_limit = idle_timeout();
        let action = {
            let active = self.active.lock();
            active.as_ref().and_then(|s| {
                if s.expires_at <= now {
                    return Some((
                        s.id,
                        HandoffOutcome::Expired,
                        "Screen handoff expired before control was returned.",
                    ));
                }
                if let SessionPhase::Claimed(claimed) = &s.phase {
                    if let Some(hash) = claimed.owner_key.as_deref()
                        && !state.store.device_valid(hash)
                    {
                        return Some((
                            s.id,
                            HandoffOutcome::Revoked,
                            "Viewer pairing was revoked.",
                        ));
                    }
                    if claimed.last_active.elapsed() >= idle_limit {
                        return Some((
                            s.id,
                            HandoffOutcome::Disconnected,
                            "Viewer connection timed out while idle.",
                        ));
                    }
                }
                None
            })
        };
        if let Some((id, outcome, reason)) = action {
            self.finish_session(state, Some(id), outcome, Some(reason.to_string()));
        }
    }

    pub fn shutdown(&self, state: &AppState) {
        let _ = self.finish_session(
            state,
            None,
            HandoffOutcome::Cancelled,
            Some("Host shutting down.".to_string()),
        );
    }
}

fn idle_timeout() -> Duration {
    let secs = std::env::var("ACE_HANDOFF_IDLE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|v| v.clamp(2, 300))
        .unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

fn save_config(path: &FsPath, cfg: &PersistedConfig) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    use std::io::Write;
    file.write_all(&serde_json::to_vec_pretty(cfg)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn use_synthetic_backend() -> bool {
    std::env::var("ACE_HANDOFF_TEST_BACKEND")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("synthetic"))
}

pub fn preflight_screen() -> PreflightReport {
    if use_synthetic_backend() {
        return synthetic::SyntheticBackend::preflight();
    }
    #[cfg(target_os = "linux")]
    {
        linux::preflight()
    }
    #[cfg(target_os = "macos")]
    {
        macos::preflight()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        PreflightReport {
            platform: std::env::consts::OS.to_string(),
            backend: "unsupported".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: None,
            accessibility: None,
            displays: Vec::new(),
            message: "Native Screen Handoff is supported on Linux and macOS hosts.".to_string(),
            guidance: Vec::new(),
        }
    }
}

fn open_screen_backend(preferred_display: Option<&str>) -> Result<Arc<dyn HandoffBackend>> {
    if use_synthetic_backend() {
        return Ok(Arc::new(synthetic::SyntheticBackend::open(
            preferred_display,
        )));
    }
    #[cfg(target_os = "linux")]
    {
        linux::open(preferred_display)
    }
    #[cfg(target_os = "macos")]
    {
        macos::open(preferred_display)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = preferred_display;
        anyhow::bail!("Native Screen Handoff is only supported on Linux and macOS hosts.")
    }
}

/// Routes mounted ONLY on the localhost HTTP router (blocked for remote devices
/// in `pairing::authorize` and never exposed on WebRTC or Direct TLS).
pub fn admin_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/handoff/config", get(get_config).put(update_config))
        .route("/api/handoff/cancel", post(cancel_active_local))
}

/// Routes mounted inside `chats::routes()` so they are available over EVERY
/// authenticated ACE transport: Android Direct TLS, WebRTC P2P, iPhone PWA
/// HTTPS, and localhost HTTP.
pub fn chat_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/handoff/status", get(get_status))
        .route("/api/chats/{chat}/handoff/request", post(request_handoff))
        .route("/api/chats/{chat}/handoff/{id}/wait", get(wait_handoff))
        .route("/api/chats/{chat}/handoff/{id}/claim", post(claim_handoff))
        .route("/api/chats/{chat}/handoff/{id}/frame", post(pull_frame))
        .route("/api/chats/{chat}/handoff/{id}/input", post(send_input))
        .route(
            "/api/chats/{chat}/handoff/{id}/return",
            post(return_handoff),
        )
        .route(
            "/api/chats/{chat}/handoff/{id}/cancel",
            post(cancel_handoff),
        )
}

#[derive(Serialize)]
struct ConfigResponse {
    enabled: bool,
    managed: bool,
    preflight: PreflightReport,
    active: Option<ActiveHandoffSummary>,
}

async fn get_config(State(s): App) -> Json<ConfigResponse> {
    s.handoff.expire_due(&s);
    let (enabled, managed) = s.handoff.is_screen_enabled();
    let preflight = tokio::task::spawn_blocking(preflight_screen)
        .await
        .unwrap_or_else(|_| PreflightReport {
            platform: std::env::consts::OS.to_string(),
            backend: "error".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: None,
            accessibility: None,
            displays: Vec::new(),
            message: "Could not inspect host display capabilities.".to_string(),
            guidance: Vec::new(),
        });
    Json(ConfigResponse {
        enabled,
        managed,
        preflight,
        active: s.handoff.active_summary(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateConfigRequest {
    enabled: bool,
}

async fn update_config(
    State(s): App,
    Json(req): Json<UpdateConfigRequest>,
) -> Result<Json<ConfigResponse>, Error> {
    s.handoff.set_screen_enabled(req.enabled).map_err(bad)?;
    if !req.enabled {
        let _ = s.handoff.finish_session(
            &s,
            None,
            HandoffOutcome::Cancelled,
            Some("Screen handoff was disabled on the host.".to_string()),
        );
    }
    s.push_log(
        "handoff",
        "info",
        format!(
            "Native Screen Handoff {} on host",
            if req.enabled { "enabled" } else { "disabled" }
        ),
    );
    Ok(get_config(State(s)).await)
}

async fn cancel_active_local(State(s): App) -> Json<Value> {
    let cancelled = s
        .handoff
        .finish_session(
            &s,
            None,
            HandoffOutcome::Cancelled,
            Some("Screen handoff cancelled from host.".to_string()),
        )
        .is_some();
    Json(json!({ "cancelled": cancelled }))
}

async fn get_status(State(s): App) -> Json<Value> {
    s.handoff.expire_due(&s);
    let (enabled, managed) = s.handoff.is_screen_enabled();
    Json(json!({
        "enabled": enabled,
        "managed": managed,
        "platform": std::env::consts::OS,
        "active": s.handoff.active_summary(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestHandoffBody {
    #[serde(default = "default_screen_kind")]
    kind: HandoffKind,
    #[serde(default)]
    task_id: Option<Uuid>,
    reason: String,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    display: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

fn default_screen_kind() -> HandoffKind {
    HandoffKind::Screen
}

async fn request_handoff(
    State(s): App,
    Path(chat_id): Path<Uuid>,
    Extension(access): Extension<Access>,
    Json(req): Json<RequestHandoffBody>,
) -> Result<impl IntoResponse, Error> {
    // Only local host agents/processes may initiate a handoff request.
    if access.0.is_some() {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Only a running host agent may request a screen handoff.",
        ));
    }
    if req.kind != HandoffKind::Screen {
        return Err(bad(
            "Only native screen handoff is available in this build.",
        ));
    }
    s.handoff.expire_due(&s);
    let (enabled, _) = s.handoff.is_screen_enabled();
    if !enabled {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Native Screen Handoff is turned off on this host. Enable it in Settings → Host → Screen Handoff (or start ACE with ACE_SCREEN_HANDOFF=1).",
        ));
    }
    let reason = req.reason.trim();
    if reason.is_empty() || reason.len() > 240 || reason.chars().any(char::is_control) {
        return Err(bad(
            "Provide a concise public reason (1–240 bytes, no control characters).",
        ));
    }
    let detail = match req.detail.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(d) if d.len() > 1024 || d.contains('\0') => {
            return Err(bad("Detail must be 1024 bytes or less."));
        }
        Some(d) => Some(d.to_string()),
    };

    // Quick preflight before pausing the agent so missing permissions fail fast
    // with actionable instructions instead of leaving a dead card in chat.
    let preflight = tokio::task::spawn_blocking(preflight_screen)
        .await
        .map_err(internal)?;
    if !preflight.available || !preflight.permissions_ok {
        let mut msg = preflight.message;
        if !preflight.guidance.is_empty() {
            msg.push(' ');
            msg.push_str(&preflight.guidance.join(" "));
        }
        return Err(err(StatusCode::SERVICE_UNAVAILABLE, msg));
    }

    let timeout_secs = req
        .timeout_secs
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    let ttl = ChronoDuration::seconds(timeout_secs as i64);

    // Reserve single active session slot atomically alongside the chat run lock.
    let (approval, chat_title, stop_rx) = {
        let mut active_slot = s.handoff.active.lock();
        if active_slot.is_some() {
            return Err(err(
                StatusCode::CONFLICT,
                "Another screen handoff is already pending or active on this host.",
            ));
        }
        let mut runs = s.chat_runs.lock();
        let chat = find_chat(&s, chat_id)?;
        if chat.archived {
            return Err(bad("Restore this context before requesting a handoff."));
        }
        let (run_key, effective_task_id, run) = if let Some(tid) = req.task_id {
            let Some(run) = runs.get_mut(&(chat_id, RunId::Task(tid))) else {
                return Err(err(
                    StatusCode::CONFLICT,
                    "Subagent task is no longer running.",
                ));
            };
            (RunId::Task(tid), tid, run)
        } else {
            let main_keys: Vec<RunId> = runs
                .keys()
                .filter_map(|(cid, key)| {
                    (*cid == chat_id && matches!(key, RunId::Main(_))).then_some(*key)
                })
                .collect();
            if main_keys.len() != 1 {
                return Err(err(
                    StatusCode::CONFLICT,
                    "Pass --task or run from an active ACE task or main chat turn.",
                ));
            }
            let key = main_keys[0];
            let run = runs.get_mut(&(chat_id, key)).expect("checked key");
            (key, Uuid::nil(), run)
        };
        if run.cancel.is_none()
            || run.waiting_approval.is_some()
            || run.checking
            || run.consulting
            || run.has_pending_adjustment()
        {
            return Err(err(
                StatusCode::CONFLICT,
                "This task cannot request a screen handoff right now.",
            ));
        }

        let approval = s
            .subagent_approvals
            .create_typed_handoff(
                crate::chats::subagent_approvals::CreateApproval {
                    chat_id,
                    task_id: effective_task_id,
                    message_id: run.message,
                    title: "Screen handoff".into(),
                    question: reason.to_string(),
                    detail,
                    orchestrator_note: None,
                },
                HandoffKind::Screen,
                ttl,
            )
            .map_err(|_| {
                err(
                    StatusCode::CONFLICT,
                    "Another approval or handoff is pending.",
                )
            })?;

        run.waiting_approval = Some(approval.id);
        let _ = run.idle_paused.send(true);
        let activity = TaskActivity {
            action: TaskAction::WaitApproval,
            at: Utc::now(),
            finished: false,
        };
        run.activity = Some(activity);
        let _ = s.events.send(ServerEvent::ChatActivity {
            chat_id,
            message_id: run.message,
            activity,
            progress: None,
        });
        let (outcome_tx, _) = watch::channel(None);
        *active_slot = Some(ActiveSession {
            id: approval.id,
            chat_id,
            task_id: effective_task_id,
            message_id: run.message,
            run_key,
            kind: HandoffKind::Screen,
            reason: reason.to_string(),
            preferred_display: req.display,
            expires_at: approval.expires_at,
            phase: SessionPhase::Pending,
            outcome_tx,
        });
        let stop_rx = run.stop_signal.subscribe();
        (approval, chat.title, stop_rx)
    };

    if let Ok(updated) = find_chat(&s, chat_id) {
        announce_chat(&s, &updated);
    }
    let clean_chat_title = (!chat_title.trim().is_empty()).then(|| chat_title.trim().to_string());
    let _ = s.events.send(ServerEvent::ChatSubagentApprovalRequested {
        id: approval.id,
        chat_id,
        task_id: approval.task_id,
        message_id: approval.message_id,
        chat_title: clean_chat_title.clone(),
        title: approval.question.clone(),
        summary: Some("Screen handoff".into()),
    });
    if !cfg!(test) && std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_none() {
        send_desktop_notification(
            approval.id,
            "ACE · Screen handoff requested".into(),
            approval.question.clone(),
            false,
        );
    }

    // Spawn lightweight watcher for task stop / deadline expiry even before claim.
    spawn_session_guardian(Arc::clone(&s), approval.id, approval.expires_at, stop_rx);

    s.push_log(
        "handoff",
        "info",
        format!(
            "Screen handoff {} requested in chat {}",
            &approval.id.to_string()[..6],
            &chat_id.to_string()[..6]
        ),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "handoff_id": approval.id,
            "kind": "screen",
            "status": "pending",
            "expires_at": approval.expires_at,
        })),
    ))
}

fn spawn_session_guardian(
    state: Arc<AppState>,
    id: Uuid,
    expires_at: DateTime<Utc>,
    mut stop_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut device_changes = state.device_changes.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let still_this = {
                let active = state.handoff.active.lock();
                active.as_ref().is_some_and(|s| s.id == id)
            };
            if !still_this {
                return;
            }
            if Utc::now() >= expires_at {
                state.handoff.expire_due(&state);
                return;
            }
            tokio::select! {
                biased;
                res = stop_rx.changed() => {
                    if res.is_err() || *stop_rx.borrow() {
                        state.handoff.cancel_by_id(
                            &state,
                            id,
                            HandoffOutcome::Cancelled,
                            "Task stopped or adjusted before handoff completed.",
                        );
                        return;
                    }
                }
                _ = device_changes.changed() => {
                    state.handoff.expire_due(&state);
                }
                _ = tick.tick() => {
                    state.handoff.expire_due(&state);
                }
            }
        }
    });
}

#[derive(Deserialize, Default)]
struct WaitQuery {
    task_id: Option<Uuid>,
    #[serde(default)]
    wait_ms: u64,
}

async fn wait_handoff(
    State(s): App,
    Path((chat_id, id)): Path<(Uuid, Uuid)>,
    Extension(access): Extension<Access>,
    Query(query): Query<WaitQuery>,
) -> Result<Response, Error> {
    if access.0.is_some() {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Only the host agent may wait on a handoff.",
        ));
    }
    s.handoff.expire_due(&s);
    // Check already-resolved records first.
    if let Some(body) = find_resolved(&s.handoff, chat_id, id, query.task_id) {
        return Ok(Json(body).into_response());
    }
    let mut rx = {
        let active = s.handoff.active.lock();
        let Some(session) = active.as_ref().filter(|sess| {
            sess.id == id
                && sess.chat_id == chat_id
                && query.task_id.is_none_or(|t| sess.task_id == t)
        }) else {
            return Err(err(StatusCode::NOT_FOUND, "Handoff session not found."));
        };
        session.outcome_tx.subscribe()
    };
    if let Some((outcome, reason)) = rx.borrow().clone() {
        return Ok(Json(outcome_json(id, outcome, reason)).into_response());
    }
    if query.wait_ms > 0 {
        let limit = Duration::from_millis(query.wait_ms.min(20_000));
        let _ = tokio::time::timeout(limit, rx.wait_for(|v| v.is_some())).await;
    }
    s.handoff.expire_due(&s);
    if let Some((outcome, reason)) = rx.borrow().clone() {
        return Ok(Json(outcome_json(id, outcome, reason)).into_response());
    }
    if let Some(body) = find_resolved(&s.handoff, chat_id, id, query.task_id) {
        return Ok(Json(body).into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn find_resolved(
    broker: &HandoffBroker,
    chat_id: Uuid,
    id: Uuid,
    task_id: Option<Uuid>,
) -> Option<Value> {
    let resolved = broker.resolved.lock();
    resolved
        .iter()
        .find(|r| r.id == id && r.chat_id == chat_id && task_id.is_none_or(|t| r.task_id == t))
        .map(|r| outcome_json(r.id, r.outcome, r.reason.clone()))
}

fn outcome_json(id: Uuid, outcome: HandoffOutcome, reason: Option<String>) -> Value {
    // Never include screenshots, keystrokes, session tokens, or viewer hashes.
    let mut obj = json!({
        "action": outcome,
        "handoff_id": id,
    });
    if let Some(r) = reason
        && !r.is_empty()
    {
        obj["reason"] = json!(r);
    }
    obj
}

fn device_label_for_access(s: &AppState, access: &Access) -> Result<String, Error> {
    let Some(hash) = access.0.as_deref() else {
        return Ok("Local host".to_string());
    };
    if !s.store.device_valid(hash) {
        return Err(err(
            StatusCode::UNAUTHORIZED,
            "This device pairing is no longer valid.",
        ));
    }
    let label = s
        .store
        .device_label_by_hash(hash)
        .ok()
        .flatten()
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| "Paired device".to_string());
    Ok(label)
}

async fn claim_handoff(
    State(s): App,
    Path((chat_id, id)): Path<(Uuid, Uuid)>,
    Extension(access): Extension<Access>,
) -> Result<Json<Value>, Error> {
    s.handoff.expire_due(&s);
    let (enabled, _) = s.handoff.is_screen_enabled();
    if !enabled {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Native Screen Handoff is turned off on this host.",
        ));
    }
    let owner_label = device_label_for_access(&s, &access)?;
    let owner_key = access.0.clone();

    // Step 1: Atomically claim `Pending -> Claiming` so racing devices get 409.
    let (preferred_display, expires_at) = {
        let mut active = s.handoff.active.lock();
        let Some(session) = active
            .as_mut()
            .filter(|sess| sess.id == id && sess.chat_id == chat_id)
        else {
            return Err(err(
                StatusCode::GONE,
                "This handoff is unavailable or expired.",
            ));
        };
        if !matches!(session.phase, SessionPhase::Pending) {
            return Err(err(
                StatusCode::CONFLICT,
                "Another device or tab already claimed this handoff.",
            ));
        }
        session.phase = SessionPhase::Claiming {
            owner_label: owner_label.clone(),
        };
        (session.preferred_display.clone(), session.expires_at)
    };

    // Step 2: Open OS capture + input backend outside the mutex.
    let opened =
        tokio::task::spawn_blocking(move || open_screen_backend(preferred_display.as_deref()))
            .await
            .map_err(|e| {
                err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Backend task failed: {e}"),
                )
            })?;

    let backend = match opened {
        Ok(b) => b,
        Err(e) => {
            // Revert to Pending if still claiming so user can fix permissions or cancel.
            let mut active = s.handoff.active.lock();
            if let Some(session) = active.as_mut().filter(|sess| sess.id == id)
                && matches!(session.phase, SessionPhase::Claiming { .. })
            {
                session.phase = SessionPhase::Pending;
            }
            return Err(err(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Could not start host screen capture: {e}"),
            ));
        }
    };

    let displays = backend.displays();
    let active_display = displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first())
        .map(|d| d.id.clone())
        .unwrap_or_default();
    let session_token = format!("{}{}", generate_token(), generate_token());

    // Step 3: Commit `Claiming -> Claimed`.
    let committed = {
        let mut active = s.handoff.active.lock();
        if let Some(session) = active
            .as_mut()
            .filter(|sess| sess.id == id && matches!(sess.phase, SessionPhase::Claiming { .. }))
        {
            if owner_key
                .as_deref()
                .is_some_and(|h| !s.store.device_valid(h))
            {
                false
            } else {
                let now = Instant::now();
                session.phase = SessionPhase::Claimed(Box::new(ClaimedState {
                    owner_key: owner_key.clone(),
                    owner_label: owner_label.clone(),
                    session_token: session_token.clone(),
                    last_active: now,
                    next_frame_at: now,
                    last_hash: None,
                    last_display: Some(active_display.clone()),
                    frame_seq: 0,
                    rate_window_start: now,
                    rate_events: 0,
                    backend: Arc::clone(&backend),
                }));
                true
            }
        } else {
            false
        }
    };
    if !committed {
        backend.shutdown();
        return Err(err(
            StatusCode::GONE,
            "Handoff ended before control could be established.",
        ));
    }

    let _ = s.events.send(ServerEvent::HandoffStateChanged {
        active: true,
        id: Some(id),
        chat_id: Some(chat_id),
        kind: Some(HandoffKind::Screen),
        claimed_by: Some(owner_label.clone()),
    });
    if !cfg!(test) && std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_none() {
        send_desktop_notification(
            id,
            "ACE · Screen handoff active".into(),
            format!(
                "{owner_label} took control of this screen. Cancel in ACE on this computer or run `ace handoff cancel`."
            ),
            true,
        );
    }
    s.push_log(
        "handoff",
        "info",
        format!(
            "Screen handoff {} claimed by {owner_label}",
            &id.to_string()[..6]
        ),
    );
    Ok(Json(json!({
        "session_token": session_token,
        "kind": "screen",
        "displays": displays,
        "active_display": active_display,
        "expires_at": expires_at,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PullFrameBody {
    session_token: String,
    #[serde(default)]
    low_data: bool,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    display: Option<String>,
}

async fn pull_frame(
    State(s): App,
    Path((chat_id, id)): Path<(Uuid, Uuid)>,
    Extension(access): Extension<Access>,
    Json(req): Json<PullFrameBody>,
) -> Result<Json<Value>, Error> {
    s.handoff.expire_due(&s);
    if access
        .0
        .as_deref()
        .is_some_and(|h| !s.store.device_valid(h))
    {
        s.handoff.cancel_by_id(
            &s,
            id,
            HandoffOutcome::Revoked,
            "Viewer pairing was revoked.",
        );
        return Err(err(StatusCode::UNAUTHORIZED, "Device pairing revoked."));
    }

    let (backend, wait_until) = {
        let mut active = s.handoff.active.lock();
        let Some(session) = active
            .as_mut()
            .filter(|sess| sess.id == id && sess.chat_id == chat_id)
        else {
            return Err(err(StatusCode::GONE, "Handoff session ended."));
        };
        let SessionPhase::Claimed(claimed) = &mut session.phase else {
            return Err(err(StatusCode::CONFLICT, "Handoff is not claimed."));
        };
        if claimed.owner_key != access.0
            || !constant_time_eq(
                claimed.session_token.as_bytes(),
                req.session_token.as_bytes(),
            )
        {
            return Err(err(StatusCode::FORBIDDEN, "Invalid handoff session."));
        }
        claimed.last_active = Instant::now();
        let wait_until = claimed.next_frame_at;
        let interval = Duration::from_millis(if req.low_data {
            LOW_DATA_FRAME_INTERVAL_MS
        } else {
            NORMAL_FRAME_INTERVAL_MS
        });
        claimed.next_frame_at = wait_until.max(Instant::now()) + interval;
        (Arc::clone(&claimed.backend), wait_until)
    };

    let now = Instant::now();
    if wait_until > now {
        let delay = (wait_until - now).min(Duration::from_millis(600));
        tokio::time::sleep(delay).await;
    }

    let frame_req = FrameRequest {
        display_id: req.display.clone(),
        low_data: req.low_data,
        refresh: req.refresh,
    };
    let captured = tokio::task::spawn_blocking(move || backend.capture(&frame_req))
        .await
        .map_err(|e| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Capture join error: {e}"),
            )
        })?
        .map_err(|e| {
            err(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("Screen capture error: {e}"),
            )
        })?;

    let mut active = s.handoff.active.lock();
    let Some(session) = active
        .as_mut()
        .filter(|sess| sess.id == id && sess.chat_id == chat_id)
    else {
        return Err(err(StatusCode::GONE, "Handoff session ended."));
    };
    let SessionPhase::Claimed(claimed) = &mut session.phase else {
        return Err(err(StatusCode::GONE, "Handoff session ended."));
    };
    if claimed.owner_key != access.0
        || !constant_time_eq(
            claimed.session_token.as_bytes(),
            req.session_token.as_bytes(),
        )
    {
        return Err(err(StatusCode::FORBIDDEN, "Invalid handoff session."));
    }
    claimed.last_active = Instant::now();
    claimed.frame_seq = claimed.frame_seq.wrapping_add(1);
    let seq = claimed.frame_seq;
    let same_display = claimed.last_display.as_deref() == Some(captured.display_id.as_str());
    let unchanged = !req.refresh && same_display && claimed.last_hash == Some(captured.hash);
    claimed.last_hash = Some(captured.hash);
    claimed.last_display = Some(captured.display_id.clone());

    if unchanged {
        return Ok(Json(json!({
            "unchanged": true,
            "seq": seq,
            "display": captured.display_id,
            "displays": captured.displays,
            "source_width": captured.source_width,
            "source_height": captured.source_height,
        })));
    }
    Ok(Json(json!({
        "unchanged": false,
        "seq": seq,
        "mime": "image/jpeg",
        "data": encode_base64(&captured.jpeg),
        "width": captured.width,
        "height": captured.height,
        "source_width": captured.source_width,
        "source_height": captured.source_height,
        "display": captured.display_id,
        "displays": captured.displays,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendInputBody {
    session_token: String,
    events: Vec<InputEvent>,
}

fn validate_input_event(ev: &InputEvent) -> Result<(), Error> {
    match ev {
        InputEvent::PointerMove { x, y }
        | InputEvent::PointerDown { x, y, .. }
        | InputEvent::PointerUp { x, y, .. }
        | InputEvent::Click { x, y, .. }
        | InputEvent::Scroll { x, y, .. } => {
            if !x.is_finite() || !y.is_finite() {
                return Err(bad("Pointer coordinates must be finite."));
            }
            if let InputEvent::Scroll { dx, dy, .. } = ev
                && (dx.abs() > 2400 || dy.abs() > 2400)
            {
                return Err(bad("Scroll delta out of range."));
            }
        }
        InputEvent::Text { text } => {
            if text.is_empty() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
                return Err(bad("Text input must be 1–256 non-NUL bytes."));
            }
        }
        InputEvent::Key { key, .. } => {
            if !is_allowed_key(key) {
                return Err(bad("Unsupported key name."));
            }
        }
    }
    Ok(())
}

pub(crate) fn is_allowed_key(key: &str) -> bool {
    if matches!(
        key,
        "Enter"
            | "Tab"
            | "Backspace"
            | "Delete"
            | "Escape"
            | "Space"
            | "ArrowUp"
            | "ArrowDown"
            | "ArrowLeft"
            | "ArrowRight"
            | "Home"
            | "End"
            | "PageUp"
            | "PageDown"
            | "F1"
            | "F2"
            | "F3"
            | "F4"
            | "F5"
            | "F6"
            | "F7"
            | "F8"
            | "F9"
            | "F10"
            | "F11"
            | "F12"
    ) {
        return true;
    }
    let mut chars = key.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some(ch), None) if ch.is_ascii() && !ch.is_ascii_control()
    )
}

async fn send_input(
    State(s): App,
    Path((chat_id, id)): Path<(Uuid, Uuid)>,
    Extension(access): Extension<Access>,
    Json(req): Json<SendInputBody>,
) -> Result<Json<Value>, Error> {
    s.handoff.expire_due(&s);
    if access
        .0
        .as_deref()
        .is_some_and(|h| !s.store.device_valid(h))
    {
        s.handoff.cancel_by_id(
            &s,
            id,
            HandoffOutcome::Revoked,
            "Viewer pairing was revoked.",
        );
        return Err(err(StatusCode::UNAUTHORIZED, "Device pairing revoked."));
    }
    if req.events.is_empty() || req.events.len() > MAX_INPUT_BATCH {
        return Err(bad("Provide between 1 and 16 input events."));
    }
    for ev in &req.events {
        validate_input_event(ev)?;
    }

    let backend = {
        let mut active = s.handoff.active.lock();
        let Some(session) = active
            .as_mut()
            .filter(|sess| sess.id == id && sess.chat_id == chat_id)
        else {
            return Err(err(StatusCode::GONE, "Handoff session ended."));
        };
        let SessionPhase::Claimed(claimed) = &mut session.phase else {
            return Err(err(StatusCode::CONFLICT, "Handoff is not claimed."));
        };
        if claimed.owner_key != access.0
            || !constant_time_eq(
                claimed.session_token.as_bytes(),
                req.session_token.as_bytes(),
            )
        {
            return Err(err(StatusCode::FORBIDDEN, "Invalid handoff session."));
        }
        let now = Instant::now();
        claimed.last_active = now;
        if claimed.rate_window_start.elapsed() >= Duration::from_secs(1) {
            claimed.rate_window_start = now;
            claimed.rate_events = 0;
        }
        if claimed.rate_events + req.events.len() > MAX_INPUT_EVENTS_PER_SEC {
            return Err(err(
                StatusCode::TOO_MANY_REQUESTS,
                "Input rate limit exceeded.",
            ));
        }
        claimed.rate_events += req.events.len();
        Arc::clone(&claimed.backend)
    };

    let events = req.events;
    tokio::task::spawn_blocking(move || -> Result<()> {
        for ev in events {
            backend.send_input(ev)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Input join error: {e}"),
        )
    })?
    .map_err(|e| {
        err(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Input injection failed: {e}"),
        )
    })?;

    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReturnHandoffBody {
    session_token: String,
}

async fn return_handoff(
    State(s): App,
    Path((chat_id, id)): Path<(Uuid, Uuid)>,
    Extension(access): Extension<Access>,
    Json(req): Json<ReturnHandoffBody>,
) -> Result<Json<Value>, Error> {
    s.handoff.expire_due(&s);
    if access
        .0
        .as_deref()
        .is_some_and(|h| !s.store.device_valid(h))
    {
        s.handoff.cancel_by_id(
            &s,
            id,
            HandoffOutcome::Revoked,
            "Viewer pairing was revoked.",
        );
        return Err(err(StatusCode::UNAUTHORIZED, "Device pairing revoked."));
    }
    {
        let active = s.handoff.active.lock();
        let Some(session) = active
            .as_ref()
            .filter(|sess| sess.id == id && sess.chat_id == chat_id)
        else {
            return Err(err(StatusCode::GONE, "Handoff session ended."));
        };
        let SessionPhase::Claimed(claimed) = &session.phase else {
            return Err(err(
                StatusCode::CONFLICT,
                "Take control before returning the handoff.",
            ));
        };
        if claimed.owner_key != access.0
            || !constant_time_eq(
                claimed.session_token.as_bytes(),
                req.session_token.as_bytes(),
            )
        {
            return Err(err(StatusCode::FORBIDDEN, "Invalid handoff session."));
        }
    }
    s.handoff
        .finish_session(&s, Some(id), HandoffOutcome::Returned, None)
        .ok_or_else(|| err(StatusCode::GONE, "Handoff session ended."))?;
    s.push_log(
        "handoff",
        "info",
        format!("Screen handoff {} returned to agent", &id.to_string()[..6]),
    );
    Ok(Json(json!({ "action": "returned", "handoff_id": id })))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CancelHandoffBody {
    #[serde(default)]
    session_token: Option<String>,
}

async fn cancel_handoff(
    State(s): App,
    Path((chat_id, id)): Path<(Uuid, Uuid)>,
    Extension(access): Extension<Access>,
    body: Option<Json<CancelHandoffBody>>,
) -> Result<Json<Value>, Error> {
    let token = body.and_then(|b| b.0.session_token);
    {
        let active = s.handoff.active.lock();
        let Some(session) = active
            .as_ref()
            .filter(|sess| sess.id == id && sess.chat_id == chat_id)
        else {
            return Ok(Json(json!({ "action": "cancelled", "handoff_id": id })));
        };
        // Local host can always cancel immediately; remote device may cancel
        // its own claimed session (with token) or any unclaimed pending handoff.
        if access.0.is_some()
            && let SessionPhase::Claimed(claimed) = &session.phase
        {
            let owner_ok = claimed.owner_key == access.0;
            let token_ok = token
                .as_deref()
                .is_some_and(|t| constant_time_eq(claimed.session_token.as_bytes(), t.as_bytes()));
            if !(owner_ok && token_ok) {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    "Only the active viewer or local host may cancel a claimed handoff.",
                ));
            }
        }
    }
    let _ = s.handoff.finish_session(
        &s,
        Some(id),
        HandoffOutcome::Cancelled,
        Some("Screen handoff cancelled by user.".to_string()),
    );
    Ok(Json(json!({ "action": "cancelled", "handoff_id": id })))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_allowlist_permits_navigation_and_ascii_and_rejects_injection() {
        for ok in [
            "Enter",
            "Tab",
            "Backspace",
            "Escape",
            "ArrowUp",
            "F12",
            "a",
            "c",
            "/",
        ] {
            assert!(is_allowed_key(ok), "expected {ok} to be allowed");
        }
        for bad in ["", "\n", "\0", "Ctrl+Alt+Del", "Return; rm -rf /", "é"] {
            assert!(!is_allowed_key(bad), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn input_validation_rejects_non_finite_and_oversized_text() {
        assert!(
            validate_input_event(&InputEvent::PointerMove {
                x: f32::NAN,
                y: 0.5
            })
            .is_err()
        );
        assert!(
            validate_input_event(&InputEvent::Scroll {
                x: 0.5,
                y: 0.5,
                dx: 0,
                dy: 5000
            })
            .is_err()
        );
        assert!(
            validate_input_event(&InputEvent::Text {
                text: "a".repeat(257)
            })
            .is_err()
        );
        assert!(
            validate_input_event(&InputEvent::Text {
                text: "ab\0cd".into()
            })
            .is_err()
        );
        assert!(
            validate_input_event(&InputEvent::Click {
                x: 0.25,
                y: 0.75,
                button: MouseButton::Left,
                double: false
            })
            .is_ok()
        );
    }

    #[test]
    fn synthetic_backend_captures_jpeg_and_changes_hash_on_input() {
        let backend = synthetic::SyntheticBackend::open(None);
        let req = FrameRequest {
            display_id: None,
            low_data: false,
            refresh: true,
        };
        let f1 = backend.capture(&req).unwrap();
        assert_eq!(&f1.jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(&f1.jpeg[f1.jpeg.len() - 2..], &[0xFF, 0xD9]);
        let f2 = backend.capture(&req).unwrap();
        assert_eq!(f1.hash, f2.hash);

        backend
            .send_input(InputEvent::Click {
                x: 0.3,
                y: 0.4,
                button: MouseButton::Left,
                double: false,
            })
            .unwrap();
        let f3 = backend.capture(&req).unwrap();
        assert_ne!(f1.hash, f3.hash);

        // Switching displays works and returns distinct dimensions/content.
        let f4 = backend
            .capture(&FrameRequest {
                display_id: Some("display-2".into()),
                low_data: true,
                refresh: true,
            })
            .unwrap();
        assert_eq!(f4.display_id, "display-2");
        assert_eq!(f4.width, 480);
        assert_ne!(f3.hash, f4.hash);
    }

    #[test]
    fn config_defaults_to_off_and_persists_cleanly() {
        let dir = std::env::temp_dir().join(format!("ace-handoff-cfg-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("handoff.json");
        let broker = HandoffBroker::new(path.clone());
        assert!(!broker.config.lock().screen_enabled);
        save_config(
            &path,
            &PersistedConfig {
                screen_enabled: true,
            },
        )
        .unwrap();
        let reloaded = HandoffBroker::new(path);
        assert!(reloaded.config.lock().screen_enabled);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn paired_user_routes_enforce_single_claim_token_and_rate_limit() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!("ace-handoff-rpc-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("ace.db");
        let state = AppState::initialize(&db, 0, dir.display().to_string(), None).unwrap();
        state.handoff.set_screen_enabled(true).unwrap();

        // Register a valid paired device hash as Direct TLS / WebRTC would.
        let dev_a = "ace-tls-device:device-a-hash";
        let dev_b = "ace-tls-device:device-b-hash";
        let inv_a = "ace-tls-invite:a";
        let inv_b = "ace-tls-invite:b";
        let exp = (Utc::now() + ChronoDuration::minutes(15)).timestamp();
        state.store.issue_invite(inv_a, exp).unwrap();
        state.store.issue_invite(inv_b, exp).unwrap();
        assert!(state.store.redeem(inv_a, dev_a, "Galaxy Fold").unwrap());
        assert!(state.store.redeem(inv_b, dev_b, "Other Phone").unwrap());

        // Seed a synthetic active session directly for pure transport/broker verification.
        let chat_id = Uuid::new_v4();
        let task_id = Uuid::new_v4();
        let handoff_id = Uuid::new_v4();
        let (outcome_tx, outcome_rx) = watch::channel(None);
        {
            let mut active = state.handoff.active.lock();
            *active = Some(ActiveSession {
                id: handoff_id,
                chat_id,
                task_id,
                message_id: 1,
                run_key: RunId::Task(task_id),
                kind: HandoffKind::Screen,
                reason: "Sign in to Unity Hub".into(),
                preferred_display: None,
                expires_at: Utc::now() + ChronoDuration::minutes(5),
                phase: SessionPhase::Pending,
                outcome_tx,
            });
        }
        // Directly transition using synthetic backend so test never depends on host env var.
        let token = format!("{}{}", generate_token(), generate_token());
        {
            let mut active = state.handoff.active.lock();
            let sess = active.as_mut().unwrap();
            let now = Instant::now();
            sess.phase = SessionPhase::Claimed(Box::new(ClaimedState {
                owner_key: Some(dev_a.to_string()),
                owner_label: "Galaxy Fold".into(),
                session_token: token.clone(),
                last_active: now,
                next_frame_at: now,
                last_hash: None,
                last_display: Some("display-1".into()),
                frame_seq: 0,
                rate_window_start: now,
                rate_events: 0,
                backend: Arc::new(synthetic::SyntheticBackend::open(None)),
            }));
        }

        let router_for = |hash: &str| {
            crate::server::user_routes()
                .layer(Extension(Access(Some(hash.to_string()))))
                .with_state(Arc::clone(&state))
        };

        // 1. Second device cannot claim already-claimed session (409).
        let claim2 = router_for(dev_b)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/claim"))
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(claim2.status(), StatusCode::CONFLICT);

        // 2. Second device with stolen token still gets 403 Forbidden (bound to Access).
        let stolen = router_for(dev_b)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/frame"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"session_token": token}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stolen.status(), StatusCode::FORBIDDEN);

        // 3. Owner device pulls real JPEG frame, then unchanged frame.
        let frame1 = router_for(dev_a)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/frame"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"session_token": token, "refresh": true}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(frame1.status(), StatusCode::OK);
        let body1: Value =
            serde_json::from_slice(&to_bytes(frame1.into_body(), 2 * 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body1["unchanged"], false);
        assert_eq!(body1["mime"], "image/jpeg");
        assert!(body1["data"].as_str().unwrap().len() > 200);

        let frame2 = router_for(dev_a)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/frame"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"session_token": token, "refresh": false}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(frame2.status(), StatusCode::OK);
        let body2: Value =
            serde_json::from_slice(&to_bytes(frame2.into_body(), 256 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body2["unchanged"], true);
        assert!(body2.get("data").is_none());

        // 4. Owner device sends input; rate limit enforces 429 beyond 120 events/sec.
        let batch = json!({
            "session_token": token,
            "events": (0..16).map(|_| json!({"type": "pointer_move", "x": 0.4, "y": 0.6})).collect::<Vec<_>>()
        })
        .to_string();
        for _ in 0..7 {
            let ok = router_for(dev_a)
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/input"))
                        .header("content-type", "application/json")
                        .body(Body::from(batch.clone()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(ok.status(), StatusCode::OK);
        }
        let limited = router_for(dev_a)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/input"))
                    .header("content-type", "application/json")
                    .body(Body::from(batch))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);

        // 5. Explicit return closes session cleanly with HandoffOutcome::Returned.
        let ret = router_for(dev_a)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/chats/{chat_id}/handoff/{handoff_id}/return"))
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"session_token": token}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ret.status(), StatusCode::OK);
        assert_eq!(
            outcome_rx.borrow().as_ref().map(|o| o.0),
            Some(HandoffOutcome::Returned)
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
