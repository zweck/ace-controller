mod intent;
mod permissions;
mod routing;
pub(crate) mod schedules;
mod updates;
use crate::catalog;
use crate::state::AppState;
use ace_agents::chat as cli;
use ace_core::store::Assignment;
use ace_protocol::{
    AgentProviderKind, AssumedIntentConfig, Chat, ChatLoopConfig, ChatMessage, ChatTarget,
    LoopStatus, MethodologyPreset, PendingClarification, PerpetualLoopConfig, ReplyStatus,
    ServerEvent, TaskActivity,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::Utc;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

const MAX_ACTIVE: usize = 8;
const MAX_MESSAGE_BYTES: usize = 65536;
const CHANGE_SEPARATOR: &str = "\n\nAdditional user adjustment:\n";
struct Task {
    routes: routing::Options,
    id: Option<Uuid>,
    reply: i64,
    // For a combined change, earlier parts are already in the prompt.
    history_before: i64,
    target: ChatTarget,
    launcher: Option<cli::Launcher>,
    text: String,
    dictated: bool,
    instructions: String,
    learn_preferences: bool,
    update: Option<updates::Consent>,
    adjustment: bool,
}
impl Task {
    fn combine(&mut self, newer: Task) {
        debug_assert_eq!(self.id, newer.id);
        self.text.push_str(CHANGE_SEPARATOR);
        self.text.push_str(&newer.text);
        self.dictated |= newer.dictated;
        self.reply = newer.reply;
        self.instructions = newer.instructions;
        self.learn_preferences = newer.learn_preferences;
    }
}
pub struct Run {
    update_enabled: bool,
    message: i64,
    schedule_id: Option<Uuid>,
    activity: Option<TaskActivity>,
    checking: bool,
    target: ChatTarget,
    subject: String,
    pub(crate) cancel: Option<oneshot::Sender<()>>,
    updates: mpsc::Sender<()>,
    // The agent may still be starting or acknowledging a previous change.
    // Keep one editable update per task, without delaying a ready agent.
    pending: Option<Task>,
    in_flight: Option<Task>,
}
impl Run {
    fn adjust(&mut self, mut task: Task) {
        task.update = None;
        self.message = task.reply;
        self.activity = None;
        self.checking = false;
        self.subject = truncate_chars(&format!("{} {}", self.subject, task.text), 1024);
        if let Some(pending) = &mut self.pending {
            pending.combine(task);
        } else {
            self.pending = Some(task);
            // If the provider just exited, its finalizer handles the change.
            let _ = self.updates.try_send(());
        }
    }

    fn take_update(&mut self) -> anyhow::Result<String> {
        anyhow::ensure!(self.cancel.is_some(), "Task stopped");
        anyhow::ensure!(self.in_flight.is_none(), "Adjustment already in flight");
        let task = self
            .pending
            .take()
            .ok_or_else(|| anyhow::anyhow!("Missing adjustment"))?;
        let mut update = String::new();
        if task.dictated {
            update.push_str(cli::DICTATION_HINT);
            update.push('\n');
        }
        update.push_str("User adjustment to the current task. Preserve work already done and apply this change now.\n");
        update.push_str(&task.text);
        if self.update_enabled {
            self.update_enabled = false;
            update.push_str("\n\n[ACE] This adjustment cancels standing update permission for this turn. Do not start an update using the earlier permission.");
        }
        self.in_flight = Some(task);
        Ok(update)
    }

    fn unacknowledged(&mut self) -> Option<Task> {
        let Some(mut sent) = self.in_flight.take() else {
            return self.pending.take();
        };
        if let Some(pending) = self.pending.take() {
            sent.combine(pending);
        }
        Some(sent)
    }
}
// Independent main-chat requests each need their own estimate and cancellation
// handle. A subagent keeps its key across adjustments and completion checks.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunId {
    Main(i64),
    Task(Uuid),
}
impl RunId {
    fn for_reply(task: Option<Uuid>, reply: i64) -> Self {
        task.map_or(Self::Main(reply), Self::Task)
    }
}
type Workers = HashMap<(Uuid, RunId), Run>;
pub type Runs = Mutex<Workers>;
pub type App = State<Arc<AppState>>;
pub type Error = (StatusCode, Json<Value>);
pub fn err(status: StatusCode, msg: impl ToString) -> Error {
    (status, Json(json!({"error":msg.to_string()})))
}
pub fn internal(e: impl std::fmt::Display) -> Error {
    tracing::error!("Storage error: {e}");
    err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Could not save or read ACE data",
    )
}
pub fn bad(msg: impl ToString) -> Error {
    err(StatusCode::BAD_REQUEST, msg)
}

// Keep this summary independent of pagination and omit transcripts and command output.
async fn activity(State(s): App) -> Json<Vec<Value>> {
    let runs = s.chat_runs.lock();
    Json(
        runs.iter()
            .map(|((context, key), run)| {
                let task = match key {
                    RunId::Main(_) => None,
                    RunId::Task(id) => Some(id),
                };
                json!({
                    "context_id": context, "task_id": task, "message_id": run.message,
                    "checking": run.checking, "stopping": run.cancel.is_none(),
                    "activity": run.activity, "target": run.target
                })
            })
            .collect(),
    )
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .merge(catalog::routes())
        .merge(permissions::routes())
        .merge(updates::routes())
        .merge(schedules::routes())
        .merge(crate::uploads::routes())
        .route("/api/activity", get(activity))
        .route("/api/providers/{provider}/models", get(models))
        .route(
            "/api/chats/assumed-intent-default",
            get(get_default_assumed_intent).put(set_default_assumed_intent),
        )
        .route("/api/chats", get(list).post(create))
        .route("/api/chats/{id}", get(detail).patch(change))
        .route("/api/chats/{id}/title", axum::routing::patch(rename))
        .route("/api/chats/{id}/move", post(move_scratch))
        .route("/api/chats/{id}/messages", get(history).post(send))
        .route(
            "/api/chats/{id}/completion-check",
            axum::routing::patch(check_setting),
        )
        .route(
            "/api/chats/{id}/assumed-intent",
            axum::routing::patch(assumed_intent_setting),
        )
        .route(
            "/api/chats/{id}/assumed-intent/proceed",
            post(assumed_intent_proceed),
        )
        .route(
            "/api/chats/{id}/assumed-intent/snooze",
            post(assumed_intent_snooze),
        )
        .route(
            "/api/chats/{id}/assumed-intent/cancel",
            post(assumed_intent_cancel),
        )
        .route("/api/chats/{id}/loop", axum::routing::patch(loop_setting))
        .route("/api/chats/{id}/loop/start", post(start_chat_loop))
        .route("/api/chats/{id}/stop", post(stop))
}

#[derive(Deserialize, Default)]
struct Page {
    request_id: Option<Uuid>,
    before: Option<i64>,
    workspace_id: Option<i64>,
    #[serde(default)]
    offset: u32,
}
#[derive(Deserialize)]
struct Create {
    #[serde(default)]
    title: String,
    completion_check: Option<bool>,
    #[serde(default)]
    loop_config: Option<ChatLoopConfig>,
    #[serde(default)]
    assumed_intent: Option<AssumedIntentConfig>,
    #[serde(flatten)]
    target: ChatTarget,
    workspace_id: Option<i64>,
    #[serde(flatten)]
    location: catalog::Location,
}
#[derive(Deserialize)]
struct Send {
    text: String,
    request_id: Uuid,
    workspace_id: Option<i64>,
    #[serde(default)]
    dictated: bool,
    task_id: Option<Uuid>,
    #[serde(default)]
    new_task: bool,
    replace_message_id: Option<i64>,
    #[serde(flatten)]
    target: ChatTarget,
}

impl Send {
    fn proceed(
        s: &AppState,
        id: Uuid,
        target: ChatTarget,
        pending: PendingClarification,
    ) -> Result<Self, Error> {
        // A timer may continue only under the settings that generated the question.
        if s.store
            .reply_target(id, pending.message_id)
            .map_err(internal)?
            != target
        {
            return Err(bad("Agent settings changed. Answer the question in chat."));
        }
        Ok(Self {
            text: pending.recommended_answer,
            new_task: false,
            replace_message_id: None,
            request_id: Uuid::new_v4(),
            workspace_id: None,
            dictated: false,
            task_id: s
                .store
                .task_for_reply(id, pending.message_id)
                .map_err(internal)?,
            target,
        })
    }
}

pub fn installed(s: &AppState, target: &ChatTarget) -> Result<Option<cli::Launcher>, Error> {
    let launcher = target
        .options
        .launcher
        .as_ref()
        .and_then(|id| s.launchers.lock().get(id).cloned());
    cli::validate_selection(target, launcher.as_ref()).map_err(bad)?;
    let key = catalog::provider_id(&target.provider, target.options.launcher.as_deref());
    if s.store
        .disabled_providers()
        .map_err(internal)?
        .contains(&key)
    {
        return Err(bad("This chat provider is disabled. Enable it in Host."));
    }
    if let Some(l) = launcher {
        if ace_agents::providers::which_binary(&l.command[0]).is_none() {
            return Err(bad(
                "This host launcher is unavailable. Select another agent.",
            ));
        }
        return Ok(Some(l));
    }
    if s.providers
        .lock()
        .iter()
        .any(|p| p.kind == target.provider && p.installed)
    {
        Ok(None)
    } else {
        Err(bad("This agent is not installed on the host"))
    }
}
#[derive(Deserialize)]
struct ModelQuery {
    launcher: Option<String>,
    #[serde(default)]
    details: bool,
}

async fn models(
    State(s): App,
    Path(kind): Path<AgentProviderKind>,
    Query(options): Query<ModelQuery>,
) -> Result<Json<Value>, Error> {
    let launcher = installed(
        &s,
        &ChatTarget {
            options: ace_protocol::ChatOptions {
                launcher: options.launcher.clone(),
                ..Default::default()
            },
            provider: kind.clone(),
            model: None,
        },
    )?;
    let catalog = cli::models(kind, launcher.as_ref()).await;
    Ok(Json(if options.details {
        json!(catalog)
    } else {
        json!(catalog.models)
    }))
}
async fn list(State(s): App, Query(page): Query<Page>) -> Result<Json<Vec<Chat>>, Error> {
    Ok(Json(
        s.store
            .chats(page.offset, page.workspace_id)
            .map_err(internal)?,
    ))
}
fn find(s: &AppState, id: Uuid) -> Result<Chat, Error> {
    s.store
        .chat(id)
        .map_err(internal)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Chat not found"))
}
fn announce(s: &AppState, c: &Chat) {
    let _ = s.events.send(ServerEvent::ChatUpdated(c.clone()));
}
async fn detail(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Chat>, Error> {
    Ok(Json(find(&s, id)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MoveDestination {
    WorkspaceId(i64),
    NewWorkspace {
        workspace_path: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        create_folder: bool,
    },
}

async fn move_scratch(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(destination): Json<MoveDestination>,
) -> Result<Json<Value>, Error> {
    let scratch = catalog::lookup(&s, s.scratch_id)?.path;
    let (path, new_name, create) = match destination {
        MoveDestination::WorkspaceId(wid) => {
            let w = catalog::lookup(&s, wid)?;
            if w.archived || wid == s.scratch_id {
                return Err(bad("Choose an active workspace outside Scratch"));
            }
            (PathBuf::from(w.path), None, false)
        }
        MoveDestination::NewWorkspace {
            workspace_path,
            name,
            create_folder,
        } => {
            let name = name.trim().to_owned();
            if create_folder || !name.is_empty() {
                catalog::valid_name(&name)?;
            }
            if !PathBuf::from(&workspace_path).is_absolute()
                && workspace_path != "~"
                && !workspace_path.starts_with("~/")
            {
                return Err(bad("Choose a folder or enter an absolute path"));
            }
            let mut path = catalog::directory(&workspace_path).await?;
            if path == std::path::Path::new(&scratch) {
                return Err(bad("Choose a folder outside Scratch"));
            }
            if create_folder {
                if matches!(name.as_str(), "." | "..") || name.contains(['/', '\\']) {
                    return Err(bad("Use a single folder name without path separators"));
                }
                path.push(&name);
            }
            (path, Some(name), create_folder)
        }
    };
    // Serialize the move with dispatch, loop starts and archiving.
    let runs = s.chat_runs.lock();
    let chat = find(&s, id)?;
    if chat.workspace_path != scratch || chat.worktree_path.is_some() {
        return Err(err(StatusCode::CONFLICT, "Only Scratch chats can be moved"));
    }
    if runs.keys().any(|(chat, _)| *chat == id) || chat.active_message.is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            "Wait for all replies to finish before moving this chat",
        ));
    }
    if chat.pending_clarification.is_some() {
        return Err(err(
            StatusCode::CONFLICT,
            "Answer or cancel the pending question before moving this chat",
        ));
    }
    if let Some(lid) = chat.loop_config.as_ref().and_then(|lc| lc.active_loop_id)
        && s.loops.list().iter().any(|l| {
            l.id == lid
                && matches!(
                    l.status,
                    LoopStatus::Running | LoopStatus::Paused | LoopStatus::WaitingApproval
                )
        })
    {
        return Err(err(
            StatusCode::CONFLICT,
            "Stop the chat loop before moving this chat",
        ));
    }
    let dest = path
        .to_str()
        .ok_or_else(|| bad("Choose a UTF-8 folder path"))?;
    if new_name.is_some()
        && s.store
            .workspaces()
            .map_err(internal)?
            .iter()
            .any(|w| w.path == dest)
    {
        return Err(bad(
            "This folder already has a workspace. Select it as the destination or create a subfolder.",
        ));
    }
    if create {
        // Never merge with an existing directory, follow a leaf symlink or create ancestors.
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
            .create(&path)
            .map_err(|e| bad(format!("Cannot create folder. {e}")))?;
    } else if !path.is_dir() {
        return Err(bad("The workspace folder is missing"));
    }
    let moved = s
        .store
        .move_scratch_chat(id, &scratch, dest, new_name.as_deref())
        .map_err(internal);
    let moved = moved.and_then(|chat| {
        chat.ok_or_else(|| {
            err(
                StatusCode::CONFLICT,
                "Choose an active workspace and an idle Scratch chat",
            )
        })
    });
    if create && moved.is_err() {
        // Only an empty folder created by this request can be removed.
        let _ = std::fs::remove_dir(&path);
    }
    let moved = moved?;
    announce(&s, &moved);
    let _ = s.events.send(ServerEvent::ChatCatalogChanged);
    Ok(Json(
        json!({"chat":moved,"items":s.store.workspaces().map_err(internal)?}),
    ))
}

fn check_workspace(s: &AppState, chat: &Chat, expected: Option<i64>) -> Result<(), Error> {
    if let Some(wid) = expected
        && catalog::lookup(s, wid)?.path
            != chat
                .worktree_path
                .as_ref()
                .unwrap_or(&chat.workspace_path)
                .as_str()
    {
        return Err(err(
            StatusCode::CONFLICT,
            "This chat moved to another workspace. Reopen it before continuing.",
        ));
    }
    Ok(())
}
fn context_title(raw: &str) -> Result<&str, Error> {
    let title = raw.trim();
    if title.chars().count() > 100
        || title
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(bad(
            "A context title can contain up to 100 characters on one line",
        ));
    }
    Ok(title)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    title: String,
    expected_title: Option<String>,
}

async fn rename(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<Rename>,
) -> Result<Json<Chat>, Error> {
    let title = context_title(&req.title)?;
    if title.is_empty() {
        return Err(bad("Enter a context name"));
    }
    let _guard = s.chat_runs.lock();
    let mut chat = find(&s, id)?;
    if title == chat.title {
        return Ok(Json(chat));
    }
    let previous = req.expected_title.as_deref().unwrap_or(&chat.title);
    if !s.store.rename_chat(id, previous, title).map_err(internal)? {
        return Err(err(
            StatusCode::CONFLICT,
            "This context was renamed elsewhere. Reopen its details to see the new name.",
        ));
    }
    chat.title = title.into();
    announce(&s, &chat);
    Ok(Json(chat))
}

async fn create(State(s): App, Json(req): Json<Create>) -> Result<Json<Chat>, Error> {
    installed(&s, &req.target)?;
    let title = context_title(&req.title)?;
    let w = if let Some(id) = req.workspace_id {
        catalog::lookup(&s, id)?
    } else {
        catalog::register(&s, req.location).await?
    };
    let _guard = s.chat_runs.lock();
    if !s.store.workspace_active(&w.path).map_err(internal)?
        || !std::path::Path::new(&w.path).is_dir()
    {
        return Err(bad("Restore this workspace before creating chats"));
    }
    let id = Uuid::new_v4();
    let worktree_path = (w.root != w.path).then_some(w.path);
    let workspace_path = w.root;
    let loop_config = req.loop_config.map(sanitize_loop_config);
    let assumed_intent = match req.assumed_intent {
        Some(ai) => Some(sanitize_assumed_intent(ai)),
        None => {
            let def = s.store.default_assumed_intent().map_err(internal)?;
            def.enabled.then_some(def)
        }
    };
    let c = Chat {
        id,
        title: title.into(),
        target: req.target,
        workspace_path,
        worktree_path,
        updated_at: Utc::now(),
        active_message: None,
        active_messages: Vec::new(),
        active_subagents: 0,
        active_from: None,
        completion_check: req.completion_check.unwrap_or(true),
        loop_config,
        assumed_intent,
        pending_clarification: None,
    };
    s.store.create_chat(&c).map_err(internal)?;
    let _ = s.events.send(ServerEvent::ChatCatalogChanged);
    announce(&s, &c);
    Ok(Json(c))
}
async fn change(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(target): Json<ChatTarget>,
) -> Result<Json<Chat>, Error> {
    installed(&s, &target)?;
    let runs = s.chat_runs.lock();
    let full = |t: &ChatTarget| {
        t.provider == AgentProviderKind::Antigravity
            && t.options.launcher.is_none()
            && t.options.mode.as_deref() == Some("full-access")
    };
    if runs
        .iter()
        .any(|((chat, _), run)| *chat == id && full(&run.target) != full(&target))
    {
        return Err(err(
            StatusCode::CONFLICT,
            "Finish or stop the active turn before switching Full access.",
        ));
    }
    s.store.set_chat_target(id, &target).map_err(internal)?;
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

#[derive(Deserialize)]
struct CheckSetting {
    enabled: bool,
}

async fn check_setting(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<CheckSetting>,
) -> Result<Json<Chat>, Error> {
    let mut runs = s.chat_runs.lock();
    let mut chat = find(&s, id)?;
    s.store
        .set_completion_check(id, req.enabled)
        .map_err(internal)?;
    chat.completion_check = req.enabled;
    if !req.enabled {
        for ((chat_id, _), run) in runs.iter_mut() {
            if *chat_id == id
                && run.checking
                && let Some(cancel) = run.cancel.take()
            {
                let _ = cancel.send(());
            }
        }
    }
    announce(&s, &chat);
    Ok(Json(chat))
}

fn sanitize_assumed_intent(mut ai: AssumedIntentConfig) -> AssumedIntentConfig {
    ai.timeout_minutes = ai.timeout_minutes.clamp(1, 120);
    ai
}

fn assumed_intent_unit_secs() -> i64 {
    std::env::var("ACE_ASSUMED_INTENT_UNIT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .map(|v| v.clamp(1, 60))
        .unwrap_or(60)
}

fn assumed_intent_duration(timeout_minutes: u16) -> chrono::Duration {
    chrono::Duration::seconds(i64::from(timeout_minutes.clamp(1, 120)) * assumed_intent_unit_secs())
}

fn format_assumed_intent_prompt(ai: &AssumedIntentConfig) -> String {
    let mins = ai.timeout_minutes.clamp(1, 120);
    format!(
        "\n\n[ACE Assumed Intent — ON ({mins} min auto-proceed timeout)]\n\
         Infer the practical goal from the current request and the user's previous behaviour in this chat. Look for repeated explicit requests, choices and follow-ups in similar situations. Ignore agent suggestions, scheduled runs, automatic replies and silence as evidence of preference. \
         Use consistent patterns to fill in routine details of authorized work and anticipate the next useful step. Briefly explain a material assumption. The current request and newer corrections take precedence. If evidence is sparse or conflicting, do not guess a preference. \
         For an action needing approval, use past choices only to tailor the offer, such as which device to update and when. Never expand scope, treat a previous approval as consent, or add another device. \
         When the user reports a failure or asks why something just failed, assume they want it working again. \
         Include repair and verification in any time estimate. Diagnose the cause, apply a clear, safe, reversible fix within the selected permissions and verify it in this turn. Report the cause and result. \
         Respect requests for diagnosis only, read-only work or a plan. Leave unrelated work alone. Never infer permission to bypass safeguards or take destructive or external actions. \
         Offer the practical next step when a status check reveals unfinished work, such as an uninstalled build. If explicit approval is required, ask using requires_approval=true and wait for an actual reply. A timeout cannot grant permission.\n\
         If you need a decision between authorized options before continuing, ask concisely using a fenced ```ace-ui JSON block with \"kind\": \"clarify\" (or \"decision\"). \
         List clear options, prefer the user's consistent choice when applicable, mark your single best choice with \"recommended\": true on that option (and include \"recommended_summary\": \"short summary of what you will do\"), and end your turn cleanly. \
         If the user does not respond within {mins} minutes, ACE will automatically continue using your recommended option."
    )
}

async fn get_default_assumed_intent(State(s): App) -> Result<Json<AssumedIntentConfig>, Error> {
    Ok(Json(s.store.default_assumed_intent().map_err(internal)?))
}

async fn set_default_assumed_intent(
    State(s): App,
    Json(req): Json<AssumedIntentConfig>,
) -> Result<Json<AssumedIntentConfig>, Error> {
    let cfg = sanitize_assumed_intent(req);
    s.store.set_default_assumed_intent(&cfg).map_err(internal)?;
    Ok(Json(cfg))
}

async fn assumed_intent_setting(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<AssumedIntentConfig>,
) -> Result<Json<Chat>, Error> {
    let cfg = sanitize_assumed_intent(req);
    let _guard = s.chat_runs.lock();
    let _ = find(&s, id)?;
    s.store.set_assumed_intent(id, &cfg).map_err(internal)?;
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

#[derive(Deserialize, Default)]
struct SnoozeRequest {
    minutes: Option<u16>,
}

async fn assumed_intent_snooze(
    State(s): App,
    Path(id): Path<Uuid>,
    body: Option<Json<SnoozeRequest>>,
) -> Result<Json<Chat>, Error> {
    let mins = body.and_then(|b| b.0.minutes).unwrap_or(15).clamp(1, 120);
    let extra = assumed_intent_duration(mins);
    let max_cap = chrono::Duration::seconds(24 * 60 * assumed_intent_unit_secs());
    let _guard = s.chat_runs.lock();
    let _ = find(&s, id)?;
    let updated = s
        .store
        .snooze_pending_clarification(id, extra, Utc::now(), max_cap)
        .map_err(internal)?;
    if updated.is_none() {
        return Err(bad("No pending clarification to snooze"));
    }
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

async fn assumed_intent_cancel(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Chat>, Error> {
    let _guard = s.chat_runs.lock();
    let _ = find(&s, id)?;
    s.store
        .set_pending_clarification(id, None)
        .map_err(internal)?;
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

async fn assumed_intent_proceed(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Value>, Error> {
    let mut runs = s.chat_runs.lock();
    let req = {
        let chat = find(&s, id)?;
        let pending = chat
            .pending_clarification
            .ok_or_else(|| bad("No pending clarification to proceed with"))?;
        Send::proceed(&s, id, chat.target, pending)?
    };
    let result = dispatch_locked(s.clone(), id, req, Origin::Clarification, &mut runs)?;
    Ok(Json(result))
}

pub async fn process_due_clarifications(s: &Arc<AppState>) {
    let now = Utc::now();
    // 1. Fire 5-minute heads-up reminders (only for contexts with timeout > 5 min)
    let lead = chrono::Duration::seconds(5 * assumed_intent_unit_secs());
    if let Ok(reminders) = s.store.take_due_reminders(now, lead) {
        for (chat_id, pending) in reminders {
            let Ok(chat) = find(s, chat_id) else {
                continue;
            };
            if !chat.assumed_intent.as_ref().is_some_and(|ai| ai.enabled) {
                continue;
            }
            let unit = assumed_intent_unit_secs().max(1);
            let rem_secs = (pending.proceed_at - now).num_seconds().max(1);
            let minutes_left = ((rem_secs + unit - 1) / unit).clamp(1, 5) as u16;
            let title = Some(chat.title.trim().to_string()).filter(|t| !t.is_empty());
            let _ = s.events.send(ServerEvent::ChatAssumedIntentReminder {
                chat_id,
                message_id: pending.message_id,
                title: title.clone(),
                summary: pending.summary.clone(),
                minutes_left,
                proceed_at: pending.proceed_at,
            });
            notify_desktop_reminder(chat_id, title.as_deref(), &pending.summary, minutes_left);
        }
    }

    // Don't allow a move between claiming a pending answer and dispatching it.
    let mut runs = s.chat_runs.lock();
    let Ok(due) = s.store.take_due_clarifications(now) else {
        return;
    };
    for (chat_id, pending) in due {
        let Ok(chat) = find(s, chat_id) else {
            continue;
        };
        if !chat.assumed_intent.as_ref().is_some_and(|ai| ai.enabled) {
            announce(s, &chat);
            continue;
        }
        tracing::info!(
            "Assumed intent timeout reached for chat {chat_id}; auto-proceeding with recommended choice"
        );
        if let Err((_, err_json)) = Send::proceed(s, chat_id, chat.target.clone(), pending)
            .and_then(|req| {
                dispatch_locked(
                    Arc::clone(s),
                    chat_id,
                    req,
                    Origin::Clarification,
                    &mut runs,
                )
            })
        {
            tracing::warn!(
                "Assumed intent auto-proceed skipped for chat {chat_id}: {}",
                err_json.0
            );
            if let Ok(updated) = find(s, chat_id) {
                announce(s, &updated);
            }
        }
    }
}

fn extract_ace_ui_blocks(raw: &str) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut lines = raw.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed == "```ace-ui" || trimmed == "```ace-loop" {
            let mut body = String::new();
            for next in lines.by_ref() {
                if next.trim() == "```" {
                    break;
                }
                body.push_str(next);
                body.push('\n');
            }
            if let Ok(val) = serde_json::from_str::<Value>(body.trim()) {
                blocks.push(val);
            }
        }
    }
    blocks
}

fn pick_recommended_option(q: &Value) -> Option<String> {
    if let Some(opts) = q.get("options").and_then(Value::as_array) {
        // 1. Explicit `recommended: true` flag on option object
        for opt in opts {
            if opt.get("recommended").and_then(Value::as_bool) == Some(true)
                && let Some(v) = opt
                    .get("label")
                    .or_else(|| opt.get("value"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                return Some(v.to_string());
            }
        }
        // 2. Option containing "(Recommended)"
        for opt in opts {
            let s = opt
                .as_str()
                .or_else(|| opt.get("label").and_then(Value::as_str))
                .or_else(|| opt.get("value").and_then(Value::as_str));
            if let Some(text) = s
                && text.to_ascii_lowercase().contains("(recommended)")
            {
                return Some(text.trim().to_string());
            }
        }
        // 3. Explicit question default
        if let Some(def) = q.get("default") {
            if let Some(s) = def.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(arr) = def.as_array() {
                let joined: Vec<&str> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !joined.is_empty() {
                    return Some(joined.join(", "));
                }
            }
        }
    }
    if let Some(def) = q.get("default") {
        if let Some(b) = def.as_bool() {
            return Some(if b { "Yes" } else { "No" }.to_string());
        }
        if let Some(s) = def.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
    }
    None
}

fn looks_like_plaintext_clarification(raw: &str) -> bool {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return false;
    }
    let tail_start = lines.len().saturating_sub(6);
    let tail = lines[tail_start..].join(" ");
    if !tail.contains('?') {
        return false;
    }
    let lower_tail = tail.to_ascii_lowercase();
    for closing in [
        "anything else",
        "need any other",
        "have any questions",
        "want me to explain",
        "can i help you with",
        "let me know if you need",
        "let me know if you'd like",
        "let me know if you want",
    ] {
        if lower_tail.contains(closing) {
            return false;
        }
    }
    let lower_all = raw.to_ascii_lowercase();
    [
        "before i proceed",
        "before proceeding",
        "which option",
        "which approach",
        "which one",
        "please confirm",
        "please clarify",
        "should i ",
        "do you want me to ",
        "would you prefer",
        "which do you prefer",
        "let me know which",
        "i recommend",
        "recommended option",
        "option 1",
        "option a",
    ]
    .iter()
    .any(|needle| lower_all.contains(needle))
}

// An approval is never eligible for the timer, even if a provider also
// recommends a choice or uses an older card without the explicit flag.
fn needs_approval(raw: &str, blocks: &[Value]) -> bool {
    fn marked(value: &Value) -> bool {
        match value {
            Value::Array(items) => items.iter().any(marked),
            Value::Object(fields) => {
                value["requires_approval"] == true || fields.values().any(marked)
            }
            _ => false,
        }
    }
    if blocks.iter().any(marked) {
        return true;
    }
    let lower = raw.to_lowercase();
    if lower.contains("always allow") || lower.contains("automatic ace updates") {
        return true;
    }
    lower.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(
            word,
            "install"
                | "reinstall"
                | "uninstall"
                | "installation"
                | "deploy"
                | "publish"
                | "approval"
                | "approve"
                | "permission"
                | "permissions"
                | "authorize"
                | "authorise"
        )
    })
}

// Some providers answer terse device status questions literally. Keep this
// fallback narrow and leave positive, inconclusive and status-only replies alone.
fn missing_install_offer(request: &str, answer: &str) -> bool {
    let question = request.trim().to_lowercase();
    let answer = answer.trim().to_lowercase().replace(['*', '_'], "");
    (question.starts_with("installed on ")
        || question.starts_with("is it installed")
        || question.starts_with("is this installed")
        || question.starts_with("did you install"))
        && !["only", "just", "don’t", "don't", "do not", "no follow"]
            .iter()
            .any(|w| question.contains(w))
        && !answer.contains('?')
        && !answer.contains("```")
        && (answer.starts_with("no.")
            || answer.starts_with("no,")
            || answer == "no"
            || [
                "not installed",
                "not been installed",
                "haven't been installed",
                "hasn't been installed",
                "isn’t installed",
                "isn't installed",
            ]
            .iter()
            .any(|w| answer.contains(w)))
}

fn extract_pending_clarification(
    reply_text: &str,
    message_id: i64,
    timeout_minutes: u16,
    now: chrono::DateTime<Utc>,
) -> Option<PendingClarification> {
    let proceed_at = now + assumed_intent_duration(timeout_minutes);
    let blocks = extract_ace_ui_blocks(reply_text);
    if needs_approval(reply_text, &blocks) {
        return None;
    }
    for block in blocks {
        let kind = block
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if kind == "clarify" {
            let mut choices: Vec<(String, String)> = Vec::new();
            if let Some(questions) = block.get("questions").and_then(Value::as_array) {
                for (idx, q) in questions.iter().enumerate() {
                    let label = q
                        .get("label")
                        .or_else(|| q.get("question"))
                        .or_else(|| q.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Question {}", idx + 1));
                    choices.push((label, pick_recommended_option(q)?));
                }
            }
            let explicit_summary = block
                .get("recommended_summary")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let explicit_answer = block
                .get("recommended_answer")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let summary = if let Some(s) = explicit_summary {
                truncate_chars(s, 120)
            } else if !choices.is_empty() {
                let joined = choices
                    .iter()
                    .map(|(_, v)| v.as_str())
                    .collect::<Vec<_>>()
                    .join(" · ");
                truncate_chars(&joined, 120)
            } else {
                "Proceed with recommended option".to_string()
            };

            let recommended_answer = if let Some(ans) = explicit_answer {
                format!("Assumed intent (auto-proceeded after timeout with no reply): {ans}")
            } else if !choices.is_empty() {
                let bullets = choices
                    .iter()
                    .map(|(k, v)| format!("- {k}: {v}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                format!(
                    "Assumed intent (auto-proceeded after timeout with no reply — using your recommended choices):\n{bullets}\n\nPlease proceed now."
                )
            } else {
                return None;
            };

            return Some(PendingClarification {
                message_id,
                recommended_answer,
                summary,
                proceed_at,
            });
        }
        if kind == "decision"
            && let Some(opts) = block.get("options").and_then(Value::as_array)
            && !opts.is_empty()
        {
            let best = opts
                .iter()
                .find(|o| o.get("recommended").and_then(Value::as_bool) == Some(true))
                .or_else(|| {
                    opts.iter()
                        .filter(|o| {
                            o["scores"]
                                .as_array()
                                .is_some_and(|scores| !scores.is_empty())
                        })
                        .max_by(|a, b| {
                            let score = |v: &Value| -> f64 {
                                let arr = v.get("scores").and_then(Value::as_array);
                                match arr {
                                    Some(items) if !items.is_empty() => {
                                        items.iter().filter_map(Value::as_f64).sum::<f64>()
                                            / (items.len() as f64)
                                    }
                                    _ => 0.0,
                                }
                            };
                            score(a)
                                .partial_cmp(&score(b))
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                })?;
            let name = best
                .get("name")
                .or_else(|| best.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("the recommended option");
            return Some(PendingClarification {
                message_id,
                recommended_answer: format!(
                    "Assumed intent (auto-proceeded after timeout with no reply): go with {name}. Please proceed now."
                ),
                summary: truncate_chars(&format!("Go with {name}"), 120),
                proceed_at,
            });
        }
    }

    if looks_like_plaintext_clarification(reply_text)
        && reply_text.to_ascii_lowercase().contains("recommend")
    {
        let summary = reply_text
            .lines()
            .map(str::trim)
            .find(|l| l.to_ascii_lowercase().contains("recommend"))
            .map(|l| truncate_chars(&strip_markdown_inline(l), 120))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Proceed with the agent's recommended option".to_string());
        return Some(PendingClarification {
            message_id,
            recommended_answer: "Assumed intent (auto-proceeded after timeout with no reply). Please proceed with whichever option you think is best.".to_string(),
            summary,
            proceed_at,
        });
    }
    None
}

fn sanitize_loop_config(mut lc: ChatLoopConfig) -> ChatLoopConfig {
    lc.verify_command = lc
        .verify_command
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    lc.breaker_threshold = lc.breaker_threshold.clamp(1, 20);
    lc.cooldown_secs = lc.cooldown_secs.min(300);
    if lc.infinite {
        lc.max_iterations = None;
    } else {
        lc.max_iterations = Some(lc.max_iterations.unwrap_or(8).clamp(1, 200));
    }
    lc
}

fn methodology_label(m: MethodologyPreset) -> &'static str {
    match m {
        MethodologyPreset::RalphPerpetual => "Ralph Perpetual",
        MethodologyPreset::PlanExecuteReview => "Plan → Execute → Review",
        MethodologyPreset::CouncilSwarm => "Council Swarm",
        MethodologyPreset::OvernightCaretaker => "Overnight Caretaker",
    }
}

fn format_loop_prompt_instructions(lc: &ChatLoopConfig) -> String {
    let verify = lc
        .verify_command
        .as_deref()
        .unwrap_or("(not set yet — recommend one if appropriate)");
    let budget = if lc.infinite {
        "infinite (until circuit breaker or user stops)".to_string()
    } else {
        format!("max {} iterations", lc.max_iterations.unwrap_or(8))
    };
    format!(
        "\n\n[ACE Context Loop Setup]\n\
The user selected an autonomous `{method}` loop for this context.\n\
Current loop settings: methodology=`{method_key}`, verify_command=`{verify}`, budget={budget}, adversarial_review={rev}, isolate_worktree={iso}.\n\
Before running or editing files:\n\
1. If any essential detail for the loop is unclear or missing (such as the verification command, acceptance criteria, scope/constraints, or iteration cap), ask concise clarifying questions using a fenced ```ace-ui JSON block:\n\
```ace-ui\n\
{{\"kind\":\"clarify\",\"title\":\"Clarify loop setup\",\"subtitle\":\"Quick checks before launching\",\"questions\":[{{\"id\":\"verify_command\",\"label\":\"Verification command\",\"type\":\"choice\",\"options\":[{{\"value\":\"cargo test\",\"label\":\"cargo test\",\"detail\":\"Run test suite\"}}],\"allow_custom\":true}},{{\"id\":\"scope\",\"label\":\"Constraints\",\"type\":\"text\",\"placeholder\":\"Any files to avoid?\"}}],\"submit_label\":\"Answer & Prepare Loop\"}}\n\
```\n\
Question types supported: `choice` (single select, optional `allow_custom:true`), `multi` (multi-select), `text`, `toggle`.\n\
2. Once the goal and setup are clear (immediately if the prompt is already specific, or right after the user answers), emit a ready-to-launch ```ace-ui JSON block so the user can review and click Start Loop:\n\
```ace-ui\n\
{{\"kind\":\"loop_launch\",\"title\":\"Ready to start {method} Loop\",\"summary\":\"Short explanation of what the loop will do and verify.\",\"config\":{{\"name\":\"Short loop name\",\"goal\":\"Concrete goal for the loop\",\"methodology\":\"{method_key}\",\"verify_command\":\"<command or null>\",\"infinite\":{inf},\"max_iterations\":{max_i},\"adversarial_review\":{rev},\"isolate_worktree\":{iso}}}}}\n\
```\n\
Do not begin long implementation work in this setup turn—let the user answer questions or launch the loop from the card.",
        method = methodology_label(lc.methodology),
        method_key = serde_json::to_string(&lc.methodology)
            .unwrap_or_else(|_| "\"ralph_perpetual\"".into())
            .trim_matches('"'),
        verify = verify,
        budget = budget,
        rev = lc.adversarial_review,
        iso = lc.isolate_worktree,
        inf = lc.infinite,
        max_i = lc
            .max_iterations
            .map(|n| n.to_string())
            .unwrap_or_else(|| "null".into()),
    )
}

#[derive(Deserialize)]
struct LoopSetting {
    config: Option<ChatLoopConfig>,
}

async fn loop_setting(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<LoopSetting>,
) -> Result<Json<Chat>, Error> {
    let _guard = s.chat_runs.lock();
    let mut chat = find(&s, id)?;
    let next = req.config.map(|mut lc| {
        if lc.active_loop_id.is_none() {
            lc.active_loop_id = chat.loop_config.as_ref().and_then(|c| c.active_loop_id);
        }
        sanitize_loop_config(lc)
    });
    s.store.set_chat_loop(id, next.as_ref()).map_err(internal)?;
    chat.loop_config = next;
    announce(&s, &chat);
    Ok(Json(chat))
}

#[derive(Deserialize, Default)]
struct StartChatLoop {
    target: Option<ChatTarget>,
    workspace_id: Option<i64>,
    name: Option<String>,
    goal: Option<String>,
    config: Option<ChatLoopConfig>,
}

pub(crate) fn loop_intent(store: &ace_core::store::AceStore, id: Uuid) -> String {
    let Ok(Some(chat)) = store.chat(id) else {
        return String::new();
    };
    if !chat.assumed_intent.is_some_and(|a| a.enabled) {
        return String::new();
    }
    let hints = store
        .intent_history(id, None, i64::MAX)
        .map(|turns| intent::patterns(&turns).summary())
        .unwrap_or_default();
    format!(
        "\n\n[ACE Assumed Intent — loop] Use repeated choices from the originating chat to resolve routine details within the current goal. Newer instructions override older choices. Verify progress and continue independent work if blocked. Respect denials. Never infer permission or expand scope.\n{hints}"
    )
}

fn start_context_loop(
    s: &Arc<AppState>,
    id: Uuid,
    cfg: PerpetualLoopConfig,
) -> Result<ace_protocol::PerpetualLoop, Error> {
    let loop_id = Uuid::new_v4();
    installed(s, &cfg.target)?;
    s.store
        .bind_loop_context(loop_id, id, &cfg.target)
        .map_err(internal)?;
    let (on_upd, on_log, on_mem) = s.loop_callbacks();
    Ok(s.loops.start_loop(loop_id, cfg, on_upd, on_log, on_mem))
}

async fn start_chat_loop(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<StartChatLoop>,
) -> Result<Json<Value>, Error> {
    let _guard = s.chat_runs.lock();
    let mut chat = find(&s, id)?;
    check_workspace(&s, &chat, req.workspace_id)?;
    if req.target.as_ref().is_some_and(|t| t != &chat.target) {
        return Err(bad(
            "Agent settings changed. Review the selected mode and start again.",
        ));
    }
    if let Some(existing_id) = chat.loop_config.as_ref().and_then(|c| c.active_loop_id)
        && s.loops
            .list()
            .iter()
            .any(|l| l.id == existing_id && l.status == LoopStatus::Running)
    {
        return Err(err(
            StatusCode::CONFLICT,
            "A loop is already running in this context. Pause or stop it first.",
        ));
    }
    let workspace = chat
        .worktree_path
        .clone()
        .unwrap_or_else(|| chat.workspace_path.clone());
    if !s.store.workspace_active(&workspace).map_err(internal)?
        || !PathBuf::from(&workspace).is_dir()
    {
        return Err(bad("Restore this workspace before starting a loop"));
    }
    let mut lc = req
        .config
        .or_else(|| chat.loop_config.clone())
        .unwrap_or(ChatLoopConfig {
            methodology: MethodologyPreset::RalphPerpetual,
            verify_command: None,
            infinite: false,
            max_iterations: Some(8),
            breaker_threshold: 3,
            cooldown_secs: 3,
            adversarial_review: true,
            isolate_worktree: false,
            clarify_before_run: true,
            active_loop_id: None,
        });
    lc = sanitize_loop_config(lc);
    let goal = req
        .goal
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .or_else(|| {
            let t = chat.title.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
        .ok_or_else(|| bad("Enter a goal for this loop"))?;
    let name = req
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| {
            let label = methodology_label(lc.methodology);
            let short = truncate_chars(&goal, 38);
            format!("{label}: {short}")
        });

    let cfg = PerpetualLoopConfig {
        name,
        goal,
        workspace_path: workspace,
        target: chat.target.clone(),
        methodology: lc.methodology,
        verify_command: lc.verify_command.clone(),
        infinite: lc.infinite,
        max_iterations: lc.max_iterations,
        breaker_threshold: lc.breaker_threshold,
        context_hygiene_pct: 68,
        adversarial_review: lc.adversarial_review,
        cooldown_secs: lc.cooldown_secs,
        isolate_worktree: lc.isolate_worktree,
    };
    let lp = start_context_loop(&s, id, cfg)?;
    lc.active_loop_id = Some(lp.id);
    s.store.set_chat_loop(id, Some(&lc)).map_err(internal)?;
    chat.loop_config = Some(lc);
    announce(&s, &chat);
    Ok(Json(json!({ "loop": lp, "chat": chat })))
}

async fn history(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(page): Query<Page>,
) -> Result<Json<Vec<ChatMessage>>, Error> {
    find(&s, id)?;
    let mut messages = s
        .store
        .message_page(id, page.before, page.request_id)
        .map_err(internal)?;
    let runs = s.chat_runs.lock();
    for msg in &mut messages {
        if msg.status == ReplyStatus::Running
            && let Some(run) = runs.get(&(id, RunId::for_reply(msg.task_id, msg.id)))
            && run.message == msg.id
        {
            msg.activity = run.activity;
        }
    }
    Ok(Json(messages))
}
async fn send(
    State(s): App,
    axum::Extension(access): axum::Extension<crate::pairing::Access>,
    Path(id): Path<Uuid>,
    Json(req): Json<Send>,
) -> Result<Json<Value>, Error> {
    let result = dispatch_locked(
        s.clone(),
        id,
        req,
        Origin::User(access.0),
        &mut s.chat_runs.lock(),
    )?;
    Ok(Json(result))
}

enum Origin {
    User(Option<String>),
    Clarification,
    Schedule(Uuid),
}

#[cfg(test)]
fn dispatch_turn(s: Arc<AppState>, id: Uuid, req: Send) -> Result<Value, Error> {
    dispatch_locked(
        s.clone(),
        id,
        req,
        Origin::User(None),
        &mut s.chat_runs.lock(),
    )
}

fn dispatch_locked(
    s: Arc<AppState>,
    id: Uuid,
    req: Send,
    origin: Origin,
    runs: &mut Workers,
) -> Result<Value, Error> {
    let user_send = matches!(origin, Origin::User(_));
    let Send {
        workspace_id,
        target,
        request_id,
        text: raw_text,
        dictated,
        task_id,
        new_task,
        replace_message_id,
    } = req;
    let text = if dictated {
        raw_text.as_str()
    } else {
        raw_text.trim()
    };
    if text.trim().is_empty() || text.len() > MAX_MESSAGE_BYTES || text.contains('\0') {
        return Err(bad("Enter a message of up to 64 KiB"));
    }
    if let Some(reply) = s.store.reply_for(id, request_id).map_err(internal)? {
        let mut result = json!({"message_id":reply});
        let passes = s
            .store
            .message_page(id, None, Some(request_id))
            .map_err(internal)?;
        let tasks: Vec<_> = passes
            .iter()
            .filter(|m| m.role == "assistant")
            .filter_map(|m| m.task_id)
            .collect();
        match tasks.as_slice() {
            [] => {}
            [task] => result["task_id"] = json!(task),
            _ => result["task_ids"] = json!(tasks),
        }
        return Ok(result);
    }
    let launcher = installed(&s, &target)?;
    let c = find(&s, id)?;
    check_workspace(&s, &c, workspace_id)?;
    if let Some(task) = task_id
        && !s.store.has_task(id, task).map_err(internal)?
    {
        return Err(bad("This task is not in the current context."));
    }
    if c.target != target {
        return Err(err(
            StatusCode::CONFLICT,
            "Agent changed on another device. Check the selection and resend.",
        ));
    }
    if new_task && (task_id.is_some() || replace_message_id.is_some()) {
        return Err(bad("Choose a new task or an existing task."));
    }
    let active = runs
        .iter()
        .filter(|((chat, _), run)| *chat == id && run.cancel.is_some());
    let (task_id, new_task) = if user_send && task_id.is_none() && !new_task {
        let candidates = active.clone().filter_map(|((_, key), run)| match key {
            RunId::Task(task) => Some((*task, run.subject.as_str())),
            RunId::Main(_) => None,
        });
        match routing::assess(text, candidates) {
            routing::Route::Adjust(task) => (Some(task), false),
            routing::Route::Delegate => (None, true),
            routing::Route::New => (None, false),
            routing::Route::Choose => {
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error":"Choose which subagent to adjust, or start a new task.", "choose_task":true
                    })),
                ));
            }
        }
    } else {
        (task_id, new_task)
    };
    let running = task_id.and_then(|task| runs.get(&(id, RunId::Task(task))));
    if let Some(message) = replace_message_id
        && running.is_none_or(|r| r.message != message)
    {
        return Err(err(
            StatusCode::CONFLICT,
            "This task has changed. Review the latest reply before resending.",
        ));
    }
    if let Some(run) = running {
        if !user_send || run.cancel.is_none() || run.updates.is_closed() {
            return Err(err(
                StatusCode::CONFLICT,
                "This task is changing. Try again in a moment.",
            ));
        }
        if run.target != target {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error":"This task uses different agent settings. Restore them to adjust it, or start a new task.", "choose_task":true
                })),
            ));
        }
        let bytes = run
            .in_flight
            .iter()
            .chain(&run.pending)
            .fold(text.len(), |n, t| n + CHANGE_SEPARATOR.len() + t.text.len());
        if bytes > MAX_MESSAGE_BYTES {
            return Err(err(
                StatusCode::CONFLICT,
                "Combined changes exceed 64 KiB. Shorten this message or try again in a moment.",
            ));
        }
        if !cli::supports_steering(&target) && replace_message_id.is_none() {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error":"This agent can only take changes at startup. Restart just this task with your adjustment?",
                    "replace_message_id":run.message,"task_id":task_id,"subject":truncate_chars(&run.subject,96)
                })),
            ));
        }
    } else if active.count() >= MAX_ACTIVE {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "Eight tasks are running. Stop a task before starting another.",
        ));
    }
    let adjusts = running.map(|run| run.message);
    let path = c.worktree_path.as_ref().unwrap_or(&c.workspace_path);
    if !s.store.workspace_active(path).map_err(internal)? {
        return Err(bad("Restore this workspace before sending messages"));
    }
    let dir = PathBuf::from(path);
    if !dir.is_dir() {
        return Err(bad(
            "The chat workspace is missing. Restore it before continuing.",
        ));
    }
    // A specifically addressed adjustment must not cancel a sibling's question.
    if let Some(pending) = &c.pending_clarification
        && !new_task
        && (task_id.is_none()
            || s.store
                .task_for_reply(id, pending.message_id)
                .map_err(internal)?
                == task_id)
    {
        s.store
            .set_pending_clarification(id, None)
            .map_err(internal)?;
    }
    let mut instructions = String::new();
    let assumed_intent = c.assumed_intent.as_ref().filter(|ai| ai.enabled);
    if let Some(ai) = assumed_intent {
        instructions.push_str(&format_assumed_intent_prompt(ai));
    }
    let active_loop_running = c
        .loop_config
        .as_ref()
        .and_then(|lc| lc.active_loop_id)
        .is_some_and(|lid| {
            s.loops
                .list()
                .iter()
                .any(|l| l.id == lid && l.status == LoopStatus::Running)
        });
    if let Some(ref lc) = c.loop_config
        && !active_loop_running
    {
        // Follow-ups to an active conversation never launch a new autonomous loop.
        if !lc.clarify_before_run && c.active_message.is_none() && task_id.is_none() {
            let reply = s
                .store
                .save_turn(
                    id,
                    &target,
                    request_id,
                    text,
                    Assignment {
                        dictated,
                        ..Default::default()
                    },
                )
                .map_err(internal)?;
            let mut next_lc = sanitize_loop_config(lc.clone());
            let name = format!(
                "{}: {}",
                methodology_label(next_lc.methodology),
                truncate_chars(text, 38)
            );
            let cfg = PerpetualLoopConfig {
                name: name.clone(),
                goal: if dictated {
                    format!("{}\n\n{text}", cli::DICTATION_HINT)
                } else {
                    text.to_string()
                },
                workspace_path: dir.display().to_string(),
                target: target.clone(),
                methodology: next_lc.methodology,
                verify_command: next_lc.verify_command.clone(),
                infinite: next_lc.infinite,
                max_iterations: next_lc.max_iterations,
                breaker_threshold: next_lc.breaker_threshold,
                context_hygiene_pct: 68,
                adversarial_review: next_lc.adversarial_review,
                cooldown_secs: next_lc.cooldown_secs,
                isolate_worktree: next_lc.isolate_worktree,
            };
            let lp = match start_context_loop(&s, id, cfg) {
                Ok(lp) => lp,
                Err(e) => {
                    let _ = s.store.finish_reply(
                        reply,
                        ReplyStatus::Failed,
                        Some("Could not start the loop"),
                    );
                    return Err(e);
                }
            };
            next_lc.active_loop_id = Some(lp.id);
            let _ = s.store.set_chat_loop(id, Some(&next_lc));
            let card = json!({
                "kind": "loop_launch",
                "title": format!("Started {} Loop", methodology_label(next_lc.methodology)),
                "summary": "Running autonomous loop in this context.",
                "loop_id": lp.id,
                "config": {
                    "name": name,
                    "goal": text,
                    "methodology": next_lc.methodology,
                    "verify_command": next_lc.verify_command,
                    "infinite": next_lc.infinite,
                    "max_iterations": next_lc.max_iterations,
                    "adversarial_review": next_lc.adversarial_review,
                    "isolate_worktree": next_lc.isolate_worktree,
                    "cooldown_secs": next_lc.cooldown_secs,
                    "breaker_threshold": next_lc.breaker_threshold,
                }
            });
            let body = format!(
                "Started **{}** loop for this context.\n\n```ace-ui\n{}\n```",
                methodology_label(next_lc.methodology),
                card
            );
            let _ = s.store.append_reply(reply, &body);
            let _ = s.store.finish_reply(reply, ReplyStatus::Completed, None);
            let updated_chat = find(&s, id).ok();
            let title = updated_chat
                .as_ref()
                .map(|ch| ch.title.trim().to_string())
                .filter(|t| !t.is_empty());
            let _ = s.events.send(ServerEvent::ChatFinished {
                chat_id: id,
                message_id: reply,
                status: ReplyStatus::Completed,
                is_check: false,
                turn_done: true,
                title,
                summary: Some(format!(
                    "Started {} loop.",
                    methodology_label(next_lc.methodology)
                )),
            });
            if let Some(ref ch) = updated_chat {
                announce(&s, ch);
            }
            return Ok(json!({"message_id": reply, "loop_id": lp.id}));
        }
        if lc.clarify_before_run {
            instructions.push_str(&format_loop_prompt_instructions(lc));
        }
    }
    let delegate = new_task || target.options.swarm || c.loop_config.is_some();
    let task_id = task_id.or_else(|| delegate.then(Uuid::new_v4));
    let reply = s
        .store
        .save_turn(
            id,
            &target,
            request_id,
            text,
            Assignment {
                task_id,
                adjusts,
                dictated,
            },
        )
        .map_err(internal)?;
    let update = match &origin {
        Origin::User(Some(key)) if adjusts.is_none() && assumed_intent.is_some() => {
            updates::for_request(&s, &c, key, text, reply)
        }
        _ => None,
    };
    let task = Task {
        routes: if user_send && task_id.is_none() {
            routing::options(runs, id, &target, text)
        } else {
            routing::Options::default()
        },
        id: task_id,
        reply,
        history_before: reply,
        target,
        launcher,
        text: text.into(),
        dictated,
        instructions,
        learn_preferences: user_send && assumed_intent.is_some(),
        update,
        adjustment: adjusts.is_some(),
    };
    if let Some(run) = runs.get_mut(&(id, RunId::for_reply(task_id, reply))) {
        run.adjust(task);
    } else {
        let schedule_id = match origin {
            Origin::Schedule(id) => Some(id),
            _ => None,
        };
        start_task(&s, id, dir, task, runs, schedule_id);
    }
    if let Ok(chat) = find(&s, id) {
        announce(&s, &chat)
    }
    let mut result = json!({"message_id":reply});
    if let Some(task) = task_id {
        result["task_id"] = json!(task);
        result["adjusts"] = json!(adjusts);
    }
    Ok(result)
}

fn start_task(
    s: &Arc<AppState>,
    id: Uuid,
    dir: PathBuf,
    task: Task,
    runs: &mut Workers,
    schedule_id: Option<Uuid>,
) {
    let (tx, rx) = oneshot::channel();
    let (updates, input) = mpsc::channel(1);
    runs.insert(
        (id, RunId::for_reply(task.id, task.reply)),
        Run {
            message: task.reply,
            update_enabled: task.update.is_some(),
            schedule_id,
            activity: None,
            checking: false,
            target: task.target.clone(),
            subject: truncate_chars(&task.text, 1024),
            cancel: Some(tx),
            updates,
            pending: None,
            in_flight: None,
        },
    );
    spawn_task(s.clone(), id, dir, task, rx, input);
}

// Called under the chat lock. Validate the live destination again after
// estimation, and persist the entire handoff before launching any worker.
fn route_reply(
    s: &Arc<AppState>,
    id: Uuid,
    dir: &std::path::Path,
    mut task: Task,
    plan: &str,
    runs: &mut Workers,
) -> anyhow::Result<()> {
    let main = (id, RunId::Main(task.reply));
    let mut scopes = match task.routes.resolve(plan, &task.text)? {
        routing::Destination::Adjust(worker, expected) => {
            let run = runs
                .get_mut(&(id, RunId::Task(worker)))
                .filter(|r| {
                    r.message == expected
                        && r.cancel.is_some()
                        && !r.updates.is_closed()
                        && r.target == task.target
                        && r.pending.is_none()
                        && r.in_flight.is_none()
                })
                .ok_or_else(|| {
                    anyhow::anyhow!("The task changed during routing. Review it before resending.")
                })?;
            s.store
                .delegate_turn(id, task.reply, &[(worker, &task.text)], Some(expected))?;
            task.id = Some(worker);
            task.adjustment = true;
            run.adjust(task);
            runs.remove(&main);
            return Ok(());
        }
        routing::Destination::Tasks(parts) => parts,
    };
    if scopes.len() > routing::capacity(runs, id, true) {
        scopes = vec![&task.text];
    }
    let parts = scopes
        .iter()
        .map(|&part| (Uuid::new_v4(), part))
        .collect::<Vec<_>>();
    let replies = s.store.delegate_turn(id, task.reply, &parts, None)?;
    let schedule_id = runs.remove(&main).and_then(|run| run.schedule_id);
    for (i, ((worker, scope), reply)) in parts.into_iter().zip(replies).enumerate() {
        let mut instructions = task.instructions.clone();
        if scopes.len() > 1 {
            let siblings = scopes
                .iter()
                .enumerate()
                .filter_map(|(j, s)| (i != j).then_some(*s))
                .collect::<Vec<_>>();
            instructions.push_str(&format!(
                "\n\n[ACE parallel work] Only handle the current part above. Other subagents own these parts of the same request (context only): {}. Respect shared constraints. Do not repeat their work or change their files.",
                json!(siblings)
            ));
        }
        let delegated = Task {
            routes: Default::default(),
            id: Some(worker),
            reply,
            history_before: task.history_before,
            target: task.target.clone(),
            launcher: task.launcher.clone(),
            text: scope.into(),
            dictated: task.dictated,
            instructions,
            learn_preferences: task.learn_preferences,
            update: if scopes.len() == 1 {
                task.update.clone()
            } else {
                None
            },
            adjustment: false,
        };
        start_task(s, id, dir.to_path_buf(), delegated, runs, schedule_id);
    }
    Ok(())
}

fn spawn_task(
    s: Arc<AppState>,
    id: Uuid,
    dir: PathBuf,
    task: Task,
    rx: oneshot::Receiver<()>,
    input: mpsc::Receiver<()>,
) {
    tokio::spawn(async move {
        let Task {
            mut routes,
            id: task_id,
            reply,
            history_before,
            target,
            launcher,
            text,
            dictated,
            instructions,
            learn_preferences,
            mut update,
            adjustment,
        } = task;
        let key = (id, RunId::for_reply(task_id, reply));
        let preferences = if learn_preferences {
            match s.store.intent_history(id, task_id, history_before) {
                Ok(turns) => intent::patterns(&turns),
                Err(e) => {
                    tracing::warn!("Could not load Assumed Intent choices: {e}");
                    intent::Choices::default()
                }
            }
        } else {
            intent::Choices::default()
        };
        let mut next = Some((reply, None, rx, input));
        while let Some((mut message, check_prompt, rx, updates)) = next.take() {
            let mut is_check = check_prompt.is_some();
            let mut offset = 0;
            let mut preview_buf = String::new();
            let mut summary = String::new();
            let mut activity_history = cli::ActivityHistory::default();
            let mut reply_buf = String::new();
            let mut has_ace_ui = false;
            let mut ui_tail = String::new();
            let mut prompt = String::new();
            let mut latest_adjustment = None;
            let handoff = task_id
                .is_none()
                .then(|| format!("[[ACE_DELEGATE_{}]]", Uuid::new_v4().simple()));
            let mut prefix = String::new();
            let result = async {
                anyhow::ensure!(
                    installed(&s, &target).is_ok_and(|now| now == launcher),
                    "Agent changed or became unavailable. Check the selection and retry."
                );
                prompt = if let Some(check) = check_prompt {
                    check
                } else {
                    let history = s.store.context_before(id,task_id,history_before)? + &preferences.summary();
                    let message = if adjustment {
                        format!("This adjusts your interrupted task. Continue its original goal with the change below. Check the current state first and avoid repeating completed actions.\n\n{text}")
                    } else {
                        text.clone()
                    };
                    let base = match &handoff {
                        Some(marker) => {
                            let subjects = routes.active.iter().map(|r| r.2.as_str()).collect::<Vec<_>>();
                            cli::main_prompt(&history, &message, dictated, marker, &subjects, routes.capacity)
                        },
                        None => cli::task_prompt(&history, &message, dictated),
                    };
                    base + &instructions
                };
                if !is_check && let Some(p) = &update {
                    prompt.push_str(&p.instructions);
                }
                let state = s.clone();
                cli::run(
                    cli::Session {
                        port: s.port,
                        update_ticket: update.as_ref().map(|p| p.ticket),
                        permissions: s.permissions.clone(),
                        source: cli::permissions::Source::Chat {
                            chat_id: id, task_id, message_id: message,
                            title: find(&s, id).map(|c| c.title).unwrap_or_default(),
                        },
                        context: id,
                        task: task_id,
                        updates,
                        take_update: Box::new(move || {
                            state.chat_runs.lock().get_mut(&key)
                                .ok_or_else(|| anyhow::anyhow!("Task stopped"))?
                                .take_update()
                        }),
                    },
                    &target,
                    launcher.as_ref(),
                    &dir,
                    &prompt,
                    rx,
                    |event| {
                        let mut runs = s.chat_runs.lock();
                        let run = runs
                            .get_mut(&key)
                            .ok_or_else(|| anyhow::anyhow!("Task stopped"))?;
                        let mut response = None;
                        let text = match event {
                            cli::Output::Response(separator) => {
                                if task_id.is_some() && run.message == message && offset > 0 {
                                    let snapshot = activity_history.response(offset);
                                    s.store.set_task_progress(message, &snapshot)?;
                                    response = Some(snapshot);
                                }
                                separator
                            }
                            cli::Output::Summary(part) => {
                                // Snapshot per reply so reconnects and late events are idempotent.
                                if task_id.is_some() && run.message == message && summary.len() < 8192 {
                                    if !summary.is_empty() {
                                        summary.push_str("\n\n");
                                    }
                                    let take = part.floor_char_boundary(part.len().min(8192usize.saturating_sub(summary.len())));
                                    summary.push_str(&part[..take]);
                                    s.store.set_reasoning_summary(message, &summary)?;
                                    let _ = s.events.send(ServerEvent::ChatSummary {
                                        chat_id: id,
                                        message_id: message,
                                        summary: summary.clone(),
                                    });
                                }
                                return Ok(());
                            }
                            cli::Output::Activity(event) => {
                                if run.message == message {
                                    let activity = event.step.activity;
                                    let progress = if task_id.is_some() {
                                        let snapshot = activity_history.record_at(event, offset, summary.encode_utf16().count());
                                        s.store.set_task_progress(message, &snapshot)?;
                                        Some(snapshot)
                                    } else {
                                        None
                                    };
                                    run.activity = Some(activity);
                                    let _ = s.events.send(ServerEvent::ChatActivity {
                                        chat_id: id,
                                        message_id: message,
                                        activity,
                                        progress,
                                    });
                                }
                                return Ok(());
                            }
                            cli::Output::Adjusted => {
                                let adjusted = run
                                    .in_flight
                                    .take()
                                    .ok_or_else(|| anyhow::anyhow!("Missing adjustment"))?;
                                message = adjusted.reply;
                                latest_adjustment = Some(adjusted);
                                update = None;
                                is_check = false;
                                offset = 0;
                                preview_buf.clear();
                                summary.clear();
                                activity_history = cli::ActivityHistory::default();
                                reply_buf.clear();
                                has_ace_ui = false;
                                ui_tail.clear();
                                return Ok(());
                            }
                            cli::Output::Text(text) => text,
                        };
                        // Output emitted before a steering acknowledgement belongs
                        // to the old pass, which is already sealed in history.
                        if run.message != message {
                            return Ok(());
                        }
                        // Providers can stream the routing signal in several chunks. Hold only
                        // a possible first token and stream normal replies immediately.
                        let text = if let Some(marker) = &handoff && offset == 0 {
                            prefix.push_str(text);
                            if prefix.trim_start().starts_with(marker) {
                                anyhow::ensure!(prefix.len() <= 4096, "Routing response too long");
                                return Ok(());
                            }
                            if prefix.len() <= marker.len() + 64 && marker.starts_with(prefix.trim()) {
                                return Ok(());
                            }
                            prefix.as_str()
                        } else {
                            text
                        };
                        s.store.append_reply(message, text)?;
                        drop(runs);
                        if !has_ace_ui {
                            ui_tail.push_str(text);
                            if ui_tail.contains("```ace-ui") || ui_tail.contains("```ace-loop") {
                                has_ace_ui = true;
                                ui_tail.clear();
                            } else if ui_tail.len() > 24 {
                                let start = ui_tail.ceil_char_boundary(ui_tail.len() - 24);
                                ui_tail.drain(..start);
                            }
                        }
                        if preview_buf.len() < 1024 {
                            let take =
                                text.floor_char_boundary(text.len().min(1024 - preview_buf.len()));
                            preview_buf.push_str(&text[..take]);
                        }
                        if !is_check && reply_buf.len() < 32_768 {
                            let take =
                                text.floor_char_boundary(text.len().min(32_768 - reply_buf.len()));
                            reply_buf.push_str(&text[..take]);
                        }
                        // Bound the broadcast ring even for a single large CLI response.
                        // Offsets count UTF-16 units so a browser can skip duplicate chunks.
                        let mut remaining = text;
                        while !remaining.is_empty() {
                            let end = remaining.floor_char_boundary(remaining.len().min(8192));
                            let (chunk, rest) = remaining.split_at(end);
                            let _ = s.events.send(ServerEvent::ChatDelta {
                                chat_id: id,
                                message_id: message,
                                offset,
                                text: chunk.into(),
                                progress: response.take(),
                            });
                            offset += chunk.encode_utf16().count();
                            remaining = rest;
                        }
                        Ok(())
                    },
                )
                .await
            }
            .await;
            let (mut status, mut error) = match result {
                Ok(status) => (status, None),
                Err(e) => (ReplyStatus::Failed, Some(e.to_string())),
            };
            let mut runs = s.chat_runs.lock();
            let Some(run) = runs.get_mut(&key) else {
                return;
            };
            if let Some(marker) = handoff
                && offset == 0
                && !prefix.is_empty()
                && status == ReplyStatus::Completed
                && run.cancel.is_some()
            {
                if let Some(plan) = prefix.trim().strip_prefix(&marker) {
                    let task = Task {
                        routes: std::mem::take(&mut routes),
                        id: None,
                        reply: message,
                        history_before,
                        target: target.clone(),
                        launcher: launcher.clone(),
                        text: text.clone(),
                        dictated,
                        instructions: instructions.clone(),
                        learn_preferences,
                        update: update.clone(),
                        adjustment: false,
                    };
                    match route_reply(&s, id, &dir, task, plan.trim(), &mut runs) {
                        Ok(()) => {
                            if let Ok(chat) = find(&s, id) {
                                announce(&s, &chat);
                            }
                            return;
                        }
                        Err(e) => {
                            status = ReplyStatus::Failed;
                            error = Some(e.to_string());
                        }
                    }
                } else if !prefix.trim().is_empty()
                    && s.store.append_reply(message, &prefix).is_ok()
                {
                    offset = prefix.encode_utf16().count();
                    preview_buf = prefix;
                }
            }
            let Some(run) = runs.get_mut(&key) else {
                return;
            };
            if let Some(replacement) = run.unacknowledged() {
                // A one-shot CLI has been cancelled and reaped, or a native
                // turn ended before it could acknowledge the new input.
                if run.cancel.is_some()
                    && (!cli::supports_steering(&target) || status == ReplyStatus::Completed)
                {
                    let schedule_id = run.schedule_id;
                    start_task(&s, id, dir, replacement, &mut runs, schedule_id);
                    return;
                }
                message = replacement.reply;
                is_check = false;
                status = ReplyStatus::Failed;
                error = Some(error.unwrap_or_else(|| {
                    "The agent stopped before accepting this adjustment.".into()
                }));
            }
            if run.cancel.is_none() {
                status = ReplyStatus::Stopped;
                error = None;
            }
            let request = latest_adjustment
                .as_ref()
                .map_or(text.as_str(), |t| t.text.as_str());
            if !is_check
                && status == ReplyStatus::Completed
                && !has_ace_ui
                && reply_buf.len() < 32_768
                && missing_install_offer(request, &reply_buf)
            {
                let offer = preferences.install_offer(request);
                if s.store.append_reply(message, &offer).is_ok() {
                    reply_buf.push_str(&offer);
                    has_ace_ui = true;
                }
            }
            let current_chat = find(&s, id).ok();
            let mut armed_clarification: Option<(u16, PendingClarification)> = None;
            if !is_check
                && status == ReplyStatus::Completed
                && offset > 0
                && let Some(ref ch) = current_chat
                && reply_buf.len() < 32_768
                && ch.target == target
                && ch.pending_clarification.is_none()
                && let Some(ref ai) = ch.assumed_intent
                && ai.enabled
                && let Some(pending) = extract_pending_clarification(
                    &reply_buf,
                    message,
                    ai.timeout_minutes,
                    Utc::now(),
                )
                && s.store
                    .set_pending_clarification(id, Some(&pending))
                    .is_ok()
            {
                armed_clarification = Some((ai.timeout_minutes, pending));
            }
            let approval_question =
                !is_check && reply_buf.contains('?') && needs_approval(&reply_buf, &[]);
            if !is_check
                && task_id.is_some()
                && status == ReplyStatus::Completed
                && offset > 0
                && !has_ace_ui
                && !approval_question
                && armed_clarification.is_none()
                && current_chat.as_ref().is_some_and(|c| c.completion_check)
                && installed(&s, &target).is_ok_and(|now| now == launcher)
            {
                match s.store.begin_completion_check(message) {
                    Ok((check, tail)) => {
                        let (tx, rx) = oneshot::channel();
                        run.cancel = Some(tx);
                        run.checking = true;
                        run.message = check;
                        run.activity = None;
                        let (send, input) = mpsc::channel(1);
                        run.updates = send;
                        if let Some(latest) = latest_adjustment {
                            prompt = cli::task_prompt(
                                &s.store
                                    .context_before(id, task_id, latest.history_before)
                                    .unwrap_or_default(),
                                &latest.text,
                                latest.dictated,
                            ) + &latest.instructions;
                        }
                        let followup = format!(
                            "{prompt}\n\nPrevious response (possibly truncated):\n{tail}\n\nACE completion check: Are you finished with the current user request? Inspect the existing work. If it is incomplete, continue the remaining authorized work now and verify it. Do not repeat completed actions or broaden the request. If you need permission, input, or credentials, stop and explain what is needed. If already finished, do no more work. Give a brief summary of the outcome, verification and any outstanding work. Respect the user's requested output format."
                        );
                        next = Some((check, Some(followup), rx, input));
                    }
                    Err(e) => tracing::error!("Cannot schedule completion check: {e}"),
                }
            }
            let turn_done = next.is_none();
            if turn_done {
                if status == ReplyStatus::Completed && offset == 0 {
                    status = ReplyStatus::Failed;
                    error =
                        Some("Agent exited without an answer. Check its login and model.".into());
                }
                if let Err(e) = s.store.finish_reply(message, status, error.as_deref()) {
                    tracing::error!("Cannot finish turn: {e}");
                }
                if runs
                    .remove(&key)
                    .is_some_and(|run| run.schedule_id.is_some())
                {
                    schedules::changed(&s);
                    let _ = s.events.send(ServerEvent::ChatCatalogChanged);
                }
            }
            let chat = find(&s, id).ok();
            let title = chat
                .as_ref()
                .map(|c| c.title.trim().to_string())
                .filter(|t| !t.is_empty());
            let summary = if let Some((mins, ref pending)) = armed_clarification {
                Some(format!(
                    "Input needed (auto-proceeding in {mins}m): {}",
                    pending.summary
                ))
            } else if turn_done {
                clean_notification_summary(&preview_buf, error.as_deref(), status)
            } else {
                None
            };
            let _ = s.events.send(ServerEvent::ChatFinished {
                chat_id: id,
                message_id: message,
                status,
                is_check,
                turn_done,
                title: title.clone(),
                summary: summary.clone(),
            });
            if let Some(ref chat) = chat {
                announce(&s, chat);
            }
            drop(runs);
            if turn_done && status != ReplyStatus::Stopped {
                notify_desktop_completion(
                    id,
                    title.as_deref(),
                    summary.as_deref(),
                    status,
                    is_check,
                );
            }
        }
    });
}

fn clean_notification_summary(
    raw: &str,
    error: Option<&str>,
    status: ReplyStatus,
) -> Option<String> {
    if status == ReplyStatus::Failed {
        return Some(truncate_chars(
            error.unwrap_or("Turn failed — inspect the chat for details."),
            160,
        ));
    }
    let reply = ace_core::store::concise_reply(raw);
    let first_line = reply
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))?;
    let stripped = strip_markdown_inline(first_line);
    let clean = stripped.trim();
    if clean.is_empty() {
        return None;
    }
    Some(truncate_chars(clean, 160))
}

fn strip_markdown_inline(line: &str) -> String {
    let trimmed = line.trim_start_matches(['#', '>', '-', '*', ' ']);
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '*' | '_' | '`' | '~') {
            continue;
        }
        // Convert [label](url) -> label
        if c == '[' {
            let mut label = String::new();
            let mut closed = false;
            for n in chars.by_ref() {
                if n == ']' {
                    closed = true;
                    break;
                }
                label.push(n);
            }
            out.push_str(&label);
            if closed && chars.peek() == Some(&'(') {
                chars.next();
                for n in chars.by_ref() {
                    if n == ')' {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (count, ch) in s.chars().enumerate() {
        if count >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn notify_desktop_completion(
    chat_id: Uuid,
    title: Option<&str>,
    summary: Option<&str>,
    status: ReplyStatus,
    is_check: bool,
) {
    if cfg!(test) || std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_some() {
        return;
    }
    let prefix = if status == ReplyStatus::Failed {
        "ACE · Turn failed"
    } else if is_check {
        "ACE · Verified"
    } else {
        "ACE · Reply ready"
    };
    let heading = match title {
        Some(t) => format!("{prefix} · {}", truncate_chars(t, 48)),
        None => prefix.to_string(),
    };
    let body = summary
        .map(str::to_string)
        .unwrap_or_else(|| "Completion action finished.".to_string());
    let urgent = status == ReplyStatus::Failed;
    send_desktop_notification(chat_id, heading, body, urgent);
}

fn notify_desktop_reminder(chat_id: Uuid, title: Option<&str>, summary: &str, minutes_left: u16) {
    if std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_some() {
        return;
    }
    let prefix = format!("ACE · Auto-proceeding in {minutes_left}m");
    let heading = match title {
        Some(t) => format!("{prefix} · {}", truncate_chars(t, 42)),
        None => prefix,
    };
    let body = format!(
        "Recommended: {} — open ACE to reply or cancel.",
        truncate_chars(summary, 110)
    );
    send_desktop_notification(chat_id, heading, body, false);
}

fn send_desktop_notification(chat_id: Uuid, heading: String, body: String, urgent: bool) {
    std::thread::spawn(move || {
        #[cfg(target_os = "linux")]
        {
            let mut cmd = std::process::Command::new("notify-send");
            cmd.arg("--app-name=ACE")
                .arg("--urgency")
                .arg(if urgent { "critical" } else { "normal" })
                .arg(format!(
                    "--hint=string:x-canonical-private-synchronous:ace-turn-{chat_id}"
                ));
            if let Some(icon) = crate::static_ui::cached_icon_path() {
                cmd.arg("--icon").arg(icon);
            }
            cmd.arg("--").arg(&heading).arg(&body);
            let _ = cmd
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        #[cfg(target_os = "macos")]
        {
            let esc = |v: &str| v.replace('\\', "\\\\").replace('"', "\\\"");
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                esc(&body),
                esc(&heading)
            );
            let _ = std::process::Command::new("osascript")
                .args(["-e", &script])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (chat_id, heading, body, urgent);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    mod tasks {
        use super::*;
        use std::time::Duration;

        struct Fixture {
            state: Arc<AppState>,
            chat: Chat,
            dir: PathBuf,
        }

        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        impl Fixture {
            async fn new() -> Self {
                let dir = std::env::temp_dir().join(format!("ace-tasks-{}", Uuid::new_v4()));
                std::fs::create_dir(&dir).unwrap();
                let state =
                    AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None)
                        .unwrap();
                // The fixture receives the entire prompt as a single positional argument.
                let script = r#"case "$1" in
                    *"Use the usual format"*)
                        case "$1" in
                            *"private choice prompt"*) echo "leaked old prompt" ;;
                            *"[ACE previous choices"*"Compact"*"Use the usual format"*"previous behaviour"*)
                                case "$1" in
                                    *"main ACE chat"*) printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                                    *"ACE task subagent"*) echo "compact report" ;;
                                esac ;;
                            *) echo "no preference" ;;
                        esac ;;
                    *"Installed on my fold?"*) echo "No. Your Fold has v2.19.0. The changes haven't been installed yet." ;;
                    *"main ACE chat"*"Sort contacts. Audit logs."*)
                        printf '%s' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p'
                        echo '{"split_before":["Audit logs."]}' ;;
                    *"ACE task subagent"*"ACE parallel work"*"ACE completion check:"*) echo checked ;;
                    *"ACE task subagent"*"Sort contacts."*"ACE parallel work"*) echo sorted ;;
                    *"ACE task subagent"*"Audit logs."*"ACE parallel work"*) echo audited ;;
                    *"Why did this fail?"*)
                        case "$1" in
                            *"repair and verification"*"diagnosis only"*"timeout cannot grant permission"*) ;;
                            *) echo diagnosis; exit ;;
                        esac
                        case "$1" in
                            *"ACE completion check:"*) echo verified ;;
                            *"main ACE chat"*) printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                            *"ACE task subagent"*) echo repaired ;;
                        esac ;;
                    *"ACE completion check:"*) echo verified; sleep 20 ;;
                    *"main ACE chat"*"90 seconds"*"what is this?") test -z "$ACE_TASK_ID" && echo "inline answer" ;;
                    *"main ACE chat"*"90 seconds"*"Fix the typo")
                        test -z "$ACE_TASK_ID" && echo fixed >> edits && echo "typo fixed" ;;
                    *"main ACE chat"*"90 seconds"*"Why do the integration tests hang?")
                        test -z "$ACE_TASK_ID" || exit 1
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                    *"ACE task subagent"*"inline answer"*"Why do the integration tests hang?") echo "delegated-$ACE_TASK_ID" ;;
                    *"ACE task subagent"*"[ACE dictation]"*spoken) echo "heard-$ACE_TASK_ID" ;;
                    *"ACE task subagent"*resume) echo "resumed-$ACE_TASK_ID" ;;
                    *response-one*where) pwd ;;
                    *first) echo response-one ;;
                    *response-one*second) echo response-two ;;
                    *response-two*third) echo response-three ;;
                    *hold*"progress"*instead) echo "adjusted-$ACE_TASK_ID" ;;
                    *hold) echo progress; sleep 20 ;;
                    *) exit 1 ;;
                esac"#;
                let launcher = serde_json::from_value(json!({
                    "provider": "custom", "label": "Fixture", "command": ["/bin/sh", "-c", script, "fixture"]
                })).unwrap();
                state.launchers.lock().insert("fixture".into(), launcher);
                let req = serde_json::from_value(json!({
                    "workspace_id":state.scratch_id, "provider":"custom", "launcher":"fixture"
                }))
                .unwrap();
                let chat = create(State(state.clone()), Json(req)).await.unwrap().0;
                Self { state, chat, dir }
            }

            fn submit(&self, text: &str, key: Uuid) -> Result<Value, Error> {
                dispatch_turn(
                    self.state.clone(),
                    self.chat.id,
                    Send {
                        workspace_id: None,
                        target: self.chat.target.clone(),
                        request_id: key,
                        text: text.into(),
                        dictated: false,
                        task_id: None,
                        new_task: false,
                        replace_message_id: None,
                    },
                )
            }

            async fn stop(&self, message_id: i64, queued_only: bool) -> Result<StatusCode, Error> {
                stop(
                    State(self.state.clone()),
                    Path(self.chat.id),
                    Json(Stop {
                        message_id,
                        queued_only,
                        active_only: false,
                    }),
                )
                .await
            }

            async fn move_to(&self, dest: MoveDestination) -> Result<Chat, StatusCode> {
                let response =
                    move_scratch(State(self.state.clone()), Path(self.chat.id), Json(dest))
                        .await
                        .map_err(|e| e.0)?;
                Ok(serde_json::from_value(response.0["chat"].clone()).unwrap())
            }

            async fn wait_for(&self, check: impl Fn(&[ChatMessage]) -> bool) -> Vec<ChatMessage> {
                let mut events = self.state.events.subscribe();
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let history = self.state.store.messages(self.chat.id, None).unwrap();
                        if check(&history) {
                            return history;
                        }
                        events.recv().await.unwrap();
                    }
                })
                .await
                .unwrap()
            }
        }

        #[tokio::test]
        async fn heartbeat_uses_existing_main_chat_and_stops_at_its_limit() {
            let f = Fixture::new().await;
            f.submit("first", Uuid::new_v4()).unwrap();
            f.wait_for(|h| h.len() == 2 && h[1].status == ReplyStatus::Completed)
                .await;
            let job: ace_core::store::Schedule = serde_json::from_value(json!({
                "id":Uuid::new_v4(), "kind":"heartbeat", "revision":1, "chat_id":f.chat.id,
                "workspace_id":f.state.scratch_id, "target":f.chat.target, "name":"Check in",
                "prompt":"second", "cron":"*/5 * * * *", "timezone":"Europe/London",
                "next_run":Utc::now(), "paused":false, "max_runs":1, "request_id":Uuid::new_v4()
            }))
            .unwrap();
            f.state.store.create_schedule(&job, None).unwrap();
            schedules::tick(&f.state).await;
            let h = f
                .wait_for(|h| h.len() == 4 && h[3].status == ReplyStatus::Completed)
                .await;
            assert_eq!(h[3].text.trim(), "response-two");
            assert!(h[3].task_id.is_none());
            assert!(
                f.state
                    .store
                    .schedule(job.id)
                    .unwrap()
                    .unwrap()
                    .next_run
                    .is_none()
            );
            schedules::tick(&f.state).await;
            let logs = f.state.store.schedule_runs(job.id).unwrap();
            assert_eq!(logs.len(), 1);
            assert!(!logs[0].manual && !logs[0].archived);
            assert_eq!(logs[0].chat_id, f.chat.id);
        }

        #[tokio::test]
        async fn rename_changes_only_the_title_and_rejects_stale_edits() {
            let f = Fixture::new().await;
            let change = |title: &str| {
                rename(
                    State(f.state.clone()),
                    Path(f.chat.id),
                    Json(Rename {
                        title: title.into(),
                        expected_title: Some(String::new()),
                    }),
                )
            };
            for invalid in ["  ", "two\nlines", "a\0b", &"a".repeat(101)] {
                assert_eq!(
                    change(invalid).await.unwrap_err().0,
                    StatusCode::BAD_REQUEST
                );
            }
            let mut events = f.state.events.subscribe();
            let mut expected = json!(f.chat);
            expected["title"] = json!("🌿".repeat(100));
            assert_eq!(
                json!(change(&format!(" {} ", "🌿".repeat(100))).await.unwrap().0),
                expected
            );
            let ServerEvent::ChatUpdated(chat) = events.try_recv().unwrap() else {
                panic!("missing rename event")
            };
            assert_eq!(json!(chat), expected);
            assert_eq!(change("stale").await.unwrap_err().0, StatusCode::CONFLICT);
            assert_eq!(json!(find(&f.state, f.chat.id).unwrap()), expected);
        }

        #[tokio::test]
        async fn scratch_move_preserves_history_and_runs_followups_in_the_worktree() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            let checkout = f.dir.join("checkout");
            std::fs::create_dir(&checkout).unwrap();
            let checkout = checkout.canonicalize().unwrap();
            let w = db
                .register_workspace(
                    checkout.to_str().unwrap(),
                    &f.state.default_workspace,
                    "Project",
                    Some("feature"),
                )
                .unwrap();
            db.set_completion_check(f.chat.id, false).unwrap();
            let first = f.submit("new task first", Uuid::new_v4()).unwrap();
            let task = serde_json::from_value(first["task_id"].clone()).unwrap();
            let history = f.wait_for(|h| h[1].status == ReplyStatus::Completed).await;
            let moved = f.move_to(MoveDestination::WorkspaceId(w.id)).await.unwrap();
            assert_eq!(moved.id, f.chat.id);
            assert_eq!(moved.title, "new task first");
            assert_eq!(moved.target, f.chat.target);
            assert!(!moved.completion_check);
            assert_eq!(moved.workspace_path, w.root);
            assert_eq!(moved.worktree_path.as_deref(), Some(w.path.as_str()));
            assert!(db.chats(0, Some(f.state.scratch_id)).unwrap().is_empty());
            assert_eq!(db.chats(0, Some(w.id)).unwrap()[0].id, moved.id);
            assert_eq!(json!(db.messages(moved.id, None).unwrap()), json!(history));
            assert_eq!(
                f.move_to(MoveDestination::WorkspaceId(w.id))
                    .await
                    .unwrap_err(),
                StatusCode::CONFLICT
            );

            let resume = |workspace_id| {
                dispatch_turn(
                    f.state.clone(),
                    moved.id,
                    Send {
                        workspace_id: Some(workspace_id),
                        target: moved.target.clone(),
                        text: "where".into(),
                        request_id: Uuid::new_v4(),
                        dictated: false,
                        task_id: Some(task),
                        new_task: false,
                        replace_message_id: None,
                    },
                )
            };
            assert_eq!(
                resume(f.state.scratch_id).unwrap_err().0,
                StatusCode::CONFLICT
            );
            assert_eq!(resume(w.id).unwrap()["task_id"], first["task_id"]);
            let h = f
                .wait_for(|h| {
                    h.len() == 4
                        && h[1].status == ReplyStatus::Completed
                        && h[3].status == ReplyStatus::Completed
                })
                .await;
            assert_eq!(h[3].text.trim(), w.path);
        }

        #[tokio::test]
        async fn scratch_move_rejects_busy_chats_and_invalid_destinations() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            let dest = |name: &str| MoveDestination::NewWorkspace {
                workspace_path: f.state.default_workspace.clone(),
                name: name.into(),
                create_folder: true,
            };
            for name in ["", ".", "..", "../elsewhere", "/absolute", "scratch"] {
                assert_eq!(
                    f.move_to(dest(name)).await.unwrap_err(),
                    StatusCode::BAD_REQUEST
                );
            }
            let mut w = db
                .register_workspace(
                    &f.state.default_workspace,
                    &f.state.default_workspace,
                    "",
                    None,
                )
                .unwrap();
            w.archived = true;
            db.update_workspace(&w).unwrap();
            for id in [w.id, f.state.scratch_id] {
                assert_eq!(
                    f.move_to(MoveDestination::WorkspaceId(id))
                        .await
                        .unwrap_err(),
                    StatusCode::BAD_REQUEST
                );
            }
            assert_eq!(
                f.move_to(MoveDestination::WorkspaceId(-1))
                    .await
                    .unwrap_err(),
                StatusCode::NOT_FOUND
            );
            let id = f.submit("new task hold", Uuid::new_v4()).unwrap()["message_id"]
                .as_i64()
                .unwrap();
            let other = f.submit("new task hold", Uuid::new_v4()).unwrap()["message_id"]
                .as_i64()
                .unwrap();
            assert_eq!(
                f.move_to(dest("idea")).await.unwrap_err(),
                StatusCode::CONFLICT
            );
            assert!(!f.dir.join("idea").exists());
            f.stop(id, false).await.unwrap();
            f.wait_for(|h| h[1].status == ReplyStatus::Stopped).await;
            assert_eq!(
                f.move_to(dest("idea")).await.unwrap_err(),
                StatusCode::CONFLICT
            );
            f.stop(other, false).await.unwrap();
            f.wait_for(|h| {
                h.iter()
                    .all(|m| matches!(m.status, ReplyStatus::Completed | ReplyStatus::Stopped))
            })
            .await;
            assert_eq!(db.workspaces().unwrap().len(), 2);
            let moved = f.move_to(dest("idea")).await.unwrap();
            assert_eq!(
                moved.workspace_path,
                f.dir.join("idea").canonicalize().unwrap().to_str().unwrap()
            );
            assert!(moved.worktree_path.is_none());
            assert_eq!(db.workspaces().unwrap().len(), 3);
        }

        #[tokio::test]
        async fn pending_answer_cannot_cross_the_scratch_boundary() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            let id = f.chat.id;
            let folder = f.dir.join("unregistered");
            std::fs::create_dir(&folder).unwrap();
            let destination = || MoveDestination::NewWorkspace {
                workspace_path: folder.display().to_string(),
                name: "Prototype".into(),
                create_folder: false,
            };
            let settings = AssumedIntentConfig {
                enabled: true,
                timeout_minutes: 15,
            };
            db.set_assumed_intent(id, &settings).unwrap();
            db.set_pending_clarification(
                id,
                Some(&PendingClarification {
                    message_id: 1,
                    recommended_answer: "Proceed".into(),
                    summary: "Choose an option".into(),
                    proceed_at: Utc::now(),
                }),
            )
            .unwrap();
            assert_eq!(
                f.move_to(destination()).await.unwrap_err(),
                StatusCode::CONFLICT
            );
            assert!(find(&f.state, id).unwrap().pending_clarification.is_some());
            assert_eq!(db.workspaces().unwrap().len(), 2);
            db.set_pending_clarification(id, None).unwrap();
            let moved = f.move_to(destination()).await.unwrap();
            assert_eq!(moved.assumed_intent, Some(settings));
            assert_eq!(
                moved.workspace_path,
                folder.canonicalize().unwrap().to_str().unwrap()
            );
        }

        #[tokio::test]
        async fn quick_command_stays_inline_while_another_main_reply_runs() {
            let f = Fixture::new().await;
            let first = f.submit("hold", Uuid::new_v4()).unwrap();
            assert!(first.get("task_id").is_none());
            let key = Uuid::new_v4();
            let quick = f.submit("Fix the typo", key).unwrap();
            assert!(quick.get("task_id").is_none());
            assert_eq!(f.submit("Fix the typo", key).unwrap(), quick);
            let h = f.wait_for(|h| h[3].status == ReplyStatus::Completed).await;
            assert_eq!(h.len(), 4);
            assert!(h.iter().all(|m| m.task_id.is_none()));
            assert_eq!(h[1].status, ReplyStatus::Running);
            assert_eq!(h[3].text.trim(), "typo fixed");
            let edits = PathBuf::from(&f.chat.workspace_path).join("edits");
            assert_eq!(std::fs::read_to_string(edits).unwrap(), "fixed\n");
            f.stop(h[1].id, false).await.unwrap();
            f.wait_for(|h| h[1].status == ReplyStatus::Stopped).await;
            assert!(f.state.chat_runs.lock().is_empty());
        }

        #[tokio::test]
        async fn assumed_intent_covers_diagnosis_through_repair_and_check_only_when_enabled() {
            let f = Fixture::new().await;
            let question = "Why did this fail?";
            f.submit(question, Uuid::new_v4()).unwrap();
            let h = f.wait_for(|h| h[1].status == ReplyStatus::Completed).await;
            assert_eq!(h[1].text.trim(), "diagnosis");
            assert!(h[1].task_id.is_none());
            f.state
                .store
                .set_assumed_intent(
                    f.chat.id,
                    &AssumedIntentConfig {
                        enabled: true,
                        timeout_minutes: 15,
                    },
                )
                .unwrap();
            f.submit(question, Uuid::new_v4()).unwrap();
            let h = f
                .wait_for(|h| h.len() == 5 && h[4].status == ReplyStatus::Completed)
                .await;
            assert!(h[3].task_id.is_some());
            assert_eq!(h[3].text.trim(), "repaired");
            assert_eq!(h[4].text.trim(), "verified");
            assert!(
                find(&f.state, f.chat.id)
                    .unwrap()
                    .pending_clarification
                    .is_none()
            );
        }

        #[tokio::test]
        async fn older_choices_reach_router_and_worker_only_when_enabled() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            db.set_completion_check(f.chat.id, false).unwrap();
            let seed = |request: &str, answer: &str| {
                let id = db
                    .start_turn(f.chat.id, &f.chat.target, Uuid::new_v4(), request)
                    .unwrap();
                db.append_reply(id, answer).unwrap();
                db.finish_reply(id, ReplyStatus::Completed, None).unwrap();
            };
            for _ in 0..2 {
                seed(
                    "Report",
                    r#"```ace-ui
{"kind":"card","title":"Report style","actions":[{"label":"Compact","prompt":"private choice prompt"}]}
```"#,
                );
                seed("private choice prompt", "Done");
            }
            for _ in 0..13 {
                seed("other", "OK");
            }
            assert!(!db.context(f.chat.id).unwrap().contains("Compact"));
            for enabled in [true, false] {
                db.set_assumed_intent(
                    f.chat.id,
                    &AssumedIntentConfig {
                        enabled,
                        timeout_minutes: 15,
                    },
                )
                .unwrap();
                let reply = f.submit("Use the usual format", Uuid::new_v4()).unwrap();
                let h = f
                    .wait_for(|h| {
                        h.last().is_some_and(|m| {
                            m.id == reply["message_id"] && m.status == ReplyStatus::Completed
                        })
                    })
                    .await;
                let result = h.last().unwrap();
                assert_eq!(result.task_id.is_some(), enabled);
                assert_eq!(
                    result.text.trim(),
                    if enabled {
                        "compact report"
                    } else {
                        "no preference"
                    }
                );
            }
        }

        #[tokio::test]
        async fn install_offer_needs_an_explicit_reply_with_either_intent_setting() {
            let f = Fixture::new().await;
            for request in [
                "Install the latest build on my phone",
                "Install the update on my Fold",
            ] {
                let db = &f.state.store;
                let id = db
                    .start_turn(f.chat.id, &f.chat.target, Uuid::new_v4(), request)
                    .unwrap();
                db.append_reply(id, "Done").unwrap();
                db.finish_reply(id, ReplyStatus::Completed, None).unwrap();
            }
            for enabled in [false, true] {
                f.state
                    .store
                    .set_assumed_intent(
                        f.chat.id,
                        &AssumedIntentConfig {
                            enabled,
                            timeout_minutes: 1,
                        },
                    )
                    .unwrap();
                let reply = f.submit("Installed on my fold?", Uuid::new_v4()).unwrap();
                let h = f
                    .wait_for(|h| {
                        h.last().is_some_and(|m| {
                            m.id == reply["message_id"] && m.status == ReplyStatus::Completed
                        })
                    })
                    .await;
                let answer = &h.last().unwrap().text;
                assert!(answer.starts_with("No."));
                let cards = extract_ace_ui_blocks(answer);
                assert_eq!(cards.len(), 1);
                assert_eq!(cards[0]["requires_approval"], true);
                assert_eq!(cards[0]["options"][0]["recommended"] == true, enabled);
                assert!(
                    find(&f.state, f.chat.id)
                        .unwrap()
                        .pending_clarification
                        .is_none()
                );
            }
        }

        #[tokio::test]
        async fn multiple_workers_share_one_request_and_keep_separate_checks_and_history() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            let key = Uuid::new_v4();
            let text = "Sort contacts. Audit logs.";
            let first = f.submit(text, key).unwrap();
            let h = f
                .wait_for(|h| h.len() == 5 && h.iter().all(|m| m.status == ReplyStatus::Completed))
                .await;
            assert_eq!(h[0].text, text);
            assert!(h[0].task_id.is_none());
            assert_eq!(h[1].id, first["message_id"]);
            assert_eq!(h[1].text.trim(), "sorted");
            assert_eq!(h[2].text.trim(), "audited");
            assert_ne!(h[1].task_id, h[2].task_id);
            assert!(h.iter().all(|m| m.request_id == key));
            for idx in [1, 2] {
                let task = h[idx].task_id.unwrap();
                let scope = h[idx].task_scope.as_ref().unwrap();
                let context = db.task_context(f.chat.id, Some(task)).unwrap();
                assert!(context.contains(scope) && context.contains("checked"));
                assert!(!context.contains(h[3 - idx].task_scope.as_ref().unwrap()));
                let visible = db.intent_history(f.chat.id, Some(task), i64::MAX).unwrap();
                assert_eq!(visible.len(), 1);
                assert_eq!(&visible[0].request, scope);
                assert!(h.iter().any(|m| m.role == "check"
                    && m.task_id == Some(task)
                    && m.task_scope == h[idx].task_scope));
            }
            let retry = f.submit(text, key).unwrap();
            assert_eq!(retry["message_id"], first["message_id"]);
            assert_eq!(retry["task_ids"], json!([h[1].task_id, h[2].task_id]));
            assert!(retry.get("task_id").is_none());
            assert_eq!(
                db.message_page(f.chat.id, None, Some(key)).unwrap().len(),
                5
            );
            assert_eq!(find(&f.state, f.chat.id).unwrap().active_subagents, 0);
        }

        #[tokio::test]
        async fn main_chat_answers_or_hands_off_the_original_message_once() {
            let f = Fixture::new().await;
            let work = f.submit("new task hold", Uuid::new_v4()).unwrap();
            let question = f.submit("what is this?", Uuid::new_v4()).unwrap();
            assert!(question.get("task_id").is_none());
            let h = f.wait_for(|h| h[3].status == ReplyStatus::Completed).await;
            assert_eq!(h.len(), 4);
            assert_eq!(h[3].text.trim(), "inline answer");
            assert!(h[2].task_id.is_none() && h[3].task_id.is_none());
            assert_eq!(h[1].status, ReplyStatus::Running);
            f.state
                .store
                .set_completion_check(f.chat.id, false)
                .unwrap();
            let key = Uuid::new_v4();
            let long_question = "Why do the integration tests hang?";
            let original = f.submit(long_question, key).unwrap();
            assert!(original.get("task_id").is_none());
            let h = f.wait_for(|h| h[5].status == ReplyStatus::Completed).await;
            assert_eq!(h.len(), 6);
            let worker = h[5].task_id.unwrap();
            assert_eq!(h[4].task_id, Some(worker));
            assert_eq!(h[5].id, original["message_id"]);
            assert_eq!(h[5].text.trim(), format!("delegated-{worker}"));
            assert_eq!(
                f.submit(long_question, key).unwrap()["task_id"],
                json!(worker)
            );
            assert_eq!(f.state.store.messages(f.chat.id, None).unwrap().len(), 6);
            f.stop(work["message_id"].as_i64().unwrap(), false)
                .await
                .unwrap();
            f.wait_for(|h| h[1].status == ReplyStatus::Stopped).await;
        }

        #[tokio::test]
        async fn parent_assigns_fresh_workers_and_routes_scoped_followups() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            db.set_completion_check(f.chat.id, false).unwrap();
            let first = f.submit("new task first", Uuid::new_v4()).unwrap();
            let key = Uuid::new_v4();
            let spoken = send(State(f.state.clone()), axum::Extension(crate::pairing::Access(None)), Path(f.chat.id),
                Json(serde_json::from_value(json!({
                    "provider":"custom", "launcher":"fixture", "text":"spoken", "new_task":true, "dictated":true, "request_id":key
                })).unwrap())).await.unwrap().0;
            assert!(spoken.get("queued").is_none());
            let task: Uuid = serde_json::from_value(spoken["task_id"].clone()).unwrap();
            assert_ne!(first["task_id"], spoken["task_id"]);
            let h = f
                .wait_for(|h| {
                    h.len() == 4
                        && h[1].status == ReplyStatus::Completed
                        && h[3].status == ReplyStatus::Completed
                })
                .await;
            assert_eq!(h[2].text, "spoken");
            assert!(h[2].dictated && !h[3].dictated && !h[0].dictated);
            assert_eq!(h[3].task_id, Some(task));
            assert_eq!(h[3].text.trim(), format!("heard-{task}"));
            assert_eq!(
                f.submit("spoken", key).unwrap()["task_id"],
                spoken["task_id"]
            );
            let next = f.submit("new task first", Uuid::new_v4()).unwrap();
            f.wait_for(|h| h.len() == 6 && h[5].status == ReplyStatus::Completed)
                .await;
            let history = db.task_context(f.chat.id, Some(task)).unwrap();
            assert!(!history.contains("response-one"));
            assert!(history.contains("User (dictated): spoken"));
            assert_eq!(
                db.context(f.chat.id)
                    .unwrap()
                    .matches("response-one")
                    .count(),
                2
            );
            assert_ne!(next["task_id"], spoken["task_id"]);
            let resume = |id| {
                dispatch_turn(
                    f.state.clone(),
                    f.chat.id,
                    Send {
                        workspace_id: None,
                        target: f.chat.target.clone(),
                        text: "resume".into(),
                        request_id: Uuid::new_v4(),
                        dictated: false,
                        task_id: Some(id),
                        new_task: false,
                        replace_message_id: None,
                    },
                )
            };
            assert_eq!(
                resume(Uuid::new_v4()).unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(resume(task).unwrap()["task_id"], spoken["task_id"]);
            let h = f
                .wait_for(|h| h.len() == 8 && h[7].status == ReplyStatus::Completed)
                .await;
            assert_eq!(h[7].text.trim(), format!("resumed-{task}"));
            assert_eq!(h[6].task_id, Some(task));
            assert!(!h[6].dictated);
        }

        #[tokio::test]
        async fn stopping_a_single_worker_leaves_peers_running_and_rejects_stale_stops() {
            let f = Fixture::new().await;
            f.state
                .store
                .set_completion_check(f.chat.id, false)
                .unwrap();
            let active = f.submit("new task hold", Uuid::new_v4()).unwrap()["message_id"]
                .as_i64()
                .unwrap();
            f.submit("new task first", Uuid::new_v4()).unwrap();
            let stop_one = || {
                stop(
                    State(f.state.clone()),
                    Path(f.chat.id),
                    Json(Stop {
                        message_id: active,
                        active_only: true,
                        queued_only: false,
                    }),
                )
            };
            stop_one().await.unwrap();
            let h = f
                .wait_for(|h| {
                    h[1].status == ReplyStatus::Stopped && h[3].status == ReplyStatus::Completed
                })
                .await;
            assert_eq!(h[1].status, ReplyStatus::Stopped);
            assert_eq!(h[3].text.trim(), "response-one");
            assert_eq!(stop_one().await.unwrap_err().0, StatusCode::CONFLICT);
        }

        #[tokio::test]
        async fn a_sibling_finishes_while_the_first_agent_is_blocked() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            db.set_completion_check(f.chat.id, false).unwrap();
            let first = f.submit("new task hold", Uuid::new_v4()).unwrap()["message_id"]
                .as_i64()
                .unwrap();
            let key = Uuid::new_v4();
            let second = f.submit("new task first", key).unwrap();
            assert_eq!(
                second["message_id"],
                f.submit("new task first", key).unwrap()["message_id"]
            );
            let mut changed = f.chat.target.clone();
            changed.options.launcher = Some("other".into());
            db.set_chat_target(f.chat.id, &changed).unwrap();
            let h = f.wait_for(|h| h[3].status == ReplyStatus::Completed).await;
            assert_eq!(h.len(), 4);
            assert_eq!(h[1].status, ReplyStatus::Running);
            assert_eq!(h[3].text.trim(), "response-one");
            assert_eq!(h[3].target, f.chat.target);
            assert_eq!(find(&f.state, f.chat.id).unwrap().target, changed);
            assert_eq!(
                find(&f.state, f.chat.id).unwrap().active_message,
                Some(first)
            );
            f.stop(first, false).await.unwrap();
            f.wait_for(|h| h[1].status == ReplyStatus::Stopped).await;
        }

        #[tokio::test]
        async fn only_an_explicit_restart_can_replace_a_one_shot_worker() {
            let f = Fixture::new().await;
            f.state
                .store
                .set_completion_check(f.chat.id, false)
                .unwrap();
            let active = f.submit("new task hold", Uuid::new_v4()).unwrap();
            f.wait_for(|h| h[1].text.contains("progress")).await;
            let key = Uuid::new_v4();
            let err = f.submit("Use blue instead", key).unwrap_err();
            assert_eq!(err.1.0["replace_message_id"], active["message_id"]);
            assert_eq!(err.1.0["task_id"], active["task_id"]);
            assert_eq!(f.state.store.messages(f.chat.id, None).unwrap().len(), 2);
            let submit = |request_id: Uuid| {
                dispatch_turn(f.state.clone(),f.chat.id,serde_json::from_value(json!({
                "provider":"custom","launcher":"fixture","request_id":request_id,"text":"Use blue instead",
                "task_id":active["task_id"],"replace_message_id":active["message_id"]
            })).unwrap())
            };
            let sent = submit(key).unwrap();
            assert_eq!(sent["message_id"], submit(key).unwrap()["message_id"]);
            assert_eq!(sent["task_id"], active["task_id"]);
            assert_eq!(submit(Uuid::new_v4()).unwrap_err().0, StatusCode::CONFLICT);
            let h = f.wait_for(|h| h[3].status == ReplyStatus::Completed).await;
            assert_eq!(h[1].status, ReplyStatus::Adjusted);
            assert_eq!(
                h[3].text.trim(),
                format!("adjusted-{}", h[1].task_id.unwrap())
            );
        }

        #[tokio::test]
        async fn independent_checks_are_addressable_and_disable_together() {
            let f = Fixture::new().await;
            f.submit("new task first", Uuid::new_v4()).unwrap();
            f.submit("new task first", Uuid::new_v4()).unwrap();
            let h = f
                .wait_for(|h| {
                    h.iter()
                        .filter(|m| m.role == "check" && m.text.contains("verified"))
                        .count()
                        == 2
                })
                .await;
            let checks: Vec<_> = h.iter().filter(|m| m.role == "check").collect();
            assert_ne!(checks[0].task_id, checks[1].task_id);
            f.submit("new task hold", Uuid::new_v4()).unwrap();
            let _ = check_setting(
                State(f.state.clone()),
                Path(f.chat.id),
                Json(CheckSetting { enabled: false }),
            )
            .await
            .unwrap();
            let h = f
                .wait_for(|h| {
                    h.iter()
                        .filter(|m| m.status == ReplyStatus::Stopped)
                        .count()
                        == 2
                })
                .await;
            assert_eq!(h.last().unwrap().status, ReplyStatus::Running);
            f.stop(h.last().unwrap().id, false).await.unwrap();
            f.wait_for(|h| h.last().unwrap().status == ReplyStatus::Stopped)
                .await;
        }

        #[tokio::test]
        async fn bounded_parallel_work_and_ambiguous_adjustment() {
            let f = Fixture::new().await;
            for _ in 0..MAX_ACTIVE {
                f.submit("new task hold", Uuid::new_v4()).unwrap();
            }
            assert_eq!(f.state.telemetry().active_agents, MAX_ACTIVE);
            assert_eq!(
                f.submit("extra", Uuid::new_v4()).unwrap_err().0,
                StatusCode::TOO_MANY_REQUESTS
            );
            assert_eq!(
                f.submit("make it blue", Uuid::new_v4()).unwrap_err().1.0["choose_task"],
                true
            );
            let ids = find(&f.state, f.chat.id).unwrap().active_messages;
            assert_eq!(ids.len(), MAX_ACTIVE);
            assert_eq!(
                f.stop(ids[0], true).await.unwrap_err().0,
                StatusCode::CONFLICT
            );
            for id in ids {
                f.stop(id, false).await.unwrap();
            }
            f.submit("new task first", Uuid::new_v4()).unwrap();
            let h = f
                .wait_for(|h| {
                    h.iter().all(|m| m.status != ReplyStatus::Running)
                        || h.last().is_some_and(|m| m.role == "check")
                })
                .await;
            if h.last().unwrap().role == "check" {
                f.stop(h.last().unwrap().id, false).await.unwrap();
            }
            f.wait_for(|h| h.iter().all(|m| m.status != ReplyStatus::Running))
                .await;
            assert!(f.state.chat_runs.lock().is_empty());
        }
    }

    #[test]
    fn formats_clean_notification_summary() {
        assert_eq!(
            clean_notification_summary(
                "## **All tests passed** in [chat.rs](file:///tmp/chat.rs)\nSecond line",
                None,
                ReplyStatus::Completed,
            )
            .as_deref(),
            Some("All tests passed in chat.rs")
        );
        assert_eq!(
            clean_notification_summary("", Some("CLI exited 1"), ReplyStatus::Failed).as_deref(),
            Some("CLI exited 1")
        );
    }

    #[test]
    fn extracts_assumed_intent_clarifications_without_false_positives() {
        let now = Utc::now();
        // 1. Structured GenUI clarify block with recommended option
        let clarify = r#"Quick check before I edit the DB:

```ace-ui
{"kind":"clarify","title":"Database choice","recommended_summary":"Migrate to PostgreSQL","questions":[{"id":"db","label":"Primary DB","type":"choice","options":[{"value":"sqlite","label":"SQLite"},{"value":"pg","label":"PostgreSQL","recommended":true}]}]}
```"#;
        let p = extract_pending_clarification(clarify, 7, 30, now).unwrap();
        assert_eq!(p.message_id, 7);
        assert_eq!(p.summary, "Migrate to PostgreSQL");
        assert!(p.recommended_answer.contains("PostgreSQL"));

        // 2. Structured GenUI decision block picks highest score
        let decision = r#"```ace-ui
{"kind":"decision","title":"Queue backend","options":[{"name":"Redis","scores":[3,2]},{"name":"pg-boss","scores":[5,5]}]}
```"#;
        let d = extract_pending_clarification(decision, 8, 15, now).unwrap();
        assert!(d.summary.contains("pg-boss"));
        assert!(d.recommended_answer.contains("pg-boss"));

        // 3. Plain-text clarification question with recommendation
        let plain = "Before I proceed, which approach do you prefer? I recommend using incremental migrations.";
        let q = extract_pending_clarification(plain, 9, 20, now).unwrap();
        assert!(q.summary.contains("incremental migrations"));

        for approval in [
            "Should I install the update on your Fold?",
            "Should I always allow ACE updates on your phone?",
            "Should I enable automatic ACE updates?",
            "Would you like me to install it? I recommend proceeding.",
            r#"```ace-ui
{"kind":"decision","options":[{"name":"Apply it","requires_approval":true,"recommended":true},{"name":"Wait"}]}
```"#,
            r#"```ace-ui
{"kind":"decision","requires_approval":true,"options":[{"name":"Yes","recommended":true},{"name":"No"}]}
```"#,
            r#"```ace-ui
{"kind":"clarify","questions":[{"label":"Install on phone?","options":[{"label":"Yes","recommended":true}]}]}
```"#,
            r#"```ace-ui
{"kind":"clarify","questions":[{"label":"Choose","options":["Yes","No"]}]}
```"#,
        ] {
            assert!(extract_pending_clarification(approval, 1, 1, now).is_none());
        }
        for (q, a) in [
            ("Installed on my Fold?", "Yes."),
            ("Installed on my Fold?", "No. Should I install it?"),
            ("Installed on my Fold? Status only.", "No."),
            ("Does it work?", "No."),
        ] {
            assert!(!missing_install_offer(q, a));
        }
        // 4. Normal completion ending with a polite closing MUST NOT arm timer
        let normal =
            "All 47 tests pass and the patch is deployed. Let me know if you need anything else?";
        assert!(extract_pending_clarification(normal, 10, 30, now).is_none());
    }
}
#[derive(Deserialize)]
struct Stop {
    message_id: i64,
    #[serde(default)]
    queued_only: bool,
    #[serde(default)]
    active_only: bool,
}
async fn stop(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<Stop>,
) -> Result<StatusCode, Error> {
    let mut runs = s.chat_runs.lock();
    let active = runs
        .iter_mut()
        .find(|((chat, _), run)| *chat == id && run.message == req.message_id);
    if req.queued_only || active.is_none() && req.active_only {
        return Err(err(StatusCode::CONFLICT, "That task is no longer running"));
    }
    if let Some((_, run)) = active
        && let Some(tx) = run.cancel.take()
    {
        let _ = tx.send(());
    }
    Ok(StatusCode::NO_CONTENT)
}
