#[cfg(unix)]
pub(crate) mod browser;
mod intent;
pub(crate) mod limits;
mod permissions;
mod routing;
pub(crate) mod schedules;
pub(crate) mod subagent_approvals;
mod targets;
mod team;
use crate::catalog;
use crate::state::AppState;
use ace_agents::chat as cli;
use ace_core::store::{Assignment, ChatArchiveFilter};
use ace_protocol::{
    AdjustmentStatus, AgentProviderKind, AssumedIntentConfig, Chat, ChatLoopConfig, ChatTarget,
    FailureVerdict, LoopStatus, MethodologyPreset, PendingClarification, PerpetualLoopConfig,
    ReplyStatus, ServerEvent, SubagentApproval, TaskAction, TaskActivity,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, oneshot, watch};
use uuid::Uuid;

const MAX_ACTIVE: usize = 8;
const MAX_MESSAGE_BYTES: usize = 65536;
const MAX_ORCHESTRATOR_HOPS: u8 = 3;
const MAX_FAILURE_CHECKS: u8 = 2;
const MAX_ORCHESTRATOR_QUERIES: u8 = 6;
const MAX_ORCHESTRATOR_QUERY_BYTES: usize = 16_384;
const ORCHESTRATOR_TIMEOUT_SECS: u64 = 120;
const CHANGE_SEPARATOR: &str = "\n\nAdditional user adjustment:\n";
struct Task {
    request_id: Uuid,
    routes: routing::Options,
    id: Option<Uuid>,
    reply: i64,
    // For a combined change, earlier parts are already in the prompt.
    history_before: i64,
    target: ChatTarget,
    launcher: Option<cli::Launcher>,
    orchestrator_target: ChatTarget,
    orchestrator_launcher: Option<cli::Launcher>,
    dynamic_target: bool,
    orchestrator_hops: u8,
    text: String,
    dictated: bool,
    instructions: String,
    turn_instructions: String,
    parallel_context: String,
    assume_intent: bool,
    adjustment: bool,
}
impl Task {
    fn combine(&mut self, newer: Task) {
        debug_assert_eq!(self.id, newer.id);
        self.request_id = newer.request_id;
        self.text.push_str(CHANGE_SEPARATOR);
        self.text.push_str(&newer.text);
        self.dictated |= newer.dictated;
        self.reply = newer.reply;
        self.target = newer.target;
        self.launcher = newer.launcher;
        self.dynamic_target |= newer.dynamic_target;
        self.orchestrator_hops = self.orchestrator_hops.max(newer.orchestrator_hops);
        self.instructions = newer.instructions;
        self.turn_instructions = newer.turn_instructions;
        if !newer.parallel_context.is_empty() {
            self.parallel_context = newer.parallel_context;
        }
        self.assume_intent = newer.assume_intent;
    }
}
#[derive(Default, Clone)]
pub(super) struct RunContext {
    pub instructions: String,
    pub turn_instructions: String,
    pub parallel_context: String,
    pub assume_intent: bool,
}
// Keep the original selection through handoffs and adjustments, even if the
// schedule is edited or deleted while this occurrence is running.
#[derive(Clone, Copy)]
struct ScheduledRun {
    id: Uuid,
    pinned_agent: bool,
}

pub struct Run {
    // The original request is shared by split workers and their checks.
    // Adjusting the run or dropping it wakes waiters on the previous request.
    request: watch::Sender<Uuid>,
    pub(crate) message: i64,
    schedule: Option<ScheduledRun>,
    // A newer free-text reply can cancel a countdown before the provider
    // even returns its recommendation. Follow the request across handoffs.
    countdown_cancelled: bool,
    pub(crate) activity: Option<TaskActivity>,
    adjustment: Option<(i64, AdjustmentStatus)>,
    pub(crate) checking: bool,
    pub(crate) consulting: bool,
    pub(crate) waiting_approval: Option<Uuid>,
    // Only ordinary questions already seen by the orchestrator may be used
    // for routing. An approval or handoff must never become an answer target.
    routing_question: Option<(Uuid, String)>,
    team: team::Mailbox,
    #[cfg(unix)]
    browser: Option<browser::Slot>,
    target: ChatTarget,
    orchestrator_target: ChatTarget,
    orchestrator_launcher: Option<cli::Launcher>,
    dynamic_target: bool,
    context: RunContext,
    dir: PathBuf,
    orchestrator_queries: u8,
    orchestrator_hops: u8,
    subject: String,
    pub(crate) cancel: Option<oneshot::Sender<()>>,
    pub(crate) stop_signal: watch::Sender<bool>,
    pub(crate) idle_paused: watch::Sender<bool>,
    restart_signal: watch::Sender<bool>,
    updates: mpsc::Sender<()>,
    // The agent may still be starting or acknowledging a previous change.
    // Keep one editable update per task, without delaying a ready agent.
    pending: Option<Task>,
    in_flight: Option<Task>,
    // A separate follow-up must not signal or supersede the active provider.
    follow_up: Option<Task>,
}
impl Run {
    fn live_question(&self) -> Option<&str> {
        self.routing_question
            .as_ref()
            .filter(|(id, _)| Some(*id) == self.waiting_approval)
            .map(|(_, question)| question.as_str())
    }

    fn close_user_query(&self, s: &AppState, chat: Uuid, task: Uuid) {
        if let Some(question) = self.waiting_approval
            && self.live_question().is_some()
            && s.subagent_approvals.adjusted(chat, question)
        {
            return;
        }
        s.subagent_approvals
            .cancel_for_task(chat, task, "Task was adjusted by the user.");
    }

    pub(crate) fn has_pending_adjustment(&self) -> bool {
        self.pending.is_some() || self.in_flight.is_some()
    }
    fn schedule_id(&self) -> Option<Uuid> {
        self.schedule.map(|s| s.id)
    }

    fn pinned_agent(&self) -> bool {
        self.schedule.is_some_and(|s| s.pinned_agent)
    }

    fn invalidate_consultations(&mut self) {
        // The provider may have a live query outstanding even while it's working.
        // Cancel only readers of this pass. New queries get a fresh signal.
        let _ = self.stop_signal.send(true);
        self.stop_signal = watch::channel(false).0;
        self.waiting_approval = None;
        self.routing_question = None;
        #[cfg(unix)]
        self.browser.take();
        let _ = self.idle_paused.send(false);
    }

    fn adjust(&mut self, task: Task, countdown_cancelled: bool) {
        // A queued peer wake-up can carry this correction instead. Old notes
        // remain readable but should not steer the revised task.
        self.team.skip_pending();
        let switching_target = task.target != self.target;
        self.request.send_replace(task.request_id);
        self.message = task.reply;
        self.countdown_cancelled = countdown_cancelled;
        self.adjustment = Some((task.reply, AdjustmentStatus::Queued));
        self.activity = None;
        self.checking = false;
        self.context = RunContext {
            instructions: task.instructions.clone(),
            turn_instructions: task.turn_instructions.clone(),
            parallel_context: if task.parallel_context.is_empty() {
                self.context.parallel_context.clone()
            } else {
                task.parallel_context.clone()
            },
            assume_intent: task.assume_intent,
        };
        self.invalidate_consultations();
        self.orchestrator_queries = 0;
        self.subject = task_subject(
            &format!("{}\nAdjustment: {}", self.subject, task.text),
            1024,
        );
        if let Some(pending) = &mut self.pending {
            pending.combine(task);
        } else {
            self.pending = Some(task);
            // If the provider just exited, its finalizer handles the change.
            let _ = self.updates.try_send(());
        }
        if switching_target {
            let _ = self.restart_signal.send(true);
        }
    }

    fn take_update(&mut self) -> anyhow::Result<cli::LiveUpdate> {
        anyhow::ensure!(self.cancel.is_some(), "Task stopped");
        anyhow::ensure!(self.in_flight.is_none(), "Adjustment already in flight");
        let Some(task) = self.pending.take() else {
            if self.waiting_approval.is_some() || self.consulting || self.checking {
                self.team.skip_pending();
            }
            return Ok(self.team.take_pending());
        };
        if task.target != self.target {
            self.pending = Some(task);
            return Ok(cli::LiveUpdate::Restart);
        }
        let mut update = String::new();
        if task.dictated {
            update.push_str(cli::DICTATION_HINT);
            update.push('\n');
        }
        update.push_str("User adjustment to the current task. Preserve work already done and apply this change now.\n");
        update.push_str(&task.text);
        self.in_flight = Some(task);
        Ok(cli::LiveUpdate::Adjustment(update))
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

// Keep the objective and the latest correction in routing and status snapshots.
fn task_subject(text: &str, max: usize) -> String {
    let Some((start, _)) = text.char_indices().nth(max / 2) else {
        return text.to_owned();
    };
    if let Some((end, ch)) = text.char_indices().rev().nth(max / 2)
        && end >= start
    {
        return format!("{}…{}", &text[..start], &text[end + ch.len_utf8()..]);
    }
    text.to_owned()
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

fn cancel_future_countdowns(runs: &mut Workers, chat: Uuid) {
    for ((id, _), run) in runs {
        if *id == chat {
            run.countdown_cancelled = true;
        }
    }
}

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

#[derive(Deserialize)]
struct StatsQuery {
    days: Option<u32>,
}

async fn get_stats(
    State(state): App,
    Query(query): Query<StatsQuery>,
) -> Result<impl IntoResponse, Error> {
    let days = query.days.unwrap_or(30);
    if !matches!(days, 0 | 7 | 30 | 90) {
        return Err(bad("Choose 7, 30 or 90 days, or 0 for all time"));
    }
    let store = state.store.clone();
    let stats = tokio::task::spawn_blocking(move || store.usage_stats(days))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(([("cache-control", "no-store")], Json(stats)))
}

// Keep this summary independent of pagination and omit transcripts and command output.
async fn activity(State(s): App) -> Json<Vec<Value>> {
    let workloads = ace_agents::memory::snapshot();
    let runs = s.chat_runs.lock();
    Json(
        runs.iter()
            .map(|((context, key), run)| {
                let task = match key {
                    RunId::Main(_) => None,
                    RunId::Task(id) => Some(id),
                };
                let memory = workloads.iter().filter(|sample| matches!(
                    sample.workload, ace_protocol::Workload::Chat { chat_id, task_id, message_id }
                    if chat_id == *context && task_id.as_ref() == task && (task.is_some() || message_id == run.message)
                )).collect::<Vec<_>>();
                json!({
                    "memory": memory,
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
        .merge(schedules::routes())
        .merge(crate::uploads::routes())
        .merge(crate::handoff::chat_routes())
        .route("/api/activity", get(activity))
        .route("/api/host/resources", get(crate::resources::get))
        .route("/api/stats", get(get_stats))
        .route("/api/providers/{provider}/models", get(models))
        .route(
            "/api/chats/assumed-intent-default",
            get(get_default_assumed_intent).put(set_default_assumed_intent),
        )
        .route("/api/chats", get(list).post(create))
        .route("/api/chats/{id}", get(detail).patch(change))
        .route(
            "/api/chats/{id}/subagent-target",
            axum::routing::patch(subagent_target_setting),
        )
        .route(
            "/api/chats/{id}/orchestrator/query",
            post(orchestrator_query),
        )
        .route("/api/chats/{id}/tasks/{task}/team", post(team::handle))
        .route(
            "/api/chats/{id}/subagent-approvals",
            get(list_subagent_approvals),
        )
        .route(
            "/api/chats/{id}/subagent-approvals/{approval_id}",
            get(poll_subagent_approval).post(decide_subagent_approval),
        )
        .route("/api/chats/{id}/title", axum::routing::patch(rename))
        .route(
            "/api/chats/{id}/archive",
            axum::routing::patch(archive_setting),
        )
        .route("/api/chats/{id}/move", post(move_scratch))
        .route("/api/chats/{id}/messages", get(history).post(send))
        .route("/api/chats/{id}/voice", post(voice_turn))
        .route("/api/chats/{id}/tasks", get(context_tasks))
        .route(
            "/api/chats/{id}/read",
            post(mark_read).patch(change_read_state),
        )
        .route(
            "/api/chats/{id}/needs-input/dismiss",
            post(dismiss_needs_input),
        )
        .route(
            "/api/chats/{id}/messages/{message}/tool-output",
            get(tool_output),
        )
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
    task_id: Option<Uuid>,
    #[serde(default)]
    wait_ms: u64,
    before: Option<i64>,
    after: Option<i64>,
    workspace_id: Option<i64>,
    #[serde(default)]
    offset: u32,
    archived: Option<String>,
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
    #[serde(default)]
    subagent_target: Option<ChatTarget>,
    #[serde(flatten)]
    target: ChatTarget,
    workspace_id: Option<i64>,
    #[serde(flatten)]
    location: catalog::Location,
}
#[derive(Deserialize)]
struct Send {
    text: String,
    /// Identifies the sidebar question answered by a specific card.
    answer_to: Option<i64>,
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
        chat: &Chat,
        pending: PendingClarification,
    ) -> Result<Self, Error> {
        let task_id = s
            .store
            .task_for_reply(id, pending.message_id)
            .map_err(internal)?;
        let expected_reply_target = if task_id.is_some() {
            chat.effective_subagent_target()
        } else {
            &chat.target
        };
        // A timer may continue only under the settings that generated the question.
        if s.store
            .reply_target(id, pending.message_id)
            .map_err(internal)?
            != *expected_reply_target
        {
            return Err(bad("Agent settings changed. Answer the question in chat."));
        }
        Ok(Self {
            text: pending.recommended_answer,
            answer_to: Some(pending.message_id),
            new_task: false,
            replace_message_id: None,
            request_id: Uuid::new_v4(),
            workspace_id: None,
            dictated: false,
            task_id,
            target: chat.target.clone(),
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
    let catalog = if kind == AgentProviderKind::Custom {
        Arc::new(cli::models(kind, launcher.as_ref()).await)
    } else {
        let cache_key = catalog::provider_id(&kind, options.launcher.as_deref());
        let launcher_ref = launcher.clone();
        s.model_cache
            .get_or_load(&cache_key, || async move {
                cli::models(kind, launcher_ref.as_ref()).await
            })
            .await
    };
    Ok(Json(if options.details {
        json!(catalog.as_ref())
    } else {
        json!(catalog.models)
    }))
}
async fn list(State(s): App, Query(page): Query<Page>) -> Result<Json<Vec<Chat>>, Error> {
    let filter = match page.archived.as_deref() {
        None | Some("false") | Some("0") | Some("active") => ChatArchiveFilter::Active,
        Some("true") | Some("1") | Some("only") | Some("archived") => ChatArchiveFilter::Archived,
        Some("all") => ChatArchiveFilter::All,
        Some(_) => {
            return Err(bad("Use archived=false, archived=true, or archived=all"));
        }
    };
    let mut items = s
        .store
        .chats_filtered(page.offset, page.workspace_id, filter)
        .map_err(internal)?;
    for chat in &mut items {
        chat.subagent_approvals = s.subagent_approvals.for_chat(chat.id);
    }
    Ok(Json(items))
}
pub(crate) fn find_chat(s: &AppState, id: Uuid) -> Result<Chat, Error> {
    find(s, id)
}
pub(crate) fn announce_chat(s: &AppState, c: &Chat) {
    announce(s, c);
}
fn find(s: &AppState, id: Uuid) -> Result<Chat, Error> {
    let mut chat = s
        .store
        .chat(id)
        .map_err(internal)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Chat not found"))?;
    chat.subagent_approvals = s.subagent_approvals.for_chat(chat.id);
    Ok(chat)
}
fn announce(s: &AppState, c: &Chat) {
    let _ = s.events.send(ServerEvent::ChatUpdated(c.clone()));
}

pub(crate) fn retry_pending_finishes(s: &AppState) {
    // Serialize with dispatch, read receipts and the original ChatFinished
    // event. A successful retry only refreshes state, never notifies twice.
    let _guard = s.chat_runs.lock();
    for id in s.store.retry_pending_finishes() {
        if let Ok(chat) = find(s, id) {
            announce(s, &chat);
            announce_workspace_unread(s, &chat);
        }
    }
}

// A client may have never opened this workspace, or loaded only its first page.
fn announce_workspace_unread(s: &AppState, c: &Chat) {
    let path = c.worktree_path.as_deref().unwrap_or(&c.workspace_path);
    match s.store.workspace_unread(path) {
        Ok((workspace_id, unread_chats)) => {
            let _ = s.events.send(ServerEvent::ChatWorkspaceUnread {
                workspace_id,
                unread_chats,
            });
        }
        Err(e) => tracing::warn!("Cannot refresh workspace unread count: {e}"),
    }
}
async fn detail(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Chat>, Error> {
    Ok(Json(find(&s, id)?))
}

async fn mark_read(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(messages): Json<Vec<i64>>,
) -> Result<StatusCode, Error> {
    if messages.is_empty() || messages.len() > 100 {
        return Err(bad("Expected 1 to 100 message IDs"));
    }
    let _guard = s.chat_runs.lock();
    if s.store.mark_read(id, &messages).map_err(internal)? {
        let chat = find(&s, id)?;
        announce(&s, &chat);
        announce_workspace_unread(&s, &chat);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadChange {
    Unread(bool),
    Opened(Uuid),
}

async fn change_read_state(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(change): Json<ReadChange>,
) -> Result<Json<Chat>, Error> {
    let _guard = s.chat_runs.lock();
    let mut chat = find(&s, id)?;
    let changed = match change {
        ReadChange::Unread(unread) => s.store.set_chat_unread(id, unread),
        ReadChange::Opened(marker) => s.store.acknowledge_unread_marker(id, marker),
    }
    .map_err(internal)?;
    if changed {
        chat = find(&s, id)?;
        announce(&s, &chat);
        announce_workspace_unread(&s, &chat);
    }
    Ok(Json(chat))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DismissNeedsInput {
    message_id: Option<i64>,
    message_ids: Option<Vec<i64>>,
}

async fn dismiss_needs_input(
    State(s): App,
    Path(id): Path<Uuid>,
    body: Option<Json<DismissNeedsInput>>,
) -> Result<Json<Chat>, Error> {
    let req = body.unwrap_or_default().0;
    if req.message_id.is_some() && req.message_ids.is_some() {
        return Err(bad("Specify either message_id or message_ids"));
    }
    if let Some(ref ids) = req.message_ids
        && (ids.is_empty() || ids.len() > 100)
    {
        return Err(bad("Expected 1 to 100 message IDs"));
    }
    let _guard = s.chat_runs.lock();
    let mut chat = find(&s, id)?;
    let single;
    let target_ids = if let Some(mid) = req.message_id {
        single = [mid];
        Some(single.as_slice())
    } else {
        req.message_ids.as_deref()
    };
    if s.store
        .dismiss_needs_input(id, target_ids)
        .map_err(internal)?
    {
        chat = find(&s, id)?;
        announce(&s, &chat);
    }
    Ok(Json(chat))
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
    if chat.archived {
        return Err(err(
            StatusCode::CONFLICT,
            "Restore this context before moving it",
        ));
    }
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveSetting {
    archived: bool,
}

async fn archive_setting(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<ArchiveSetting>,
) -> Result<Json<Chat>, Error> {
    let mut runs = s.chat_runs.lock();
    let chat = find(&s, id)?;
    if req.archived {
        if runs.keys().any(|(cid, _)| *cid == id)
            || chat.active_message.is_some()
            || s.subagent_approvals.has_pending_for_chat(id)
            || s.permissions
                .list()
                .iter()
                .any(|r| r.source.chat_id() == Some(id))
        {
            return Err(err(
                StatusCode::CONFLICT,
                "Finish or stop running tasks before archiving this context.",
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
                "Stop the chat loop before archiving this context.",
            ));
        }
        cancel_future_countdowns(&mut runs, id);
    } else {
        let path = chat
            .worktree_path
            .as_deref()
            .unwrap_or(&chat.workspace_path);
        if !s.store.workspace_active(path).map_err(internal)? {
            return Err(bad("Restore this workspace before restoring this context."));
        }
    }
    let outcome = s
        .store
        .set_chat_archived(id, req.archived)
        .map_err(internal)?;
    let updated = find(&s, id)?;
    if outcome.changed || outcome.schedule_run_restored {
        announce(&s, &updated);
        let _ = s.events.send(ServerEvent::ChatCatalogChanged);
    }
    if outcome.changed || outcome.schedules_paused || outcome.schedule_run_restored {
        schedules::changed(&s);
    }
    Ok(Json(updated))
}

async fn create(State(s): App, Json(req): Json<Create>) -> Result<Json<Chat>, Error> {
    installed(&s, &req.target)?;
    if let Some(ref sub) = req.subagent_target {
        installed(&s, sub)?;
    }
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
        subagent_target: req.subagent_target,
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
        pending_inputs: Vec::new(),
        subagent_approvals: Vec::new(),
        attention: None,
        unread: false,
        unread_marker: None,
        archived: false,
        last_message_id: None,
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
    // Active turns and subagents own their starting target, permissions and completion checks.
    let _guard = s.chat_runs.lock();
    let chat = find(&s, id)?;
    if chat.archived {
        return Err(bad("Restore this context before changing its settings"));
    }
    s.store.set_chat_target(id, &target).map_err(internal)?;
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentTargetSetting {
    target: Option<ChatTarget>,
}

async fn subagent_target_setting(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<SubagentTargetSetting>,
) -> Result<Json<Chat>, Error> {
    if let Some(ref target) = req.target {
        installed(&s, target)?;
    }
    let _guard = s.chat_runs.lock();
    let chat = find(&s, id)?;
    if chat.archived {
        return Err(bad("Restore this context before changing its settings"));
    }
    s.store
        .set_chat_subagent_target(id, req.target.as_ref())
        .map_err(internal)?;
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct OrchestratorQuery {
    question: String,
    task_id: Option<Uuid>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    approval: bool,
    #[serde(default)]
    escalate_to_user: bool,
}

fn clean_approval_text(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() || text.contains('\0') {
        return None;
    }
    Some(truncate_chars(text, max_chars))
}

fn derive_approval_title(explicit: Option<&str>, question: &str) -> String {
    if let Some(t) = clean_approval_text(explicit, 120) {
        return t;
    }
    let first_line = question
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))
        .map(strip_markdown_inline)
        .unwrap_or_default();
    let compact = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        "Subagent approval needed".into()
    } else {
        truncate_chars(&compact, 120)
    }
}

#[allow(clippy::too_many_arguments)]
fn escalate_live_query(
    s: &AppState,
    chat_id: Uuid,
    task_id: Uuid,
    message_id: i64,
    chat_title: &str,
    req: &OrchestratorQuery,
    question: &str,
    orchestrator_note: Option<String>,
    orch_target: &ChatTarget,
    queries_remaining: u8,
) -> Result<Json<Value>, Error> {
    if !req.escalate_to_user {
        let answer =
            orchestrator_note.unwrap_or_else(|| "Escalate this question to the user.".to_string());
        return Ok(Json(json!({
            "action": "escalate",
            "answer": answer,
            "orchestrator_target": orch_target,
            "queries_remaining": queries_remaining,
        })));
    }
    let title = derive_approval_title(req.title.as_deref(), question);
    let clean_question = truncate_chars(question, 2048);
    let detail = clean_approval_text(req.detail.as_deref(), 2048);
    let note = orchestrator_note
        .as_deref()
        .and_then(|n| clean_approval_text(Some(n), 1024));
    let approval = {
        let mut runs = s.chat_runs.lock();
        let Some(run) = runs.get_mut(&(chat_id, RunId::Task(task_id))) else {
            return Err(err(
                StatusCode::CONFLICT,
                "Subagent task is no longer running.",
            ));
        };
        if run.cancel.is_none() || run.message != message_id || run.checking || run.consulting {
            return Err(err(
                StatusCode::CONFLICT,
                "Subagent task changed before escalation could be created.",
            ));
        }
        let created = s
            .subagent_approvals
            .create(subagent_approvals::CreateApproval {
                chat_id,
                task_id,
                message_id,
                title: title.clone(),
                question: clean_question,
                detail,
                orchestrator_note: note.clone(),
            })
            .map_err(|e| match e {
                subagent_approvals::CreateError::AlreadyPendingForTask => err(
                    StatusCode::CONFLICT,
                    "This task already has an approval waiting for the user.",
                ),
                subagent_approvals::CreateError::QueueFull => err(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many subagent approvals are waiting. Review pending requests first.",
                ),
            })?;
        run.waiting_approval = Some(created.id);
        run.routing_question = (!req.approval
            && !requires_user_escalation("", question, &extract_ace_ui_blocks(question), None))
        .then(|| (created.id, task_subject(question, 320)));
        let _ = run.idle_paused.send(true);
        let activity = TaskActivity {
            action: TaskAction::WaitApproval,
            at: Utc::now(),
            finished: false,
        };
        run.activity = Some(activity);
        let _ = s.events.send(ServerEvent::ChatActivity {
            chat_id,
            message_id,
            activity,
            progress: None,
        });
        if let Ok(updated) = find(s, chat_id) {
            announce(s, &updated);
        }
        created
    };
    let clean_chat_title = (!chat_title.trim().is_empty()).then(|| chat_title.trim().to_string());
    let summary = Some(format!("Approval needed: {}", approval.title));
    let _ = s.events.send(ServerEvent::ChatSubagentApprovalRequested {
        id: approval.id,
        chat_id,
        task_id,
        message_id,
        chat_title: clean_chat_title.clone(),
        title: approval.title.clone(),
        summary,
    });
    notify_desktop_subagent_approval(task_id, clean_chat_title.as_deref(), &approval.title);
    s.push_log(
        "orchestrator",
        "info",
        format!(
            "Subagent approval {} waiting for user on task {}",
            &approval.id.to_string()[..6],
            &task_id.to_string()[..6]
        ),
    );
    Ok(Json(json!({
        "action": "pending_user",
        "approval_id": approval.id,
        "title": approval.title,
        "orchestrator_note": approval.orchestrator_note,
        "expires_at": approval.expires_at,
        "orchestrator_target": orch_target,
        "queries_remaining": queries_remaining,
    })))
}

async fn list_subagent_approvals(
    State(s): App,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<SubagentApproval>>, Error> {
    find(&s, id)?;
    Ok(Json(s.subagent_approvals.for_chat(id)))
}

#[derive(Deserialize, Default)]
struct PollSubagentApprovalQuery {
    task_id: Option<Uuid>,
    #[serde(default)]
    wait_ms: u64,
}

fn resolution_json(approval_id: Uuid, res: &subagent_approvals::Resolution) -> Option<Value> {
    match res {
        subagent_approvals::Resolution::Pending => None,
        subagent_approvals::Resolution::Adjusted => Some(json!({
            "action": "adjusted",
            "approved": false,
            "answer": "The user sent an adjustment to this task. Follow the incoming correction before continuing. No permission was granted.",
            "approval_id": approval_id,
        })),
        subagent_approvals::Resolution::Returned => Some(json!({
            "action": "returned", "approval_id": approval_id,
        })),
        subagent_approvals::Resolution::Approved { note } => {
            let answer = note
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(|n| format!("Approved by user: {n}"))
                .unwrap_or_else(|| "Approved by user.".to_string());
            Some(json!({
                "action": "approved",
                "approved": true,
                "answer": answer,
                "note": note,
                "decided_by": "user",
                "approval_id": approval_id,
            }))
        }
        subagent_approvals::Resolution::Denied { note } => {
            let answer = note
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(|n| format!("Denied by user: {n}"))
                .unwrap_or_else(|| "Denied by user. Do not perform that action.".to_string());
            Some(json!({
                "action": "denied",
                "approved": false,
                "answer": answer,
                "note": note,
                "decided_by": "user",
                "approval_id": approval_id,
            }))
        }
        subagent_approvals::Resolution::Cancelled { reason } => Some(json!({
            "action": "cancelled",
            "approved": false,
            "answer": reason,
            "approval_id": approval_id,
        })),
        subagent_approvals::Resolution::Expired => Some(json!({
            "action": "expired",
            "approved": false,
            "answer": "Approval request expired without a user response.",
            "approval_id": approval_id,
        })),
    }
}

async fn poll_subagent_approval(
    State(s): App,
    Path((id, approval_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<PollSubagentApprovalQuery>,
) -> Result<Response, Error> {
    find(&s, id)?;
    let Some((_, mut rx)) = s
        .subagent_approvals
        .subscribe(id, approval_id, query.task_id)
    else {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Subagent approval request not found.",
        ));
    };
    if let Some(body) = resolution_json(approval_id, &rx.borrow()) {
        return Ok(Json(body).into_response());
    }
    if query.wait_ms > 0 {
        let limit = std::time::Duration::from_millis(query.wait_ms.min(20_000));
        let _ = tokio::time::timeout(limit, rx.wait_for(|r| !r.is_pending())).await;
    }
    expire_subagent_approvals(&s);
    if let Some(body) = resolution_json(approval_id, &rx.borrow()) {
        return Ok(Json(body).into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SubagentDecision {
    Approve,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecideSubagentApproval {
    decision: SubagentDecision,
    #[serde(default)]
    note: Option<String>,
}

fn run_key_for_approval(a: &SubagentApproval) -> RunId {
    if a.task_id.is_nil() {
        RunId::Main(a.message_id)
    } else {
        RunId::Task(a.task_id)
    }
}

async fn decide_subagent_approval(
    State(s): App,
    Path((id, approval_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<DecideSubagentApproval>,
) -> Result<Json<Chat>, Error> {
    let note = match req.note.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) if text.len() > 4096 || text.contains('\0') => {
            return Err(bad("Approval note must be 4 KiB or less"));
        }
        Some(text) => Some(text.to_string()),
    };
    let approve = matches!(req.decision, SubagentDecision::Approve);
    let mut runs = s.chat_runs.lock();
    let chat = find(&s, id)?;
    if chat.archived {
        return Err(bad(
            "Restore this context before deciding on subagent approvals.",
        ));
    }
    let Some(pending) = s.subagent_approvals.peek_pending(id, approval_id) else {
        return Err(err(
            StatusCode::CONFLICT,
            "This approval request is no longer pending.",
        ));
    };
    if pending.is_handoff() && approve {
        return Err(err(
            StatusCode::CONFLICT,
            if pending.browser_handoff {
                "Return control from the browser viewer."
            } else {
                "Return control from the screen handoff viewer."
            },
        ));
    }
    if pending.handoff_kind.is_some() {
        drop(runs);
        let reason = note.unwrap_or_else(|| "Screen handoff cancelled by user.".to_string());
        s.handoff.cancel_by_id(
            &s,
            approval_id,
            crate::handoff::HandoffOutcome::Cancelled,
            &reason,
        );
        return Ok(Json(find(&s, id)?));
    }
    let active_match = runs
        .get_mut(&(id, run_key_for_approval(&pending)))
        .filter(|run| run.cancel.is_some() && run.message == pending.message_id);
    let Some(run) = active_match else {
        if s.subagent_approvals.cancel_for_task(
            id,
            pending.task_id,
            "Subagent task is no longer running.",
        ) && let Ok(updated) = find(&s, id)
        {
            announce(&s, &updated);
        }
        return Err(err(
            StatusCode::CONFLICT,
            "This subagent task is no longer running.",
        ));
    };
    let Some(resolved) = s.subagent_approvals.decide(id, approval_id, approve, note) else {
        return Err(err(
            StatusCode::CONFLICT,
            "This approval request is no longer pending.",
        ));
    };
    #[cfg(unix)]
    if pending.browser_handoff {
        run.browser = None;
    }
    run.waiting_approval = None;
    let _ = run.idle_paused.send(false);
    let activity = TaskActivity {
        action: TaskAction::WaitApproval,
        at: Utc::now(),
        finished: true,
    };
    run.activity = Some(activity);
    let _ = s.events.send(ServerEvent::ChatActivity {
        chat_id: id,
        message_id: resolved.message_id,
        activity,
        progress: None,
    });
    let updated = find(&s, id)?;
    announce(&s, &updated);
    s.push_log(
        "orchestrator",
        "info",
        format!(
            "User {} subagent approval {} on task {}",
            if approve { "approved" } else { "denied" },
            &approval_id.to_string()[..6],
            &resolved.task_id.to_string()[..6]
        ),
    );
    Ok(Json(updated))
}

pub fn expire_subagent_approvals(s: &AppState) {
    let mut runs = s.chat_runs.lock();
    let expired = s.subagent_approvals.expire_due();
    if expired.is_empty() {
        return;
    }
    let mut affected = std::collections::HashSet::new();
    for (chat_id, task_id, message_id) in expired {
        affected.insert(chat_id);
        let run_key = if task_id.is_nil() {
            RunId::Main(message_id)
        } else {
            RunId::Task(task_id)
        };
        if let Some(run) = runs.get_mut(&(chat_id, run_key))
            && run.message == message_id
        {
            run.waiting_approval = None;
            let _ = run.idle_paused.send(false);
            let activity = TaskActivity {
                action: TaskAction::WaitApproval,
                at: Utc::now(),
                finished: true,
            };
            run.activity = Some(activity);
            let _ = s.events.send(ServerEvent::ChatActivity {
                chat_id,
                message_id,
                activity,
                progress: None,
            });
        }
    }
    for chat_id in affected {
        if let Ok(updated) = find(s, chat_id) {
            announce(s, &updated);
        }
    }
}

struct OrchestratorContext<'a> {
    chat_id: Uuid,
    task_id: Option<Uuid>,
    message_id: i64,
    chat_title: &'a str,
    dir: &'a std::path::Path,
    target: &'a ChatTarget,
    launcher: Option<&'a cli::Launcher>,
}

async fn run_orchestrator_consultation(
    s: &AppState,
    ctx: OrchestratorContext<'_>,
    prompt: &str,
    stop_rx: &mut watch::Receiver<bool>,
) -> anyhow::Result<Option<String>> {
    if *stop_rx.borrow() {
        return Ok(None);
    }
    let ro_target = cli::read_only_target(ctx.target, ctx.launcher);
    // Orchestrator consultations are read-only and non-interactive: never pop up
    // user permission banners or block on ACP tool approval.
    let review = cli::Review {
        permissions: cli::permissions::Permissions::deny_all(),
        source: cli::permissions::Source::Chat {
            chat_id: ctx.chat_id,
            task_id: ctx.task_id,
            message_id: ctx.message_id,
            title: ctx.chat_title.to_owned(),
        },
    };
    let watchdog = cli::Watchdog {
        limit: std::time::Duration::from_secs(ORCHESTRATOR_TIMEOUT_SECS),
        on_stall: None,
    };
    let permit = tokio::select! {
        biased;
        _ = stop_rx.wait_for(|&stopped| stopped) => return Ok(None),
        permit = ace_agents::memory::Permit::acquire((&review.source).into()) => permit,
    };
    anyhow::ensure!(
        installed(s, ctx.target).is_ok_and(|now| now.as_ref() == ctx.launcher),
        "Orchestrator changed or became unavailable."
    );
    let stop = async {
        let _ = stop_rx.wait_for(|&stopped| stopped).await;
        Ok(())
    };
    // Expose the handoff without broadcasting the private query or its answer.
    let signal = |finished: bool| {
        let mut runs = s.chat_runs.lock();
        let key = RunId::for_reply(ctx.task_id, ctx.message_id);
        if let Some(run) = runs.get_mut(&(ctx.chat_id, key))
            && run.message == ctx.message_id
            && run.cancel.is_some()
            && (!finished
                || run
                    .activity
                    .is_some_and(|a| a.action == ace_protocol::TaskAction::ConsultParent))
        {
            let activity = TaskActivity {
                action: ace_protocol::TaskAction::ConsultParent,
                at: Utc::now(),
                finished,
            };
            run.activity = Some(activity);
            let _ = s.events.send(ServerEvent::ChatActivity {
                chat_id: ctx.chat_id,
                message_id: ctx.message_id,
                activity,
                progress: None,
            });
        }
    };
    signal(false);
    let result = cli::run_iteration(
        permit,
        ctx.dir,
        prompt,
        &ro_target,
        ctx.launcher,
        review,
        watchdog,
        stop,
    )
    .await;
    signal(true);
    result
}

async fn orchestrator_query(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<OrchestratorQuery>,
) -> Result<Json<Value>, Error> {
    let question = req.question.trim();
    if question.is_empty()
        || question.len() > MAX_ORCHESTRATOR_QUERY_BYTES
        || question.contains('\0')
    {
        return Err(bad("Enter a question of up to 16 KiB"));
    }
    let task_id = req.task_id.ok_or_else(|| {
        bad("Only an active subagent can query the orchestrator. Pass task_id or run with ACE_TASK_ID.")
    })?;
    let (
        chat_title,
        orch_target,
        orch_launcher,
        baseline_target,
        pinned_agent,
        run_context,
        request_id,
        dir,
        subject,
        message_id,
        mut stop_rx,
        active_tasks,
        queries_remaining,
        orchestrator_hops,
    ) = {
        let mut runs = s.chat_runs.lock();
        let chat = find(&s, id)?;
        let active_tasks: Vec<String> = runs
            .iter()
            .filter(|((cid, key), r)| {
                *cid == id && *key != RunId::Task(task_id) && r.cancel.is_some()
            })
            .map(|(_, r)| task_subject(&r.subject, 240))
            .collect();
        let run = runs
            .get_mut(&(id, RunId::Task(task_id)))
            .filter(|r| r.cancel.is_some())
            .ok_or_else(|| {
                err(
                    StatusCode::CONFLICT,
                    "That subagent task is not currently running.",
                )
            })?;
        if run.checking
            || run.consulting
            || run.waiting_approval.is_some()
            || run.pending.is_some()
            || run.in_flight.is_some()
        {
            return Err(err(
                StatusCode::CONFLICT,
                if run.waiting_approval.is_some() {
                    "This task already has an approval waiting for the user."
                } else {
                    "This task is being reviewed or adjusted."
                },
            ));
        }
        if run.orchestrator_queries >= MAX_ORCHESTRATOR_QUERIES {
            return Err(err(
                StatusCode::TOO_MANY_REQUESTS,
                "Orchestrator query limit reached for this task. Escalate remaining questions to the user.",
            ));
        }
        run.orchestrator_queries += 1;
        let remaining = MAX_ORCHESTRATOR_QUERIES - run.orchestrator_queries;
        (
            chat.title.clone(),
            run.orchestrator_target.clone(),
            run.orchestrator_launcher.clone(),
            chat.effective_subagent_target().clone(),
            run.pinned_agent(),
            run.context.clone(),
            *run.request.borrow(),
            run.dir.clone(),
            run.subject.clone(),
            run.message,
            run.stop_signal.subscribe(),
            active_tasks,
            remaining,
            run.orchestrator_hops,
        )
    };
    if req.approval
        || requires_user_escalation("", question, &extract_ace_ui_blocks(question), None)
    {
        let reason = if req.escalate_to_user {
            "Requires explicit user approval before continuing."
        } else {
            "This requires explicit user approval, credentials, or confirmation. Stop and ask the user directly."
        };
        return escalate_live_query(
            &s,
            id,
            task_id,
            message_id,
            &chat_title,
            &req,
            question,
            Some(reason.to_string()),
            &orch_target,
            queries_remaining,
        );
    }
    if !installed(&s, &orch_target).is_ok_and(|now| now == orch_launcher) {
        return Err(err(
            StatusCode::CONFLICT,
            "The orchestrator agent is no longer available on this host.",
        ));
    }
    let baseline_launcher = if baseline_target == orch_target {
        orch_launcher.clone()
    } else {
        installed(&s, &baseline_target).ok().flatten()
    };
    let targets_hint = (!pinned_agent && orchestrator_hops < MAX_ORCHESTRATOR_HOPS)
        .then(|| targets::available_targets_hint(&s, &baseline_target, baseline_launcher.as_ref()))
        .flatten();
    let switch_marker = targets_hint
        .as_ref()
        .map(|_| format!("[[ACE_ORCH_SWITCH_{}]]", Uuid::new_v4().simple()));
    let history = s.store.context(id).map_err(internal)?;
    let escalate_marker = format!("[[ACE_ORCH_ESCALATE_{}]]", Uuid::new_v4().simple());
    let prompt = cli::orchestrator_query_prompt_with_switch(
        &history,
        &active_tasks,
        &subject,
        question,
        &escalate_marker,
        switch_marker.as_deref(),
        targets_hint.as_deref(),
    );
    let reply = match run_orchestrator_consultation(
        &s,
        OrchestratorContext {
            chat_id: id,
            task_id: Some(task_id),
            message_id,
            chat_title: &chat_title,
            dir: &dir,
            target: &orch_target,
            launcher: orch_launcher.as_ref(),
        },
        &prompt,
        &mut stop_rx,
    )
    .await
    {
        Ok(reply) => {
            if reply.as_ref().is_some_and(|r| !r.trim().is_empty()) {
                s.target_limits.clear(&orch_target);
            }
            reply
        }
        Err(e) => {
            let msg = e.to_string();
            if let Some(info) = limits::classify_limit_error(Some(&msg), None) {
                s.target_limits.record(&orch_target, &info);
            }
            return Err(err(
                StatusCode::BAD_GATEWAY,
                format!("Orchestrator query failed: {msg}"),
            ));
        }
    };
    let Some(raw) = reply.filter(|_| {
        s.chat_runs
            .lock()
            .get(&(id, RunId::Task(task_id)))
            .is_some_and(|run| {
                run.cancel.is_some()
                    && run.message == message_id
                    && !run.checking
                    && !run.consulting
            })
    }) else {
        return Err(err(
            StatusCode::CONFLICT,
            "Subagent task changed before the orchestrator replied.",
        ));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return escalate_live_query(
            &s,
            id,
            task_id,
            message_id,
            &chat_title,
            &req,
            question,
            Some("Main agent returned no answer and escalated this to you.".to_string()),
            &orch_target,
            queries_remaining,
        );
    }
    if let Some(ref marker) = switch_marker
        && let Some(rest) = trimmed.strip_prefix(marker)
    {
        if !pinned_agent
            && orchestrator_hops < MAX_ORCHESTRATOR_HOPS
            && let Ok((Some(choice), handoff_body)) = targets::parse_marker_directive(rest)
            && (handoff_body.is_empty() || safe_directive(handoff_body))
            && let Ok(resolved) = targets::resolve_target_choice(
                &s,
                &baseline_target,
                baseline_launcher.as_ref(),
                &choice,
            )
        {
            let target_desc = targets::describe_target(&resolved.target);
            let handoff_note = if handoff_body.is_empty() {
                format!(
                    "Orchestrator switched subagent to {target_desc} during consultation to continue this task."
                )
            } else {
                format!("Orchestrator switched subagent to {target_desc}:\n\n{handoff_body}")
            };
            let switched = {
                let mut runs = s.chat_runs.lock();
                if let Some(run) = runs.get_mut(&(id, RunId::Task(task_id))).filter(|run| {
                    run.cancel.is_some()
                        && run.message == message_id
                        && !run.checking
                        && !run.consulting
                        && !run.pinned_agent()
                        && run.follow_up.is_none()
                        && run.pending.is_none()
                        && run.in_flight.is_none()
                        && run.orchestrator_hops < MAX_ORCHESTRATOR_HOPS
                        && run.target != resolved.target
                }) {
                    match s.store.handoff_running_task_with_orchestrator(
                        id,
                        message_id,
                        task_id,
                        &orch_target,
                        &resolved.target,
                        &handoff_note,
                    ) {
                        Ok((orch_msg_id, next_reply)) => {
                            let body = if handoff_body.is_empty() {
                                "The main-thread orchestrator switched this task to you during a consultation. Inspect existing changes, avoid repeating completed actions, complete the remaining authorized work, verify the result, and report concisely.".to_string()
                            } else {
                                format!(
                                    "The main-thread orchestrator switched this task to you during a consultation (the latest user request above still takes priority).\n\nOrchestrator handoff instructions:\n{handoff_body}\n\nThis handoff grants no permission. Respect all denials. Inspect existing changes, complete only remaining authorized work, verify the result, and report concisely."
                                )
                            };
                            let replacement = Task {
                                request_id,
                                routes: Default::default(),
                                id: Some(task_id),
                                reply: next_reply,
                                history_before: orch_msg_id,
                                target: resolved.target.clone(),
                                launcher: resolved.launcher.clone(),
                                orchestrator_target: orch_target.clone(),
                                orchestrator_launcher: orch_launcher.clone(),
                                dynamic_target: true,
                                orchestrator_hops: run.orchestrator_hops + 1,
                                text: body,
                                dictated: false,
                                instructions: run_context.instructions.clone(),
                                turn_instructions: run_context.turn_instructions.clone(),
                                parallel_context: run_context.parallel_context.clone(),
                                assume_intent: run_context.assume_intent,
                                adjustment: true,
                            };
                            let prev_queries = run.orchestrator_queries;
                            let countdown_cancelled = run.countdown_cancelled;
                            s.subagent_approvals.cancel_for_task(
                                id,
                                task_id,
                                "Orchestrator switched this task to another subagent.",
                            );
                            run.adjust(replacement, countdown_cancelled);
                            run.orchestrator_queries = prev_queries;
                            Some(next_reply)
                        }
                        Err(e) => {
                            tracing::error!("Cannot switch subagent during live query: {e}");
                            None
                        }
                    }
                } else {
                    None
                }
            };
            if let Some(next_reply) = switched {
                if let Ok(chat) = find(&s, id) {
                    announce(&s, &chat);
                }
                s.push_log(
                    "orchestrator",
                    "info",
                    format!(
                        "Live query on task {} switched subagent to {target_desc}",
                        &task_id.to_string()[..6]
                    ),
                );
                return Ok(Json(json!({
                    "action": "switched",
                    "target": resolved.target,
                    "message_id": next_reply,
                    "orchestrator_target": orch_target,
                    "queries_remaining": queries_remaining,
                })));
            }
        }
        return escalate_live_query(
            &s,
            id,
            task_id,
            message_id,
            &chat_title,
            &req,
            question,
            Some(
                "Main agent could not switch subagents safely and escalated this to you."
                    .to_string(),
            ),
            &orch_target,
            queries_remaining,
        );
    }
    if let Some(rest) = trimmed.strip_prefix(&escalate_marker) {
        let note = rest.trim();
        let reason = if note.is_empty() {
            "Main agent escalated this decision to you.".to_string()
        } else {
            note.to_string()
        };
        return escalate_live_query(
            &s,
            id,
            task_id,
            message_id,
            &chat_title,
            &req,
            question,
            Some(reason),
            &orch_target,
            queries_remaining,
        );
    }
    if !safe_directive(trimmed) {
        return escalate_live_query(
            &s,
            id,
            task_id,
            message_id,
            &chat_title,
            &req,
            question,
            Some("Main agent escalated this decision to you for confirmation.".to_string()),
            &orch_target,
            queries_remaining,
        );
    }
    s.push_log(
        "orchestrator",
        "info",
        format!(
            "Subagent query on task {} -> answer",
            &task_id.to_string()[..6]
        ),
    );
    Ok(Json(json!({
        "action": "answer",
        "answer": trimmed,
        "orchestrator_target": orch_target,
        "queries_remaining": queries_remaining,
    })))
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
    if chat.archived {
        return Err(bad("Restore this context before changing its settings"));
    }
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
                let _ = run.stop_signal.send(true);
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
        "[ACE Assumed Intent — ON ({mins} min auto-proceed timeout)]\n\
         Infer the user's practical goal from this request and previous behaviour in this chat (repeated explicit choices, corrections, follow-ups; newer instructions win; ignore suggestions, schedules, auto-replies, and silence). Do explicitly requested work now. On failure reports, include repair and verification in estimates, apply a safe reversible fix within permissions, and verify—while respecting diagnosis only, status only, read-only, and planning requests.\n\
         For an unstated next step or choice, briefly state the assumption and emit one ```ace-ui decision card (or clarify card for multiple questions) with an alternative, marking one option \"recommended\":true with a short \"recommended_summary\" (action, target, limits). Stop before taking the inferred action: ACE runs a {mins}-minute countdown (auto-proceed or auto-approval countdown; user can proceed, reply, snooze, or cancel; never start a separate timer). If evidence is missing or conflicting, omit \"recommended\".\n\
         Apply Assumed Intent to approval requests too: execute exact actions already authorized (e.g. an explicit request to build and install a specific update on a named device covers verify; check queued/completed installs on follow-ups; build or status alone never authorizes install). Otherwise set requires_approval:true on the decision card. Never expand scope, bypass safeguards, or recommend persistent or automatic-update grants."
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
    let mut runs = s.chat_runs.lock();
    let prev = find(&s, id)?;
    if prev.archived {
        return Err(bad("Restore this context before changing its settings"));
    }
    s.store.set_assumed_intent(id, &cfg).map_err(internal)?;
    if !cfg.enabled {
        cancel_future_countdowns(&mut runs, id);
        if let Some(pending) = prev.pending_clarification
            && !s
                .store
                .timed_approval(id, pending.message_id)
                .map_err(internal)?
        {
            s.store
                .mark_needs_input(id, pending.message_id)
                .map_err(internal)?;
        }
    }
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

#[derive(Deserialize, Default)]
struct CountdownRequest {
    message_id: Option<i64>,
    minutes: Option<u16>,
}

// Legacy clients can still control ordinary timers. An approved action
// always requires a control tied to the message the user actually saw.
fn countdown(chat: &Chat, message: Option<i64>) -> Result<&PendingClarification, Error> {
    chat.pending_clarification
        .as_ref()
        .filter(|p| message.map_or(!p.approved, |m| m == p.message_id))
        .ok_or_else(|| err(StatusCode::CONFLICT, "This countdown is no longer active."))
}

async fn assumed_intent_snooze(
    State(s): App,
    Path(id): Path<Uuid>,
    body: Option<Json<CountdownRequest>>,
) -> Result<Json<Chat>, Error> {
    let req = body.unwrap_or_default().0;
    let mins = req.minutes.unwrap_or(15).clamp(1, 120);
    let extra = assumed_intent_duration(mins);
    let max_cap = chrono::Duration::seconds(24 * 60 * assumed_intent_unit_secs());
    let _guard = s.chat_runs.lock();
    countdown(&find(&s, id)?, req.message_id)?;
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

async fn assumed_intent_cancel(
    State(s): App,
    Path(id): Path<Uuid>,
    body: Option<Json<CountdownRequest>>,
) -> Result<Json<Chat>, Error> {
    let _guard = s.chat_runs.lock();
    let pending = countdown(&find(&s, id)?, body.and_then(|b| b.message_id))?.clone();
    s.store
        .set_pending_clarification(id, None)
        .map_err(internal)?;
    if !s
        .store
        .timed_approval(id, pending.message_id)
        .map_err(internal)?
    {
        s.store
            .mark_needs_input(id, pending.message_id)
            .map_err(internal)?;
    }
    let chat = find(&s, id)?;
    announce(&s, &chat);
    Ok(Json(chat))
}

async fn assumed_intent_proceed(
    State(s): App,
    Path(id): Path<Uuid>,
    body: Option<Json<CountdownRequest>>,
) -> Result<Json<Value>, Error> {
    let mut runs = s.chat_runs.lock();
    let chat = find(&s, id)?;
    let pending = countdown(&chat, body.and_then(|b| b.message_id))?.clone();
    let origin = Origin::Clarification {
        approved: pending.approved,
    };
    let req = Send::proceed(&s, id, &chat, pending)?;
    let result = dispatch_locked(s.clone(), id, req, origin, &mut runs)?;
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
            if chat.archived || !chat.assumed_intent.as_ref().is_some_and(|ai| ai.enabled) {
                continue;
            }
            let unit = assumed_intent_unit_secs().max(1);
            let rem_secs = (pending.proceed_at - now).num_seconds().max(1);
            let minutes_left = ((rem_secs + unit - 1) / unit).clamp(1, 5) as u16;
            let title = Some(chat.title.trim().to_string()).filter(|t| !t.is_empty());
            let task_id = s
                .store
                .task_for_reply(chat_id, pending.message_id)
                .ok()
                .flatten();
            let _ = s.events.send(ServerEvent::ChatAssumedIntentReminder {
                chat_id,
                message_id: pending.message_id,
                task_id,
                title: title.clone(),
                summary: pending.summary.clone(),
                minutes_left,
                proceed_at: pending.proceed_at,
            });
            notify_desktop_reminder(
                task_id.unwrap_or(chat_id),
                title.as_deref(),
                &pending.summary,
                minutes_left,
            );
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
        if chat.archived {
            continue;
        }
        let pending_msg_id = pending.message_id;
        if !chat.assumed_intent.as_ref().is_some_and(|ai| ai.enabled) {
            if !s
                .store
                .timed_approval(chat_id, pending_msg_id)
                .unwrap_or(false)
            {
                let _ = s.store.mark_needs_input(chat_id, pending_msg_id);
            }
            if let Ok(updated) = find(s, chat_id) {
                announce(s, &updated);
            }
            continue;
        }
        tracing::info!(
            "Assumed intent timeout reached for chat {chat_id}; auto-proceeding with recommended choice"
        );
        let origin = Origin::Clarification {
            approved: pending.approved,
        };
        if let Err((_, err_json)) = Send::proceed(s, chat_id, &chat, pending)
            .and_then(|req| dispatch_locked(Arc::clone(s), chat_id, req, origin, &mut runs))
        {
            tracing::warn!(
                "Assumed intent auto-proceed skipped for chat {chat_id}: {}",
                err_json.0
            );
            if !s
                .store
                .timed_approval(chat_id, pending_msg_id)
                .unwrap_or(false)
            {
                let _ = s.store.mark_needs_input(chat_id, pending_msg_id);
            }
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

// Only a single, visible recommendation can select an action. Comparison
// scores and pre-filled form values do not express an intent to proceed.
fn is_recommendation(opt: &Value) -> bool {
    opt["recommended"] == true
        || opt
            .as_str()
            .or_else(|| opt["label"].as_str())
            .or_else(|| opt["value"].as_str())
            .is_some_and(|s| s.to_ascii_lowercase().contains("(recommended)"))
}

fn recommended_option(options: &[Value]) -> Option<&Value> {
    let mut marked = options.iter().filter(|opt| is_recommendation(opt));
    let best = marked.next()?;
    marked.next().is_none().then_some(best)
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

fn has_invalid_requires_approval(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_invalid_requires_approval),
        Value::Object(fields) => {
            fields
                .get("requires_approval")
                .is_some_and(|v| !v.is_boolean())
                || fields.values().any(has_invalid_requires_approval)
        }
        _ => false,
    }
}

fn card_requires_approval(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(card_requires_approval),
        Value::Object(fields) => {
            fields.get("requires_approval").is_some_and(|v| v == true)
                || fields.values().any(card_requires_approval)
        }
        _ => false,
    }
}

fn grants_persistent_permission(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    lower.contains("always allow") || (lower.contains("automatic") && lower.contains("updates"))
}

fn needs_approval(raw: &str, blocks: &[Value]) -> bool {
    fn marked(value: &Value) -> bool {
        match value {
            Value::Array(items) => items.iter().any(marked),
            Value::Object(fields) => {
                fields.get("requires_approval").is_some_and(|v| v != false)
                    || fields.values().any(marked)
            }
            _ => false,
        }
    }
    if blocks.iter().any(marked) {
        return true;
    }
    if grants_persistent_permission(raw) {
        return true;
    }
    raw.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "install"
                    | "reinstall"
                    | "uninstall"
                    | "installation"
                    | "deploy"
                    | "deployment"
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

// Keep the status question fallback independent of inference. Echo only a simple
// target supplied in the current question. Never select one from history.
fn install_offer(request: &str, choices: &intent::Choices) -> String {
    let question = request.trim_end_matches(['?', '.', ' ']);
    let lower = question.to_ascii_lowercase();
    let device = lower
        .split_once(" on ")
        .map(|(_, name)| {
            name.strip_prefix("my ")
                .or_else(|| name.strip_prefix("the "))
                .unwrap_or(name)
        })
        .map(|name| &question[question.len() - name.len()..])
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 40
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_".contains(c))
        });
    let (label, target) = match device {
        Some(name) => (format!("your {name}"), format!("my {name}")),
        None => (
            "the requested device".into(),
            "the device I asked about".into(),
        ),
    };
    let title = format!("Install the update on {label}?");
    let mut card = json!({
        "kind":"decision","requires_approval":true,"title":title,
        "options":[
            {"name":"Install the update","prompt":format!("Install the update we just discussed on {target} and verify it. Build first if needed.")},
            {"name":"Leave it as is","prompt":format!("Leave the current installation on {target} unchanged.")}
        ]
    });
    if device.is_some() {
        let install = &mut card["options"][0];
        install["requires_approval"] = json!(true);
        install["summary"] = install["prompt"].clone();
    }
    if device.is_some()
        && let Some((name, times)) = choices.card_choice(&title)
        && let Some(options) = card["options"].as_array_mut()
        && let Some(option) = options.iter_mut().find(|opt| opt["name"] == name)
    {
        option["recommended"] = json!(true);
        option["recommended_summary"] = option["prompt"].clone();
        card["summary"] = json!(format!(
            "Based on your last {times} choices for this question."
        ));
    }
    format!("\n\n```ace-ui\n{card}\n```")
}

fn needs_credentials_or_secret(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "api key",
        "api_key",
        "secret key",
        "access token",
        "auth token",
        "credential",
        "two-factor",
        "2fa",
        "one-time code",
        "otp",
        "sign in",
        "log in",
        "login required",
        "authenticate",
        "ssh key",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn mentions_destructive_action(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| matches!(word, "delete" | "push" | "commit" | "erase" | "overwrite"))
    {
        return true;
    }
    [
        "drop table",
        "drop database",
        "rm -rf",
        "wipe",
        "format disk",
        "destructive",
        "irreversible",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn looks_like_subagent_blocker(raw: &str) -> bool {
    if asks_for_input(raw) {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    if lower
        .match_indices("blocked:")
        .any(|(pos, _)| !lower[..pos].ends_with(char::is_alphanumeric))
    {
        return true;
    }
    [
        "cannot proceed without",
        "can't proceed without",
        "need clarification",
        "needs clarification",
        "need your input",
        "waiting for clarification",
        "permission denied",
        "approval denied",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn needs_user_response(reply: &str) -> bool {
    looks_like_subagent_blocker(reply)
        || (reply.contains('?') && requires_user_escalation("", reply, &[], None))
}

fn safe_directive(text: &str) -> bool {
    !text.is_empty()
        && !text.contains("[[ACE_")
        && !text.contains("```ace-")
        && !looks_like_subagent_blocker(text)
        && !requires_user_escalation("", text, &[], None)
}

fn requires_user_escalation(
    request: &str,
    reply: &str,
    blocks: &[Value],
    chat: Option<&Chat>,
) -> bool {
    if needs_approval(reply, blocks)
        || needs_credentials_or_secret(reply)
        || mentions_destructive_action(reply)
    {
        return true;
    }
    if blocks.iter().any(|b| b["kind"] == "loop_launch") {
        return true;
    }
    if chat.is_some_and(|c| c.loop_config.is_some()) {
        return true;
    }
    if missing_install_offer(request, reply) {
        return true;
    }
    false
}

// Sidebar only. A question can need the user even without a recommendation
// or when Assumed Intent is off. This classification never arms a timer.
fn asks_for_input(text: &str) -> bool {
    if !text.contains("```") {
        let last = text
            .trim_end()
            .lines()
            .next_back()
            .unwrap_or("")
            .to_ascii_lowercase();
        return looks_like_plaintext_clarification(text)
            || (last.ends_with('?')
                && [
                    "can you confirm",
                    "could you confirm",
                    "may i ",
                    "can i proceed",
                    "do you approve",
                ]
                .iter()
                .any(|prefix| last.starts_with(prefix)));
    }
    extract_ace_ui_blocks(text)
        .iter()
        .any(|card| match card["kind"].as_str() {
            Some("decision") => card["options"].as_array().is_some_and(|o| !o.is_empty()),
            Some("clarify") => card["questions"].as_array().is_some_and(|q| !q.is_empty()),
            Some("plan") => true,
            _ => false,
        })
}

fn decision_option_name(opt: &Value) -> Option<&str> {
    opt.as_str()
        .or_else(|| opt["name"].as_str())
        .or_else(|| opt["title"].as_str())
        .or_else(|| opt["label"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn decision_option_summary<'a>(
    opt: &'a Value,
    block: &'a Value,
    allow_recommended: bool,
) -> Option<&'a str> {
    let non_empty = |v: &'a Value| v.as_str().map(str::trim).filter(|s| !s.is_empty());
    if allow_recommended
        && let Some(s) = non_empty(&opt["recommended_summary"])
            .or_else(|| non_empty(&block["recommended_summary"]))
    {
        return Some(s);
    }
    non_empty(&opt["summary"]).or_else(|| non_empty(&opt["description"]))
}

fn extract_pending_clarification(
    reply_text: &str,
    message_id: i64,
    timeout_minutes: u16,
    now: chrono::DateTime<Utc>,
) -> Option<PendingClarification> {
    if grants_persistent_permission(reply_text) || needs_credentials_or_secret(reply_text) {
        return None;
    }
    let proceed_at = now + assumed_intent_duration(timeout_minutes);
    let blocks = extract_ace_ui_blocks(reply_text);
    if blocks.iter().any(has_invalid_requires_approval)
        || (mentions_destructive_action(reply_text) && !blocks.iter().any(card_requires_approval))
    {
        return None;
    }
    match blocks.as_slice() {
        [block] if block["kind"] == "decision" => {
            let options = block["options"].as_array()?;
            let is_approval_card = card_requires_approval(block);
            if !is_approval_card && needs_approval(reply_text, &blocks) {
                return None;
            }
            let best = if is_approval_card {
                recommended_option(options).filter(|opt| opt["recommended"] == true)?
            } else {
                recommended_option(options)?
            };
            let name = decision_option_name(best)?;
            if is_approval_card {
                let title = block["title"].as_str()?.trim();
                if title.is_empty() {
                    return None;
                }
                // Derive the approval continuation strictly from the visible card,
                // never from hidden button prompts.
                let summary = decision_option_summary(best, block, true).unwrap_or("");
                let any_opt_approval = options.iter().any(|o| o["requires_approval"] == true);
                let approved = best["requires_approval"] == true
                    || (block["requires_approval"] == true && !any_opt_approval);
                let action = format!("{title}\n{name}\n{summary}");
                if action.len() > MAX_MESSAGE_BYTES - 128 || action.contains('\0') {
                    return None;
                }
                return Some(PendingClarification {
                    message_id,
                    approved,
                    recommended_answer: format!(
                        "Assumed intent (auto-proceeded after timeout with no reply)\n{}",
                        action.trim_end()
                    ),
                    summary: truncate_chars(if summary.is_empty() { name } else { summary }, 120),
                    proceed_at,
                });
            }
            // The button prompt can contain extra instructions. Only resume
            // with the choice and action the user could see during the timer.
            let action = decision_option_summary(best, block, best["recommended"] == true);
            let (answer, summary) = match action {
                Some(action) => (format!("go with {name}. {action}"), action.to_owned()),
                None => (format!("go with {name}."), name.to_owned()),
            };
            Some(PendingClarification {
                message_id,
                approved: false,
                recommended_answer: format!(
                    "Assumed intent (auto-proceeded after timeout with no reply): {answer}"
                ),
                summary: truncate_chars(&summary, 120),
                proceed_at,
            })
        }
        [block] if block["kind"] == "clarify" => {
            if needs_approval(reply_text, &blocks) {
                return None;
            }
            let mut answers = Vec::new();
            let mut labels = Vec::new();
            for (idx, q) in block["questions"].as_array()?.iter().enumerate() {
                if !matches!(q["type"].as_str(), None | Some("choice" | "multi")) {
                    return None;
                }
                let best = recommended_option(q["options"].as_array()?)?;
                let choice = best
                    .as_str()
                    .or_else(|| best["label"].as_str())
                    .or_else(|| best["value"].as_str())?
                    .trim();
                if choice.is_empty() {
                    return None;
                }
                let label = q["label"]
                    .as_str()
                    .or_else(|| q["question"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Question {}", idx + 1));
                answers.push(format!("- {label}: {choice}"));
                labels.push(choice);
            }
            if answers.is_empty() {
                return None;
            }
            let summary = block["recommended_summary"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| labels.join(" · "));
            Some(PendingClarification {
                message_id,
                approved: false,
                recommended_answer: format!(
                    "Assumed intent (auto-proceeded after timeout with no reply): {summary}\n{}",
                    answers.join("\n")
                ),
                summary: truncate_chars(&summary, 120),
                proceed_at,
            })
        }
        [] if !reply_text.contains("```") && looks_like_plaintext_clarification(reply_text) => {
            if needs_approval(reply_text, &blocks) {
                return None;
            }
            let line = reply_text
                .lines()
                .map(str::trim)
                .find(|l| l.to_ascii_lowercase().contains("i recommend "))?;
            let summary = strip_markdown_inline(line);
            Some(PendingClarification {
                message_id,
                approved: false,
                recommended_answer: format!(
                    "Assumed intent (auto-proceeded after timeout with no reply): {summary}"
                ),
                summary: truncate_chars(&summary, 120),
                proceed_at,
            })
        }
        _ => None,
    }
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
        .unwrap_or("(unset — recommend one if appropriate)");
    let budget = if lc.infinite {
        "infinite (until breaker or stop)".to_string()
    } else {
        format!("max {} iterations", lc.max_iterations.unwrap_or(8))
    };
    format!(
        "[ACE Context Loop Setup]\n\
         Autonomous `{method}` loop selected (methodology=`{method_key}`, verify_command=`{verify}`, budget={budget}, iteration_timeout_minutes={timeout}, adversarial_review={rev}, isolate_worktree={iso}).\n\
         Keep iteration_timeout_minutes unless asked to change it (1–{max_timeout} whole minutes or null for default; independent of inactivity/verify limits). Do not start long implementation work in this setup turn:\n\
         1. If essential details (verify command, acceptance criteria, scope, cap) are missing, emit a concise ```ace-ui `clarify` card (question types: `choice` with optional `allow_custom:true`, `multi`, `text`, `toggle`).\n\
         2. Once clear, emit a ready-to-launch card:\n\
         ```ace-ui\n\
         {{\"kind\":\"loop_launch\",\"title\":\"Ready to start {method} Loop\",\"summary\":\"What the loop will do and verify.\",\"config\":{{\"name\":\"Short loop name\",\"goal\":\"Concrete goal\",\"methodology\":\"{method_key}\",\"verify_command\":\"<command or null>\",\"infinite\":{inf},\"max_iterations\":{max_i},\"iteration_timeout_minutes\":{timeout},\"adversarial_review\":{rev},\"isolate_worktree\":{iso}}}}}\n\
         ```",
        method = methodology_label(lc.methodology),
        method_key = serde_json::to_string(&lc.methodology)
            .unwrap_or_else(|_| "\"ralph_perpetual\"".into())
            .trim_matches('"'),
        verify = verify,
        budget = budget,
        timeout = json!(lc.iteration_timeout_minutes),
        max_timeout = ace_protocol::MAX_ITERATION_TIMEOUT_MINUTES,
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
    if chat.archived {
        return Err(bad("Restore this context before changing its settings"));
    }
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
    let hints = hints.trim();
    if hints.is_empty() {
        return String::new();
    }
    format!(
        "\n\n[ACE Assumed Intent — loop] Use these repeated originating-chat choices for routine details (newer overrides older; verify progress and continue independent work if blocked; respect denials; never infer permission or expand scope):\n{hints}"
    )
}

fn context_loop_config(
    lc: &ChatLoopConfig,
    name: String,
    goal: String,
    workspace_path: String,
    target: ChatTarget,
) -> PerpetualLoopConfig {
    PerpetualLoopConfig {
        name,
        goal,
        workspace_path,
        target,
        methodology: lc.methodology,
        verify_command: lc.verify_command.clone(),
        infinite: lc.infinite,
        max_iterations: lc.max_iterations,
        iteration_timeout_minutes: lc.iteration_timeout_minutes,
        breaker_threshold: lc.breaker_threshold,
        context_hygiene_pct: 68,
        adversarial_review: lc.adversarial_review,
        cooldown_secs: lc.cooldown_secs,
        isolate_worktree: lc.isolate_worktree,
    }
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
    if chat.archived {
        return Err(bad("Restore this context before starting a loop"));
    }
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
            iteration_timeout_minutes: None,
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

    let cfg = context_loop_config(&lc, name, goal, workspace, chat.target.clone());
    let lp = start_context_loop(&s, id, cfg)?;
    lc.active_loop_id = Some(lp.id);
    s.store.set_chat_loop(id, Some(&lc)).map_err(internal)?;
    chat.loop_config = Some(lc);
    announce(&s, &chat);
    Ok(Json(json!({ "loop": lp, "chat": chat })))
}

#[derive(Deserialize)]
struct StepRange {
    first: usize,
    last: usize,
}

async fn tool_output(
    State(s): App,
    Path((id, message)): Path<(Uuid, i64)>,
    Query(range): Query<StepRange>,
) -> Result<Json<Vec<(usize, String)>>, Error> {
    Ok(Json(
        s.store
            .tool_outputs(id, message, range.first, range.last)
            .map_err(internal)?,
    ))
}

// Subscribe while holding the same lock that publishes handoffs and checks.
// Recheck after each change because one main reply can become several workers.
// Waiting for any one of them is sufficient since all must finish.
async fn wait_for_request(s: &AppState, chat: Uuid, request: Uuid) {
    loop {
        let pending = s.chat_runs.lock().iter().find_map(|((id, _), run)| {
            (*id == chat
                && (*run.request.borrow() == request
                    || run
                        .follow_up
                        .as_ref()
                        .is_some_and(|q| q.request_id == request)))
            .then(|| run.request.subscribe())
        });
        let Some(mut pending) = pending else { return };
        let _ = pending.changed().await;
    }
}

async fn context_tasks(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, Error> {
    find(&s, id)?;
    const LIMIT: usize = 40;
    let tasks = s
        .store
        .context_tasks(id, page.before, page.task_id, LIMIT + 1)
        .map_err(internal)?;
    let next = (tasks.len() > LIMIT).then(|| tasks[LIMIT - 1].id);
    let items: Vec<_> = tasks
        .into_iter()
        .enumerate()
        .filter(|(i, t)| *i < LIMIT || t.status == ReplyStatus::Running || t.needs_input)
        .map(|(_, t)| t)
        .collect();
    Ok(Json(json!({ "items": items, "before": next })))
}

async fn history(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(page): Query<Page>,
) -> Result<Response, Error> {
    find(&s, id)?;
    if page.wait_ms > 0 {
        let request = page
            .request_id
            .ok_or_else(|| bad("Waiting requires a request ID"))?;
        // Stay below the CLI's HTTP timeout. Renewal only needs another
        // idempotent history read, never another send.
        let limit = std::time::Duration::from_millis(page.wait_ms.min(20_000));
        if tokio::time::timeout(limit, wait_for_request(&s, id, request))
            .await
            .is_err()
        {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
    }
    let mut messages = s
        .store
        .filtered_messages_window(id, page.before, page.after, page.request_id, page.task_id)
        .map_err(internal)?;
    let runs = s.chat_runs.lock();
    for msg in &mut messages {
        if msg.status == ReplyStatus::Running
            && let Some(run) = runs
                .get(&(id, RunId::for_reply(msg.task_id, msg.id)))
                .or_else(|| {
                    runs.iter()
                        .find_map(|((cid, _), r)| (*cid == id && r.message == msg.id).then_some(r))
                })
            && run.message == msg.id
        {
            msg.activity = run.activity;
            if let Some((reply, status)) = run.adjustment
                && reply == msg.id
            {
                msg.adjustment = Some(status);
            }
        }
    }
    drop(runs);
    Ok(Json(messages).into_response())
}
#[derive(Deserialize)]
struct UserSend {
    #[serde(flatten)]
    turn: Send,
    queue_after_message_id: Option<i64>,
}

async fn send(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<UserSend>,
) -> Result<Json<Value>, Error> {
    let result = dispatch_locked(
        s.clone(),
        id,
        req.turn,
        Origin::User(req.queue_after_message_id),
        &mut s.chat_runs.lock(),
    )?;
    Ok(Json(result))
}

async fn voice_turn(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(mut req): Json<UserSend>,
) -> Result<Json<Value>, Error> {
    req.turn.dictated = true;
    let result = dispatch_locked(
        s.clone(),
        id,
        req.turn,
        Origin::Voice(req.queue_after_message_id),
        &mut s.chat_runs.lock(),
    )?;
    Ok(Json(result))
}

enum Origin<'a> {
    User(Option<i64>),
    Voice(Option<i64>),
    Clarification { approved: bool },
    Schedule(&'a ace_core::store::Schedule),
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
    origin: Origin<'_>,
    runs: &mut Workers,
) -> Result<Value, Error> {
    let user_send = matches!(origin, Origin::User(_) | Origin::Voice(_));
    let queue_after = match origin {
        Origin::User(after) | Origin::Voice(after) => after,
        _ => None,
    };
    let Send {
        workspace_id,
        target,
        request_id,
        text: raw_text,
        answer_to,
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
        let mut seen = std::collections::HashSet::new();
        let tasks: Vec<_> = passes
            .iter()
            .filter(|m| m.role == "assistant")
            .filter_map(|m| m.task_id)
            .filter(|task| seen.insert(*task))
            .collect();
        match tasks.as_slice() {
            [] => {}
            [task] => result["task_id"] = json!(task),
            _ => result["task_ids"] = json!(tasks),
        }
        return Ok(result);
    }
    let orch_launcher = installed(&s, &target)?;
    let c = find(&s, id)?;
    if c.archived {
        return Err(bad("Restore this context before sending messages"));
    }
    check_workspace(&s, &c, workspace_id)?;
    let approved = matches!(origin, Origin::Clarification { approved: true });
    let clarification = matches!(origin, Origin::Clarification { .. });
    if let Some(message) = answer_to {
        // The same lock protects timed approvals and save_turn's consumption
        // of this question. An idempotent retry already returned above.
        let unavailable = || {
            err(
                StatusCode::CONFLICT,
                "This decision is no longer available. Review the latest reply.",
            )
        };
        let (body, open) = s
            .store
            .card_reply(id, message, task_id)
            .map_err(internal)?
            .ok_or_else(unavailable)?;
        let legacy_timed = s.store.timed_approval(id, message).map_err(internal)?;
        if new_task
            || (!open
                && !(approved && legacy_timed)
                && (legacy_timed || needs_approval("", &extract_ace_ui_blocks(&body))))
        {
            return Err(unavailable());
        }
    }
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
    if queue_after.is_some()
        && (task_id.is_none() || replace_message_id.is_some() || answer_to.is_some())
    {
        return Err(bad(
            "Queue an update for one running task without replacing it or answering a decision.",
        ));
    }
    if new_task && (task_id.is_some() || replace_message_id.is_some()) {
        return Err(bad("Choose a new task or an existing task."));
    }
    let active = runs
        .iter()
        .filter(|((chat, _), run)| *chat == id && run.cancel.is_some());
    let explicit_task = task_id.is_some();
    let (task_id, new_task) = if user_send && task_id.is_none() && !new_task && answer_to.is_none()
    {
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
    // Only the scheduler may override a chat's agent. Explicit adjustments
    // stay with that running worker and its original permission settings.
    let scheduled_agent = match origin {
        Origin::Schedule(job) => job.run_target.as_ref(),
        _ => None,
    };
    let subagent_target = scheduled_agent
        .or_else(|| {
            running
                .filter(|r| {
                    r.orchestrator_target == target
                        && ((explicit_task && r.pinned_agent()) || r.dynamic_target)
                })
                .map(|r| &r.target)
        })
        .unwrap_or_else(|| c.effective_subagent_target())
        .clone();
    if let Some(message) = replace_message_id.or(queue_after)
        && running.is_none_or(|r| r.message != message)
    {
        return Err(err(
            StatusCode::CONFLICT,
            "This task has changed. Review the latest reply before resending.",
        ));
    }
    if let Some(run) = running {
        if !user_send || run.cancel.is_none() || (run.updates.is_closed() && !run.consulting) {
            return Err(err(
                StatusCode::CONFLICT,
                "This task is changing. Try again in a moment.",
            ));
        }
        if run.target != subagent_target {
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
        if run.follow_up.is_some() {
            return Err(err(
                StatusCode::CONFLICT,
                "An update is already queued. Cancel it in Tasks before sending another.",
            ));
        }
        // A separate reviewer must never receive an instruction addressed
        // to the original worker (and a one-shot review must not be killed).
        let live = cli::supports_steering(&subagent_target)
            && (!run.checking || run.target == run.orchestrator_target);
        let can_queue = !live
            && !run.consulting
            && run.waiting_approval.is_none()
            && !run.has_pending_adjustment()
            && answer_to.is_none();
        if queue_after.is_some() && !can_queue {
            return Err(err(
                StatusCode::CONFLICT,
                "This task can no longer queue an update. Review its latest status.",
            ));
        }
        if !live && replace_message_id.is_none() && queue_after.is_none() {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error":"This task cannot take a live update. Choose how to send the change.",
                    "replace_message_id":run.message,"can_queue":can_queue,"task_id":task_id,"subject":truncate_chars(&run.subject,96)
                })),
            ));
        }
    } else if active.count() >= MAX_ACTIVE {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "Eight tasks are running. Stop a task before starting another.",
        ));
    }
    let adjusts = running
        .filter(|_| queue_after.is_none())
        .map(|run| run.message);
    let running_dynamic = running.is_some_and(|run| run.dynamic_target);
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
    let main_reply = user_send && !new_task && task_id.is_none() && answer_to.is_none();
    let mut answers_input = (user_send || clarification) && !new_task && queue_after.is_none();
    let mut answer_to = answer_to;
    if let Some(pending) = &c.pending_clarification
        && queue_after.is_none()
        && !new_task
        && answer_to.is_none_or(|message| message == pending.message_id)
        && (task_id.is_none()
            || s.store
                .task_for_reply(id, pending.message_id)
                .map_err(internal)?
                == task_id)
    {
        s.store
            .set_pending_clarification(id, None)
            .map_err(internal)?;
        // When this countdown is at least as recent as any open needs_input prompt,
        // clear only this timed message's marker and leave older unrelated prompts open.
        // If a newer needs_input exists — or if this countdown belongs to an approval card
        // interrupted by an untargeted free-text message — keep answer_to as None so
        // approval cards remain open for manual choice or dismissal instead of collapsing
        // as "Answered".
        let pending_requires_approval = pending.approved
            || c.pending_inputs
                .iter()
                .any(|p| p.message_id == pending.message_id && p.requires_approval);
        if answer_to.is_some()
            || (!pending_requires_approval
                && c.pending_inputs
                    .first()
                    .is_none_or(|latest| latest.message_id <= pending.message_id))
        {
            answer_to = Some(pending.message_id);
        }
        answers_input = true;
    }
    let mut instructions = String::new();
    let mut turn_instructions = String::new();
    let assumed_intent = c.assumed_intent.as_ref().filter(|ai| ai.enabled);
    if let Some(ai) = assumed_intent {
        match origin {
            Origin::User(_) | Origin::Voice(_) => instructions.push_str(&format_assumed_intent_prompt(ai)),
            Origin::Clarification { approved: true } => turn_instructions.push_str(
                "[ACE Assumed Intent — approved]\nUser proceeded or let the timeout elapse on the displayed approval choice below. Verify the action, target, conditions, and permissions still apply (ignore hidden button prompts). If anything changed or needs more permission, stop and ask; otherwise execute once, verify, and report without starting another countdown.",
            ),
            Origin::Clarification { approved: false } => turn_instructions.push_str(
                "[ACE Assumed Intent — continuation]\nGrants no new permissions. Recheck the request, state, and constraints; execute the displayed choice within scope, verify, and report. Do not repeat completed work or ask again. If it no longer applies or needs approval, stop and explain.",
            ),
            Origin::Schedule(_) => {}
        }
    }
    // One approval can resume its task, never launch a new autonomous loop.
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
        && !approved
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
                        answers_input,
                        answer_to,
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
            let cfg = context_loop_config(
                &next_lc,
                name.clone(),
                text.to_string(),
                dir.display().to_string(),
                target.clone(),
            );
            let lp = match start_context_loop(&s, id, cfg) {
                Ok(lp) => lp,
                Err(e) => {
                    if s.store
                        .finish_reply(reply, ReplyStatus::Failed, Some("Could not start the loop"))
                        .is_ok()
                    {
                        announce_workspace_unread(&s, &c);
                    }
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
                    "iteration_timeout_minutes": next_lc.iteration_timeout_minutes,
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
                task_id: None,
                status: ReplyStatus::Completed,
                is_check: false,
                turn_done: true,
                needs_input: false,
                requires_approval: false,
                title,
                summary: Some(format!(
                    "Started {} loop.",
                    methodology_label(next_lc.methodology)
                )),
                failure_verdict: None,
            });
            if let Some(ref ch) = updated_chat {
                announce(&s, ch);
                announce_workspace_unread(&s, ch);
            }
            return Ok(json!({"message_id": reply, "loop_id": lp.id}));
        }
        if lc.clarify_before_run {
            if !instructions.is_empty() {
                instructions.push_str("\n\n");
            }
            instructions.push_str(&format_loop_prompt_instructions(lc));
        }
    }
    // Keep this separate from an explicit new_task. Automatic routing must
    // preserve the usual handling of replies, corrections and decisions.
    let routable = user_send
        && task_id.is_none()
        && !new_task
        && answer_to.is_none()
        && c.pending_clarification.is_none()
        && c.attention != Some(ace_protocol::ChatAttention::NeedsInput)
        && c.loop_config.is_none();
    let voice_chat = matches!(origin, Origin::Voice(_)) && routable && c.pending_inputs.is_empty();
    let fast_task = routable
        && !voice_chat
        && !runs.keys().any(|(chat, _)| *chat == id)
        && routing::single_workflow(text);
    let existing_task = task_id;
    // Swarm controls how a worker does its job. Once a worker is running,
    // the main chat still needs to distinguish answers from independent work.
    let route_to_active = routable
        && runs.iter().any(|((chat, key), run)| {
            *chat == id && matches!(key, RunId::Task(_)) && run.cancel.is_some()
        });
    let delegate = new_task
        || fast_task
        || (scheduled_agent.unwrap_or(&target).options.swarm && !route_to_active)
        || (c.loop_config.is_some() && !approved);
    let task_id = task_id.or_else(|| delegate.then(Uuid::new_v4));
    // A heartbeat runs in the main thread. It can use a different agent for
    // this turn without changing the parent target guarded by save_turn.
    let (run_target, run_launcher) = if task_id.is_some() || scheduled_agent.is_some() {
        let l = if subagent_target == target {
            orch_launcher.clone()
        } else {
            installed(&s, &subagent_target)?
        };
        (subagent_target.clone(), l)
    } else {
        // Do not ask the provider to spawn its own helpers while the main
        // chat is deciding where this message belongs. Workers keep Swarm.
        let mut main_target = target.clone();
        if route_to_active {
            main_target.options.swarm = false;
        }
        (main_target, orch_launcher.clone())
    };
    let reply = s
        .store
        .save_turn(
            id,
            &target,
            request_id,
            text,
            Assignment {
                task_id,
                new_task: existing_task.is_none() && task_id.is_some(),
                adjusts,
                queue_after,
                dictated,
                answers_input,
                answer_to,
                worker_target: (run_target != target).then(|| run_target.clone()),
            },
        )
        .map_err(internal)?;
    if main_reply && assumed_intent.is_some() {
        cancel_future_countdowns(runs, id);
    }
    let mut routes = if user_send && task_id.is_none() && answer_to.is_none() {
        routing::options_for(runs, id, &subagent_target, &target, text)
    } else {
        routing::Options {
            worker_target: Some(subagent_target),
            ..Default::default()
        }
    };
    // Decisions, possible adjustments, explicit tasks and loops retain
    // the full routing prompt even when captured by the microphone.
    routes.voice_chat = voice_chat && task_id.is_none() && routes.active.is_empty();
    routes.announce_handoff = matches!(origin, Origin::Voice(_));
    let task = Task {
        request_id,
        routes,
        id: task_id,
        reply,
        history_before: reply,
        target: run_target,
        launcher: run_launcher,
        orchestrator_target: target,
        orchestrator_launcher: orch_launcher,
        dynamic_target: running_dynamic,
        orchestrator_hops: 0,
        text: text.into(),
        dictated,
        instructions,
        turn_instructions,
        parallel_context: String::new(),
        assume_intent: user_send && assumed_intent.is_some(),
        adjustment: adjusts.is_some(),
    };
    if let Some(run) = runs.get_mut(&(id, RunId::for_reply(task_id, reply))) {
        if queue_after.is_some() {
            let mut queued = task;
            queued.turn_instructions.push_str("This follow-up was queued before the previous reply arrived. Use the completed work, avoid repeating actions, and do not treat it as an answer or approval for a later question.");
            run.follow_up = Some(queued);
        } else {
            if let Some(tid) = task_id {
                run.close_user_query(&s, id, tid);
            }
            run.adjust(task, false);
        }
    } else {
        let schedule = match origin {
            Origin::Schedule(job) => Some(ScheduledRun {
                id: job.id,
                pinned_agent: job.run_target.is_some(),
            }),
            _ => None,
        };
        start_task(&s, id, dir, task, runs, schedule, false);
    }
    if let Ok(chat) = find(&s, id) {
        announce(&s, &chat)
    }
    let mut result = json!({"message_id":reply});
    if let Some(task) = task_id {
        if queue_after.is_some() {
            result["queued"] = json!(true);
        } else if matches!(origin, Origin::Voice(_)) {
            announce_voice_plan(&s, id, request_id, reply, None, adjusts.is_some());
        }
        result["task_id"] = json!(task);
        result["adjusts"] = json!(adjusts);
    }
    Ok(result)
}

fn announce_voice_plan(
    s: &AppState,
    chat_id: Uuid,
    request_id: Uuid,
    message_id: i64,
    plan: Option<String>,
    adjusting: bool,
) {
    let text = plan.unwrap_or_else(|| {
        if adjusting {
            "I’ve passed your change to the running task.".into()
        } else {
            "I’ll take that on in the background.".into()
        }
    });
    let _ = s.events.send(ServerEvent::ChatVoicePlan {
        chat_id,
        request_id,
        message_id,
        text,
    });
}

// A queued message and its predecessor share one task. Refresh both clients
// without issuing a second completion notification or clearing the active pass.
fn announce_pass(
    s: &AppState,
    id: Uuid,
    task: &Task,
    message_id: i64,
    status: ReplyStatus,
    is_check: bool,
) {
    let _ = s.events.send(ServerEvent::ChatFinished {
        chat_id: id,
        task_id: task.id,
        message_id,
        status,
        is_check,
        turn_done: false,
        needs_input: false,
        requires_approval: false,
        title: None,
        summary: None,
        failure_verdict: None,
    });
    if let Ok(chat) = find(s, id) {
        announce(s, &chat);
    }
}

fn skip_follow_up(s: &AppState, id: Uuid, task: &Task, reason: &str) {
    if let Err(e) = s
        .store
        .finish_reply(task.reply, ReplyStatus::Skipped, Some(reason))
    {
        tracing::error!("Cannot save skipped update: {e}");
    }
    announce_pass(s, id, task, task.reply, ReplyStatus::Skipped, false);
}

fn start_task(
    s: &Arc<AppState>,
    id: Uuid,
    dir: PathBuf,
    task: Task,
    runs: &mut Workers,
    schedule: Option<ScheduledRun>,
    countdown_cancelled: bool,
) {
    let (tx, rx) = oneshot::channel();
    let (updates, input) = mpsc::channel(1);
    let (stop_signal, _) = watch::channel(false);
    let (idle_paused, _) = watch::channel(false);
    let (restart_signal, _) = watch::channel(false);
    let key = (id, RunId::for_reply(task.id, task.reply));
    // A replacement is a fresh process. Preserve the original objective and
    // report the restart without implying the old process accepted the change.
    let previous = runs.get(&key).filter(|_| task.adjustment);
    let subject = previous
        .map(|run| run.subject.clone())
        .unwrap_or_else(|| task_subject(&task.text, 1024));
    let adjustment = task.adjustment.then(|| {
        let adjustment = AdjustmentStatus::Restarting;
        let _ = s.events.send(ServerEvent::ChatAdjustment {
            chat_id: id,
            message_id: task.reply,
            adjustment,
        });
        (task.reply, adjustment)
    });
    runs.insert(
        key,
        Run {
            request: watch::channel(task.request_id).0,
            message: task.reply,
            schedule,
            countdown_cancelled,
            activity: None,
            checking: false,
            consulting: false,
            waiting_approval: None,
            routing_question: None,
            team: Default::default(),
            #[cfg(unix)]
            browser: None,
            target: task.target.clone(),
            orchestrator_target: task.orchestrator_target.clone(),
            orchestrator_launcher: task.orchestrator_launcher.clone(),
            dynamic_target: task.dynamic_target,
            context: RunContext {
                instructions: task.instructions.clone(),
                turn_instructions: task.turn_instructions.clone(),
                parallel_context: task.parallel_context.clone(),
                assume_intent: task.assume_intent,
            },
            dir: dir.clone(),
            orchestrator_queries: 0,
            orchestrator_hops: task.orchestrator_hops,
            subject,
            adjustment,
            cancel: Some(tx),
            stop_signal,
            idle_paused,
            restart_signal,
            updates,
            pending: None,
            in_flight: None,
            follow_up: None,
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
    let main_run = runs
        .get(&main)
        .ok_or_else(|| anyhow::anyhow!("Task stopped"))?;
    let (schedule, pinned_agent, countdown_cancelled) = (
        main_run.schedule,
        main_run.pinned_agent(),
        main_run.countdown_cancelled,
    );
    let chat = find(s, id).map_err(|(_, err)| {
        anyhow::anyhow!("{}", err.0["error"].as_str().unwrap_or("Chat not found"))
    })?;
    let worker_target = task
        .routes
        .worker_target
        .take()
        .ok_or_else(|| anyhow::anyhow!("Missing subagent settings."))?;
    // A pinned heartbeat must delegate to the same reviewed agent.
    let valid_worker = if pinned_agent {
        chat.target == task.orchestrator_target && main_run.target == worker_target
    } else {
        chat.effective_subagent_target() == &worker_target
    };
    anyhow::ensure!(
        valid_worker,
        "Subagent settings changed during routing. Review the destination before resending."
    );
    let worker_launcher = if worker_target == task.orchestrator_target {
        task.orchestrator_launcher.clone()
    } else {
        installed(s, &worker_target).map_err(|(_, err)| {
            anyhow::anyhow!(
                "{}",
                err.0["error"]
                    .as_str()
                    .unwrap_or("Subagent provider unavailable")
            )
        })?
    };
    // Speak only after the handoff is committed. The generated sentence is
    // presentation only, never a worker prompt, destination or approval.
    let (destination, spoken) = if task.routes.voice_chat {
        (
            routing::Destination::Tasks(vec![(task.text.as_str(), None)]),
            Some(routing::voice_plan(plan)?),
        )
    } else {
        (task.routes.resolve(plan, &task.text)?, None)
    };
    let mut scopes = match destination {
        routing::Destination::Adjust {
            task: worker,
            message: expected,
            target: choice,
        } => {
            let (current_target, worker_pinned, was_dynamic) = {
                let run = runs
                    .get(&(id, RunId::Task(worker)))
                    .filter(|r| {
                        r.message == expected
                            && r.cancel.is_some()
                            && !r.checking
                            && r.waiting_approval.is_none_or(|question| {
                                task.routes.questions.get(&worker) == Some(&question)
                            })
                            && (!r.updates.is_closed() || r.consulting)
                            && r.orchestrator_target == task.orchestrator_target
                            && r.pending.is_none()
                            && r.in_flight.is_none()
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "The task changed during routing. Review it before resending."
                        )
                    })?;
                (run.target.clone(), run.pinned_agent(), run.dynamic_target)
            };
            let (dest_target, dest_launcher, is_dynamic) = if let Some(choice) = choice {
                anyhow::ensure!(
                    !worker_pinned && !pinned_agent,
                    "Pinned scheduled tasks cannot switch agents."
                );
                let resolved = targets::resolve_target_choice(
                    s,
                    &worker_target,
                    worker_launcher.as_ref(),
                    &choice,
                )?;
                (resolved.target, resolved.launcher, true)
            } else {
                let launcher = if current_target == worker_target {
                    worker_launcher.clone()
                } else if current_target == task.orchestrator_target {
                    task.orchestrator_launcher.clone()
                } else {
                    installed(s, &current_target).map_err(|(_, err)| {
                        anyhow::anyhow!(
                            "{}",
                            err.0["error"]
                                .as_str()
                                .unwrap_or("Subagent provider unavailable")
                        )
                    })?
                };
                (current_target, launcher, was_dynamic)
            };
            s.store.delegate_turn(
                id,
                task.reply,
                &[(worker, &task.text)],
                Some(expected),
                Some(&dest_target),
            )?;
            let run = runs
                .get_mut(&(id, RunId::Task(worker)))
                .ok_or_else(|| anyhow::anyhow!("Task stopped"))?;
            task.id = Some(worker);
            task.target = dest_target;
            task.launcher = dest_launcher;
            task.dynamic_target = is_dynamic;
            task.adjustment = true;
            if task.routes.announce_handoff {
                announce_voice_plan(s, id, task.request_id, task.reply, None, true);
            }
            run.close_user_query(s, id, worker);
            run.adjust(task, countdown_cancelled);
            runs.remove(&main);
            return Ok(());
        }
        routing::Destination::Tasks(parts) => parts,
    };
    if scopes.len() > routing::capacity(runs, id, true) {
        let first_choice = scopes.into_iter().next().and_then(|(_, choice)| choice);
        scopes = vec![(&task.text, first_choice)];
    }
    let mut resolved_parts = Vec::with_capacity(scopes.len());
    for (scope, choice) in &scopes {
        let (part_target, part_launcher, is_dynamic) = if let Some(choice) = choice {
            anyhow::ensure!(
                !pinned_agent,
                "Pinned scheduled turns cannot override the agent."
            );
            let resolved = targets::resolve_target_choice(
                s,
                &worker_target,
                worker_launcher.as_ref(),
                choice,
            )?;
            (resolved.target, resolved.launcher, true)
        } else {
            (worker_target.clone(), worker_launcher.clone(), false)
        };
        resolved_parts.push((
            Uuid::new_v4(),
            *scope,
            part_target,
            part_launcher,
            is_dynamic,
        ));
    }
    let db_parts: Vec<(Uuid, &str, Option<&ChatTarget>)> = resolved_parts
        .iter()
        .map(|(worker, scope, part_target, _, _)| (*worker, *scope, Some(part_target)))
        .collect();
    let replies = s
        .store
        .delegate_turn_with_targets(id, task.reply, &db_parts, None)?;
    if task.routes.announce_handoff {
        announce_voice_plan(s, id, task.request_id, task.reply, spoken, false);
    }
    runs.remove(&main);
    let total = resolved_parts.len();
    for (i, ((worker, scope, part_target, part_launcher, is_dynamic), reply)) in
        resolved_parts.into_iter().zip(replies).enumerate()
    {
        let parallel_context = if total > 1 {
            let siblings = scopes
                .iter()
                .enumerate()
                .filter_map(|(j, (s, _))| (i != j).then_some(*s))
                .collect::<Vec<_>>();
            format!(
                "[ACE parallel work] Only handle the current user message below. Other subagents own these parts of the same request (context only): {}. Respect shared constraints; do not repeat their work or change their files.",
                json!(siblings)
            )
        } else {
            String::new()
        };
        let delegated = Task {
            request_id: task.request_id,
            routes: Default::default(),
            id: Some(worker),
            reply,
            history_before: task.history_before,
            target: part_target,
            launcher: part_launcher,
            orchestrator_target: task.orchestrator_target.clone(),
            orchestrator_launcher: task.orchestrator_launcher.clone(),
            dynamic_target: is_dynamic,
            orchestrator_hops: 0,
            text: scope.into(),
            dictated: task.dictated,
            instructions: task.instructions.clone(),
            turn_instructions: task.turn_instructions.clone(),
            parallel_context,
            assume_intent: task.assume_intent,
            adjustment: false,
        };
        start_task(
            s,
            id,
            dir.to_path_buf(),
            delegated,
            runs,
            schedule,
            countdown_cancelled,
        );
    }
    Ok(())
}

enum PassKind {
    Initial,
    Continuation {
        prompt: String,
    },
    Check {
        prompt: String,
        send_back_marker: Option<String>,
        is_failure_check: bool,
        false_negative_marker: Option<String>,
        confirmed_failure_marker: Option<String>,
        retry_attempt: u8,
    },
}

enum ConsultationPlan {
    AnswerBlocker {
        tid: Uuid,
        chat_title: String,
        active_tasks: Vec<String>,
        request: String,
        targets_hint: Option<String>,
        pinned_agent: bool,
        stop_rx: watch::Receiver<bool>,
    },
    LimitFallback {
        tid: Uuid,
        chat_title: String,
        active_tasks: Vec<String>,
        request: String,
        failed_target_desc: String,
        failure_error: String,
        targets_hint: String,
        stop_rx: watch::Receiver<bool>,
    },
}

enum ConsultationOutcome {
    AnswerBlocker {
        tid: Uuid,
        answer_marker: String,
        pinned_agent: bool,
        decision: anyhow::Result<Option<String>>,
    },
    LimitFallback {
        tid: Uuid,
        switch_marker: String,
        failed_target_desc: String,
        failure_error: String,
        decision: anyhow::Result<Option<String>>,
    },
}

fn should_check_failure(error: Option<&str>, had_progress: bool) -> bool {
    let Some(raw) = error.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if ace_agents::memory::memory_error(raw) {
        return false;
    }
    let lower = raw.to_ascii_lowercase();

    // Never auto-check explicit permission, sandbox, policy, security,
    // auth, configuration, startup, or stop/adjustment errors.
    const NON_RECOVERABLE: &[&str] = &[
        "permission denied",
        "permission expired",
        "reviewed antigravity file link",
        "outside the sandbox",
        "single file target",
        "unique allow once",
        "waiting for permission",
        "read-only consultation",
        "headless sessions cannot request approval",
        "disallowed control or formatting characters",
        "antigravity blocked ",
        "needs sign-in",
        "needs a fresh login",
        "authentication_failed",
        "invalid api key",
        "invalid_api_key",
        "unauthorized",
        "401 ",
        "forbidden",
        "403 ",
        "does not support the selected",
        "did not apply the selected",
        "does not offer",
        "must support acp",
        "unsupported agent mode",
        "unsupported thinking level",
        "invalid model id",
        "not a chat agent",
        "agent changed or became unavailable",
        "is disabled",
        "permission mode",
        "pinned scheduled",
        "missing workspace",
        "utf-8 workspace",
        "missing antigravity session",
        "could not complete initialize",
        "could not complete session/",
        "stopped before accepting this adjustment",
        "task stopped",
        "could not resume the worker",
        "could not safely continue after review",
        "routing response too long",
        "orchestrator review instructions too long",
    ];
    if NON_RECOVERABLE.iter().any(|p| lower.contains(p)) {
        return false;
    }

    // Ambiguous turn/tool completion, API/stream drops, or silence-timeout failures
    // where work may already be completed, still running, or safe to retry once.
    const ALWAYS_CHECKABLE: &[&str] = &[
        "could not verify the target of this antigravity tool request",
        "exceeded the 8 kib review limit",
        "antigravity acp failed during the turn",
        "antigravity stopped before completing the turn",
        "antigravity returned an empty response",
        "antigravity reported an executor failure",
        "too many active antigravity tools",
        "antigravity timed out after ",
        "agent timed out after ",
        "agent did not exit after ",
        "timed out",
        "timeout",
        "deadline exceeded",
        "etimedout",
        "no answer",
        "no response",
        "seconds of silence",
        "minutes of silence",
        "stream disconnected",
        "stream closed",
        "stream ended",
        "stream interrupted",
        "stream error",
        "connection reset",
        "connection closed",
        "connection aborted",
        "broken pipe",
        "unexpected eof",
        "socket hang up",
        "econnreset",
        "bad gateway",
        "gateway timeout",
        "502 ",
        "504 ",
        "internal server error",
    ];
    if ALWAYS_CHECKABLE.iter().any(|p| lower.contains(p)) {
        return true;
    }

    // Generic transport drops or non-zero exits qualify only when the pass
    // had already recorded tool activity or streamed partial output.
    if !had_progress {
        return false;
    }
    const PROGRESS_CHECKABLE: &[&str] = &[
        "antigravity acp closed unexpectedly",
        "antigravity stopped reading acp messages",
        "codex app server closed before the reply finished",
        "codex: ",
        "agent exited without an answer",
        "agent exited (",
        "agent reported a failure",
        "antigravity failed.",
        "api error",
        "request failed",
        "turn failed",
    ];
    PROGRESS_CHECKABLE.iter().any(|p| lower.contains(p))
}

/// Conservative fallback verdict when a post-failure reviewer omits explicit
/// verdict markers. Defaults to `ConfirmedFailure` unless the reply clearly
/// confirms verified completion without unresolved failure or blocker language.
fn infer_failure_verdict(raw: &str) -> FailureVerdict {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("```ace-ui") || trimmed.contains("```ace-loop") {
        return FailureVerdict::ConfirmedFailure;
    }
    let mut lower = trimmed.to_ascii_lowercase();
    for benign in [
        "no remaining",
        "none remaining",
        "no outstanding",
        "no open",
        "no blocking",
        "no failed",
        "no failing",
        "no error",
        "no errors",
        "no issue",
        "no issues",
        "no blocker",
        "no blockers",
        "no further work",
        "no additional work",
        "zero errors",
        "zero failures",
        "0 errors",
        "0 failed",
        "without error",
        "without errors",
        "despite the reported failure",
        "despite the failure",
        "despite the error",
        "despite the timeout",
        "reported failure was a false negative",
        "was a false negative",
        "false negative",
    ] {
        lower = lower.replace(benign, " ");
    }
    const UNRESOLVED: &[&str] = &[
        "blocked",
        "incomplete",
        "not finished",
        "not complete",
        "failed",
        "failing",
        "failure",
        "error",
        "manual action",
        "action required",
        "remaining work",
        "outstanding work",
        "outstanding issue",
        "needs permission",
        "need permission",
        "needs input",
        "need input",
        "needs approval",
        "need approval",
        "credentials",
        "login",
        "sign-in",
        "sign in",
        "unable to",
        "could not",
        "couldn't",
        "cannot",
        "can't",
        "did not",
        "didn't",
        "unverified",
        "denied",
    ];
    if UNRESOLVED.iter().any(|needle| lower.contains(needle)) {
        return FailureVerdict::ConfirmedFailure;
    }
    const COMPLETE: &[&str] = &[
        "verified",
        "passed",
        "completed",
        "complete",
        "succeeded",
        "successfully",
        "already exist",
        "already finished",
        "already completed",
        "already succeeded",
    ];
    if COMPLETE.iter().any(|needle| lower.contains(needle))
        || trimmed.to_ascii_lowercase().contains("false negative")
    {
        FailureVerdict::FalseNegative
    } else {
        FailureVerdict::ConfirmedFailure
    }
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
            request_id,
            mut routes,
            id: task_id,
            reply,
            history_before,
            mut target,
            mut launcher,
            orchestrator_target,
            orchestrator_launcher,
            mut dynamic_target,
            mut orchestrator_hops,
            text,
            dictated,
            instructions,
            turn_instructions,
            parallel_context,
            assume_intent,
            adjustment,
        } = task;
        let key = (id, RunId::for_reply(task_id, reply));
        let preferences_for = |enabled, before| {
            if enabled {
                match s.store.intent_history(id, task_id, before) {
                    Ok(turns) => intent::patterns(&turns),
                    Err(e) => {
                        tracing::warn!("Could not load Assumed Intent choices: {e}");
                        intent::Choices::default()
                    }
                }
            } else {
                intent::Choices::default()
            }
        };
        let mut preferences = preferences_for(assume_intent, history_before);
        let mut latest_request_text = text.clone();
        let mut latest_history_before = history_before;
        let mut latest_dictated = dictated;
        let mut latest_instructions = instructions.clone();
        let mut latest_turn_instructions = turn_instructions.clone();
        let mut latest_parallel_context = parallel_context.clone();
        let mut latest_assume_intent = assume_intent;
        let mut failure_checks: u8 = 0;
        let mut next = Some((reply, PassKind::Initial, rx, input));
        while let Some((mut message, kind, mut rx, mut updates)) = next.take() {
            // Different profiles can have different privileges. Recompute on each
            // pass so target switches keep reviewer isolation accurate.
            let separate_reviewer = orchestrator_target != target;
            let review_target = if separate_reviewer {
                cli::read_only_target(&orchestrator_target, orchestrator_launcher.as_ref())
            } else {
                orchestrator_target.clone()
            };
            let mut is_check = matches!(kind, PassKind::Check { .. });
            let (
                send_back_marker,
                is_failure_check,
                false_negative_marker,
                confirmed_failure_marker,
                retry_attempt,
            ) = match &kind {
                PassKind::Check {
                    send_back_marker,
                    is_failure_check,
                    false_negative_marker,
                    confirmed_failure_marker,
                    retry_attempt,
                    ..
                } => (
                    send_back_marker.clone(),
                    *is_failure_check,
                    false_negative_marker.clone(),
                    confirmed_failure_marker.clone(),
                    *retry_attempt,
                ),
                _ => (None, false, None, None, 0),
            };
            let pass_target = if is_check { &review_target } else { &target };
            let pass_launcher = if is_check {
                orchestrator_launcher.as_ref()
            } else {
                launcher.as_ref()
            };
            let mut offset = 0;
            let mut preview_buf = String::new();
            let mut summary = String::new();
            let mut activity_history = cli::ActivityHistory::default();
            let mut reply_buf = String::new();
            let mut reply_truncated = false;
            let mut has_content = false;
            let mut has_ace_ui = false;
            let mut ui_tail = String::new();
            let mut prompt = String::new();
            let mut latest_adjustment = None;
            let handoff = (task_id.is_none() && matches!(kind, PassKind::Initial))
                .then(|| format!("[[ACE_DELEGATE_{}]]", Uuid::new_v4().simple()));
            let mut prefix = String::new();
            let mut check_prefix = String::new();
            let mut check_header_done = false;
            let mut resolved_verdict: Option<FailureVerdict> = None;
            let mut reported_tokens = None;
            let result = async {
                let (idle_paused, mut restart_rx, pinned_agent, team_session) = {
                    let runs = s.chat_runs.lock();
                    match runs.get(&key) {
                        Some(run) => (
                            Some(run.idle_paused.subscribe()),
                            Some(run.restart_signal.subscribe()),
                            run.pinned_agent(),
                            task_id.filter(|_| !is_check).map(|_| run.team.session),
                        ),
                        None => (None, None, false, None),
                    }
                };
                // Queue before loading history or resolving the provider. A
                // launcher may be disabled or replaced while memory is low.
                let workload = ace_protocol::Workload::Chat { chat_id: id, task_id, message_id: message };
                let permit = tokio::select! {
                    biased;
                    _ = &mut rx => return Ok(ReplyStatus::Stopped),
                    Some(()) = updates.recv(), if !cli::supports_steering(pass_target) => return Ok(ReplyStatus::Stopped),
                    _ = async {
                        if let Some(signal) = &mut restart_rx {
                            let _ = signal.wait_for(|&restart| restart).await;
                        }
                    } => return Ok(ReplyStatus::Stopped),
                    permit = ace_agents::memory::Permit::acquire(workload) => permit,
                };
                anyhow::ensure!(
                    installed(&s, pass_target).is_ok_and(|now| now.as_ref() == pass_launcher),
                    "Agent changed or became unavailable. Check the selection and retry."
                );
                prompt = match kind {
                    PassKind::Check { prompt: p, .. } | PassKind::Continuation { prompt: p } => p,
                    PassKind::Initial => {
                        let history = if routes.voice_chat {
                            s.store.context_before_budget(id, task_id, latest_history_before, 8192)?
                        } else {
                            s.store.context_before(id, task_id, latest_history_before)?
                        };
                        let pref_summary = preferences.summary();
                        let msg = if adjustment {
                            format!("This adjusts your interrupted task. Continue its original goal with the change below. Check the current state first and avoid repeating completed actions.\n\n{latest_request_text}")
                        } else {
                            latest_request_text.clone()
                        };
                        match &handoff {
                            Some(marker) => {
                                let subjects = routes.active.iter().map(|r| r.2.as_str()).collect::<Vec<_>>();
                                let targets_hint = if !pinned_agent {
                                    let baseline = routes.worker_target.as_ref().unwrap_or(&target);
                                    let baseline_launcher = if *baseline == target {
                                        launcher.clone()
                                    } else {
                                        installed(&s, baseline).ok().flatten()
                                    };
                                    targets::available_targets_hint(
                                        &s,
                                        baseline,
                                        baseline_launcher.as_ref(),
                                    )
                                } else {
                                    None
                                };
                                routes.targets_hint = targets_hint.clone();
                                let notes = [
                                    pref_summary.as_str(),
                                    routes.context.as_str(),
                                    latest_turn_instructions.as_str(),
                                ];
                                let ctx = cli::PromptContext {
                                    history: &history,
                                    chat_instructions: &latest_instructions,
                                    turn_notes: &notes,
                                    text: &msg,
                                    dictated: latest_dictated,
                                };
                                if routes.voice_chat {
                                    cli::voice_prompt(&ctx, marker)
                                } else {
                                    cli::main_prompt_with_targets(
                                        &ctx,
                                        marker,
                                        &subjects,
                                        routes.capacity,
                                        targets_hint.as_deref(),
                                    )
                                }
                            }
                            None => {
                                let notes = [
                                    pref_summary.as_str(),
                                    latest_turn_instructions.as_str(),
                                    latest_parallel_context.as_str(),
                                ];
                                let ctx = cli::PromptContext {
                                    history: &history,
                                    chat_instructions: &latest_instructions,
                                    turn_notes: &notes,
                                    text: &msg,
                                    dictated: latest_dictated,
                                };
                                cli::task_prompt(&ctx)
                            }
                        }
                    }
                };
                let state = s.clone();
                let voice_target = if routes.voice_chat {
                    cli::voice_target(pass_target, pass_launcher).await
                } else {
                    None
                };
                cli::run(
                    permit,
                    cli::Session {
                        port: s.port,
                        permissions: if is_check && separate_reviewer {
                            cli::permissions::Permissions::deny_all()
                        } else {
                            s.permissions.clone()
                        },
                        source: cli::permissions::Source::Chat {
                            chat_id: id, task_id, message_id: message,
                            title: find(&s, id).map(|c| c.title).unwrap_or_default(),
                        },
                        context: id,
                        task: task_id,
                        team_session,
                        updates,
                        idle_paused,
                        fallback_target: voice_target.is_some().then(|| pass_target.clone()),
                        restart: restart_rx,
                        take_update: Box::new(move || {
                            state.chat_runs.lock().get_mut(&key)
                                .ok_or_else(|| anyhow::anyhow!("Task stopped"))?
                                .take_update()
                        }),
                    },
                    voice_target.as_ref().unwrap_or(pass_target),
                    pass_launcher,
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
                            cli::Output::Tokens(total) => {
                                reported_tokens = u32::try_from(total).ok();
                                return Ok(());
                            }
                            cli::Output::Response(separator) => {
                                if task_id.is_some() && run.message == message && offset > 0 {
                                    let snapshot = activity_history.response(offset);
                                    s.store.set_task_progress(message, &snapshot, None)?;
                                    response = Some(snapshot);
                                }
                                separator
                            }
                            cli::Output::Summary(part) => {
                                // Snapshot per reply so reconnects and late events are idempotent.
                                const MAX_SUMMARY: usize = 64 * 1024;
                                if task_id.is_some() && run.message == message && summary.len() + 2 < MAX_SUMMARY {
                                    if !summary.is_empty() {
                                        summary.push_str("\n\n");
                                    }
                                    let take = part.floor_char_boundary(part.len().min(MAX_SUMMARY - summary.len()));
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
                                        let (snapshot, output) = activity_history.record_at(event, offset, summary.encode_utf16().count());
                                        s.store.set_task_progress(message, &snapshot, output)?;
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
                                // A newer change may already be queued for this task.
                                if run.message == message {
                                    let adjustment = AdjustmentStatus::Accepted;
                                    run.adjustment = Some((message, adjustment));
                                    let _ = s.events.send(ServerEvent::ChatAdjustment {
                                        chat_id: id,
                                        message_id: message,
                                        adjustment,
                                    });
                                }
                                latest_adjustment = Some(adjusted);
                                is_check = false;
                                offset = 0;
                                preview_buf.clear();
                                summary.clear();
                                activity_history = cli::ActivityHistory::default();
                                reply_buf.clear();
                                reply_truncated = false;
                                has_content = false;
                                has_ace_ui = false;
                                ui_tail.clear();
                                check_prefix.clear();
                                return Ok(());
                            }
                            cli::Output::Text(text) => text,
                        };
                        // Output emitted before a steering acknowledgement belongs
                        // to the old pass, which is already sealed in history.
                        if run.message != message {
                            return Ok(());
                        }
                        // Providers can stream routing or orchestrator directives in chunks.
                        // Hold only a matching first token and stream normal replies immediately.
                        let text = if let Some(marker) = &handoff && offset == 0 {
                            prefix.push_str(text);
                            let candidate = prefix.trim_start();
                            if candidate.starts_with(marker) || marker.starts_with(candidate) {
                                anyhow::ensure!(prefix.len() <= 4096, "Routing response too long");
                                return Ok(());
                            }
                            prefix.as_str()
                        } else if is_check
                            && !check_header_done
                            && offset == 0
                            && (send_back_marker.is_some()
                                || false_negative_marker.is_some()
                                || confirmed_failure_marker.is_some())
                        {
                            check_prefix.push_str(text);
                            let candidate = check_prefix.trim_start();
                            if let Some(marker) = &send_back_marker
                                && candidate.starts_with(marker)
                            {
                                anyhow::ensure!(
                                    check_prefix.len() <= 32_768,
                                    "Orchestrator review instructions too long"
                                );
                                return Ok(());
                            }
                            if let Some(marker) = &false_negative_marker
                                && let Some(rest) = candidate.strip_prefix(marker)
                            {
                                resolved_verdict = Some(FailureVerdict::FalseNegative);
                                check_header_done = true;
                                check_prefix = rest.trim_start().to_owned();
                                if check_prefix.is_empty() {
                                    return Ok(());
                                }
                                check_prefix.as_str()
                            } else if let Some(marker) = &confirmed_failure_marker
                                && let Some(rest) = candidate.strip_prefix(marker)
                            {
                                resolved_verdict = Some(FailureVerdict::ConfirmedFailure);
                                check_header_done = true;
                                check_prefix = rest.trim_start().to_owned();
                                if check_prefix.is_empty() {
                                    return Ok(());
                                }
                                check_prefix.as_str()
                            } else if (candidate.is_empty() && check_prefix.len() <= 32)
                                || [
                                    send_back_marker.as_deref(),
                                    false_negative_marker.as_deref(),
                                    confirmed_failure_marker.as_deref(),
                                ]
                                .into_iter()
                                .flatten()
                                .any(|m| m.starts_with(candidate))
                            {
                                anyhow::ensure!(
                                    check_prefix.len() <= 32_768,
                                    "Orchestrator review instructions too long"
                                );
                                return Ok(());
                            } else {
                                check_header_done = true;
                                check_prefix.as_str()
                            }
                        } else if is_check
                            && check_header_done
                            && offset == 0
                            && resolved_verdict.is_some()
                        {
                            let trimmed = text.trim_start();
                            if trimmed.is_empty() {
                                return Ok(());
                            }
                            trimmed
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
                        has_content |= !text.trim().is_empty();
                        if !reply_truncated {
                            let take = text.floor_char_boundary(text.len().min(32_768 - reply_buf.len()));
                            reply_buf.push_str(&text[..take]);
                            reply_truncated = take < text.len();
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
            // Statistics are best-effort and must never fail a chat turn.
            if let Some(total) = reported_tokens
                && let Err(e) =
                    s.store
                        .record_chat_tokens(message, &pass_target.provider, total.into())
            {
                tracing::warn!("Could not save chat token count: {e}");
            }
            // An OOM can surface as an abrupt transport close with a partial
            // reply. Neither provider fallback nor failure checks should retry it.
            let exhausted = result.as_ref().is_err_and(|e| {
                e.is::<ace_agents::memory::Exhausted>()
                    || ace_agents::memory::memory_error(&e.to_string())
            });
            let (mut status, mut error) = match result {
                Ok(status) => (status, None),
                Err(e) => (ReplyStatus::Failed, Some(e.to_string())),
            };
            let limit_info = if status == ReplyStatus::Failed && !exhausted {
                let info = limits::classify_limit_error(
                    error.as_deref(),
                    (!reply_buf.is_empty()).then_some(reply_buf.as_str()),
                );
                if let Some(ref info) = info {
                    let snap = s.target_limits.record(pass_target, info);
                    s.push_log(
                        "limits",
                        "warn",
                        format!(
                            "Recorded {:?} cooldown ({}s) for {}",
                            snap.kind,
                            snap.remaining_secs,
                            targets::describe_target(pass_target)
                        ),
                    );
                }
                info
            } else {
                if status == ReplyStatus::Completed
                    && (has_content || !prefix.trim().is_empty() || !check_prefix.trim().is_empty())
                {
                    s.target_limits.clear(pass_target);
                }
                None
            };
            let consult_plan = {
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
                            request_id,
                            routes: std::mem::take(&mut routes),
                            id: None,
                            reply: message,
                            history_before: latest_history_before,
                            target: target.clone(),
                            launcher: launcher.clone(),
                            orchestrator_target: orchestrator_target.clone(),
                            orchestrator_launcher: orchestrator_launcher.clone(),
                            dynamic_target: false,
                            orchestrator_hops: 0,
                            text: latest_request_text.clone(),
                            dictated: latest_dictated,
                            instructions: latest_instructions.clone(),
                            turn_instructions: latest_turn_instructions.clone(),
                            parallel_context: latest_parallel_context.clone(),
                            assume_intent: latest_assume_intent,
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
                        has_content = true;
                        preview_buf = prefix;
                    }
                }
                let Some(run) = runs.get_mut(&key) else {
                    return;
                };
                if let Some(replacement) = run.unacknowledged() {
                    // A one-shot CLI has been cancelled and reaped, a live worker is
                    // switching targets, or a turn ended before acknowledging new input.
                    if run.cancel.is_some()
                        && !exhausted
                        && (!cli::supports_steering(pass_target)
                            || replacement.target != *pass_target
                            || status == ReplyStatus::Completed)
                    {
                        let (schedule, cancelled) = (run.schedule, run.countdown_cancelled);
                        start_task(&s, id, dir, replacement, &mut runs, schedule, cancelled);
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
                if let Some(tid) = task_id {
                    s.subagent_approvals
                        .cancel_for_task(id, tid, "Subagent pass ended.");
                } else if run.waiting_approval.is_some() {
                    s.subagent_approvals
                        .cancel_for_task(id, Uuid::nil(), "Main chat pass ended.");
                }
                run.invalidate_consultations();
                run.team = Default::default();
                if let Some(latest) = latest_adjustment.take() {
                    latest_request_text = latest.text;
                    latest_history_before = latest.history_before;
                    latest_dictated = latest.dictated;
                    latest_instructions = latest.instructions;
                    latest_turn_instructions = latest.turn_instructions;
                    if !latest.parallel_context.is_empty() {
                        latest_parallel_context = latest.parallel_context;
                    }
                    latest_assume_intent = latest.assume_intent;
                    preferences = preferences_for(latest_assume_intent, latest_history_before);
                }
                let current_chat = find(&s, id).ok();
                let baseline_target = current_chat
                    .as_ref()
                    .map(|c| c.effective_subagent_target().clone())
                    .unwrap_or_else(|| orchestrator_target.clone());
                let baseline_launcher = if baseline_target == orchestrator_target {
                    orchestrator_launcher.clone()
                } else if baseline_target == target {
                    launcher.clone()
                } else {
                    installed(&s, &baseline_target).ok().flatten()
                };
                // Branch A: Orchestrator-led Auto-check or Failure check requested continuation
                // (optionally switching to a different enabled, permission-capped target on subagents).
                if is_check
                    && offset == 0
                    && !check_prefix.is_empty()
                    && status == ReplyStatus::Completed
                    && run.cancel.is_some()
                {
                    let trimmed_check = check_prefix.trim_start();
                    if let Some(marker) = &send_back_marker
                        && let Some(rest) = trimmed_check.strip_prefix(marker)
                    {
                        let next_dispatch = if let Ok((maybe_choice, followup_instructions)) =
                            targets::parse_marker_directive(rest)
                            && safe_directive(followup_instructions)
                            && orchestrator_hops < MAX_ORCHESTRATOR_HOPS
                        {
                            if let Some(choice) = maybe_choice {
                                if task_id.is_some() && !run.pinned_agent() {
                                    targets::resolve_target_choice(
                                        &s,
                                        &baseline_target,
                                        baseline_launcher.as_ref(),
                                        &choice,
                                    )
                                    .ok()
                                    .map(|resolved| {
                                        let switched = resolved.target != target;
                                        (
                                            followup_instructions,
                                            resolved.target,
                                            resolved.launcher,
                                            switched,
                                        )
                                    })
                                } else {
                                    None
                                }
                            } else if installed(&s, &target).is_ok_and(|now| now == launcher) {
                                Some((
                                    followup_instructions,
                                    target.clone(),
                                    launcher.clone(),
                                    false,
                                ))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some((followup_instructions, next_target, next_launcher, switched)) =
                            next_dispatch
                        {
                            let retry_tag = if is_failure_check {
                                format!(" (retry {retry_attempt}/{MAX_FAILURE_CHECKS})")
                            } else {
                                String::new()
                            };
                            let review_note = if task_id.is_some() {
                                if switched {
                                    format!(
                                        "Orchestrator switched subagent to {} and sent it back to continue{retry_tag}:\n\n{followup_instructions}",
                                        targets::describe_target(&next_target)
                                    )
                                } else {
                                    format!(
                                        "Orchestrator sent subagent back to continue{retry_tag}:\n\n{followup_instructions}"
                                    )
                                }
                            } else if switched {
                                format!(
                                    "ACE switched the agent to {} and prompted it to continue{retry_tag}:\n\n{followup_instructions}",
                                    targets::describe_target(&next_target)
                                )
                            } else {
                                format!(
                                    "ACE checked the failure and prompted the agent to continue{retry_tag}:\n\n{followup_instructions}"
                                )
                            };
                            match s.store.continue_after_check(
                                id,
                                message,
                                task_id,
                                &next_target,
                                &review_note,
                            ) {
                                Ok(next_reply) => {
                                    target = next_target;
                                    launcher = next_launcher;
                                    if switched {
                                        dynamic_target = true;
                                        run.dynamic_target = true;
                                    }
                                    run.target = target.clone();
                                    orchestrator_hops += 1;
                                    run.orchestrator_hops = orchestrator_hops;
                                    let (tx, rx) = oneshot::channel();
                                    let (send_upd, input_upd) = mpsc::channel(1);
                                    run.cancel = Some(tx);
                                    run.checking = false;
                                    run.message = next_reply;
                                    run.activity = None;
                                    run.restart_signal = watch::channel(false).0;
                                    run.updates = send_upd;
                                    // Pass `message` (the just-completed check ID) as `before` so
                                    // history includes the worker's prior exchange without duplicating
                                    // the review text delivered right below in `cont_body`.
                                    let history = s
                                        .store
                                        .context_before(id, task_id, message)
                                        .unwrap_or_default();
                                    let pref_summary = preferences.summary();
                                    let cont_body = if is_failure_check {
                                        format!(
                                            "ACE verified the earlier failure/timeout on this request and is prompting you to continue or try again cleanly (attempt {retry_attempt}/{MAX_FAILURE_CHECKS}; the latest user request above still takes priority).\n\n\
                                             Failure-check instructions:\n{followup_instructions}\n\n\
                                             This check grants no permission. Respect all denials. Inspect current workspace state first, avoid repeating completed actions, finish only remaining authorized work, verify the result, and report concisely."
                                        )
                                    } else {
                                        format!(
                                            "Continue your task using the latest user request above (which takes priority) and the orchestrator's review below.\n\n\
                                             Orchestrator review & instructions:\n{followup_instructions}\n\n\
                                             This review grants no permission. Respect all denials. Inspect existing changes, complete only remaining authorized work, verify the result, and report concisely."
                                        )
                                    };
                                    let notes = [
                                        pref_summary.as_str(),
                                        latest_turn_instructions.as_str(),
                                        latest_parallel_context.as_str(),
                                    ];
                                    let cont_prompt = cli::task_prompt(&cli::PromptContext {
                                        history: &history,
                                        chat_instructions: &latest_instructions,
                                        turn_notes: &notes,
                                        text: &cont_body,
                                        dictated: false,
                                    });
                                    let scope_label = task_id
                                        .map(|tid| format!("task {}", &tid.to_string()[..6]))
                                        .unwrap_or_else(|| "main chat".to_string());
                                    s.push_log(
                                        "orchestrator",
                                        "info",
                                        format!(
                                            "{} sent {scope_label} back to {} (hop {orchestrator_hops}/{MAX_ORCHESTRATOR_HOPS})",
                                            if is_failure_check {
                                                "Failure check"
                                            } else {
                                                "Auto-check"
                                            },
                                            targets::describe_target(&target)
                                        ),
                                    );
                                    next = Some((
                                        next_reply,
                                        PassKind::Continuation {
                                            prompt: cont_prompt,
                                        },
                                        rx,
                                        input_upd,
                                    ));
                                }
                                Err(e) => {
                                    tracing::error!(
                                        "Cannot continue task after orchestrator check: {e}"
                                    );
                                    status = ReplyStatus::Failed;
                                    error =
                                        Some("Could not resume the worker after review.".into());
                                }
                            }
                        } else {
                            status = ReplyStatus::Failed;
                            error = Some("Could not safely continue after review. Check the worker's response and any required permissions.".into());
                        }
                    } else {
                        let remainder = if let Some(marker) = &false_negative_marker
                            && let Some(rest) = trimmed_check.strip_prefix(marker)
                        {
                            resolved_verdict = Some(FailureVerdict::FalseNegative);
                            rest.trim_start()
                        } else if let Some(marker) = &confirmed_failure_marker
                            && let Some(rest) = trimmed_check.strip_prefix(marker)
                        {
                            resolved_verdict = Some(FailureVerdict::ConfirmedFailure);
                            rest.trim_start()
                        } else {
                            check_prefix.as_str()
                        };
                        if !remainder.trim().is_empty()
                            && s.store.append_reply(message, remainder).is_ok()
                        {
                            offset = remainder.encode_utf16().count();
                            has_content = true;
                            let take = remainder.floor_char_boundary(remainder.len().min(1024));
                            preview_buf = remainder[..take].to_owned();
                            let rtake = remainder.floor_char_boundary(remainder.len().min(32_768));
                            reply_buf = remainder[..rtake].to_owned();
                            reply_truncated = rtake < remainder.len();
                            let _ = s.events.send(ServerEvent::ChatDelta {
                                chat_id: id,
                                message_id: message,
                                offset: 0,
                                text: remainder.into(),
                                progress: None,
                            });
                        }
                    }
                }
                if is_failure_check
                    && next.is_none()
                    && status == ReplyStatus::Completed
                    && !has_content
                    && let Some(verdict) = resolved_verdict
                {
                    let fallback = match verdict {
                        FailureVerdict::FalseNegative => {
                            "ACE checked the reported failure and verified that the requested work succeeded."
                        }
                        _ => {
                            "ACE checked the reported failure and confirmed it did not complete. Use Continue or Try again when ready."
                        }
                    };
                    if s.store.append_reply(message, fallback).is_ok() {
                        offset = fallback.encode_utf16().count();
                        has_content = true;
                        preview_buf = fallback.to_owned();
                        reply_buf = fallback.to_owned();
                        let _ = s.events.send(ServerEvent::ChatDelta {
                            chat_id: id,
                            message_id: message,
                            offset: 0,
                            text: fallback.into(),
                            progress: None,
                        });
                    }
                }
                if next.is_none() && status == ReplyStatus::Completed && !has_content {
                    status = ReplyStatus::Failed;
                    error =
                        Some("Agent exited without an answer. Check its login and model.".into());
                }
                // Only the original, successfully completed worker can release
                // its follow-up. Earlier text cannot answer a later decision.
                if let Some(mut queued) = run.follow_up.take() {
                    let reason = if status != ReplyStatus::Completed || is_failure_check {
                        "Update skipped because the task stopped or failed."
                    } else if next.is_some() {
                        "Update skipped because the review returned the task for more work."
                    } else if needs_user_response(&reply_buf)
                        || (reply_truncated
                            && !s
                                .store
                                .reply_tail(message)
                                .is_ok_and(|tail| !needs_user_response(&tail)))
                        || (has_ace_ui
                            && (reply_truncated
                                || extract_ace_ui_blocks(&reply_buf).iter().any(|card| {
                                    matches!(
                                        card["kind"].as_str(),
                                        Some("decision" | "clarify" | "loop_launch")
                                    ) || card_requires_approval(card)
                                })))
                    {
                        "Update skipped. Review the task’s question before sending it again."
                    } else if current_chat.as_ref().is_none_or(|c| {
                        c.archived
                            || c.target != queued.orchestrator_target
                            || (!run.dynamic_target
                                && !run.pinned_agent()
                                && c.effective_subagent_target() != &queued.target)
                            || (queued.assume_intent
                                && !c.assumed_intent.as_ref().is_some_and(|a| a.enabled))
                    }) {
                        "Update skipped because the task settings changed."
                    } else if let Err(e) = s.store.start_queued_turn(message, queued.reply) {
                        tracing::error!("Cannot start queued update: {e}");
                        "Could not start the queued update. Check the task before retrying."
                    } else {
                        let (schedule, cancelled) = (run.schedule, run.countdown_cancelled);
                        queued.parallel_context = latest_parallel_context;
                        announce_pass(&s, id, &queued, message, ReplyStatus::Completed, is_check);
                        start_task(&s, id, dir, queued, &mut runs, schedule, cancelled);
                        return;
                    };
                    // A later user instruction must also suppress any automatic
                    // countdown the earlier answer might otherwise start.
                    run.countdown_cancelled = true;
                    skip_follow_up(&s, id, &queued, reason);
                    run.request.send_modify(|_| {});
                }
                if !is_check
                    && status == ReplyStatus::Completed
                    && !has_ace_ui
                    && !reply_truncated
                    && missing_install_offer(&latest_request_text, &reply_buf)
                {
                    let offer = install_offer(&latest_request_text, &preferences);
                    if s.store.append_reply(message, &offer).is_ok() {
                        reply_buf.push_str(&offer);
                        has_ace_ui = true;
                    }
                }
                // Branch B: Subagent paused with a routine question or blocker — ask
                // the main-thread orchestrator if it can answer (and optionally switch
                // targets) and send the subagent back.
                let should_consult_orchestrator = next.is_none()
                    && !is_check
                    && status == ReplyStatus::Completed
                    && offset > 0
                    && run.cancel.is_some()
                    && task_id.is_some()
                    && orchestrator_hops < MAX_ORCHESTRATOR_HOPS
                    && !reply_truncated
                    && looks_like_subagent_blocker(&reply_buf)
                    && {
                        let blocks = extract_ace_ui_blocks(&reply_buf);
                        !requires_user_escalation(
                            &latest_request_text,
                            &reply_buf,
                            &blocks,
                            current_chat.as_ref(),
                        )
                    }
                    && installed(&s, &orchestrator_target)
                        .is_ok_and(|now| now == orchestrator_launcher);

                // Branch C: Subagent failed due to a rate/quota/capacity limit — ask
                // the main-thread orchestrator to pick an alternate enabled target.
                let should_fallback_limit = next.is_none()
                    && !should_consult_orchestrator
                    && !is_check
                    && status == ReplyStatus::Failed
                    && limit_info.is_some()
                    && run.cancel.is_some()
                    && task_id.is_some()
                    && !run.pinned_agent()
                    && orchestrator_hops < MAX_ORCHESTRATOR_HOPS
                    && installed(&s, &orchestrator_target)
                        .is_ok_and(|now| now == orchestrator_launcher)
                    && s.target_limits.active_for(&orchestrator_target).is_none()
                    && targets::has_alternate_target(
                        &s,
                        &baseline_target,
                        baseline_launcher.as_ref(),
                        &target,
                    );

                if (should_consult_orchestrator || should_fallback_limit)
                    && let Some(tid) = task_id
                {
                    let chat_title = current_chat
                        .as_ref()
                        .map(|c| c.title.clone())
                        .unwrap_or_default();
                    let stop_rx = run.stop_signal.subscribe();
                    let pinned_agent = run.pinned_agent();
                    // The main transcript omits adjusted replies. Include the
                    // original objective when the latest instruction is a correction.
                    let request = if run.adjustment.is_some() {
                        format!(
                            "Task history (abbreviated):\n{}\n\nLatest user instruction (takes priority):\n{latest_request_text}",
                            run.subject
                        )
                    } else {
                        latest_request_text.clone()
                    };
                    let targets_hint = (!pinned_agent)
                        .then(|| {
                            targets::available_targets_hint(
                                &s,
                                &baseline_target,
                                baseline_launcher.as_ref(),
                            )
                        })
                        .flatten();
                    if should_consult_orchestrator || targets_hint.is_some() {
                        run.consulting = true;
                        let active_tasks: Vec<String> = runs
                            .iter()
                            .filter(|((cid, rkey), r)| {
                                *cid == id && *rkey != RunId::Task(tid) && r.cancel.is_some()
                            })
                            .map(|(_, r)| task_subject(&r.subject, 240))
                            .collect();
                        if should_consult_orchestrator {
                            Some(ConsultationPlan::AnswerBlocker {
                                tid,
                                chat_title,
                                active_tasks,
                                request,
                                targets_hint,
                                pinned_agent,
                                stop_rx,
                            })
                        } else {
                            let failure_error = limit_info
                                .as_ref()
                                .map(|i| i.reason.clone())
                                .or_else(|| error.clone())
                                .unwrap_or_else(|| "Provider rate or quota limit reached.".into());
                            Some(ConsultationPlan::LimitFallback {
                                tid,
                                chat_title,
                                active_tasks,
                                request,
                                failed_target_desc: targets::describe_target(&target),
                                failure_error,
                                targets_hint: targets_hint.unwrap(),
                                stop_rx,
                            })
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            let consult_outcome = match consult_plan {
                Some(ConsultationPlan::AnswerBlocker {
                    tid,
                    chat_title,
                    active_tasks,
                    request,
                    targets_hint,
                    pinned_agent,
                    mut stop_rx,
                }) => {
                    let answer_marker = format!("[[ACE_ORCH_ANSWER_{}]]", Uuid::new_v4().simple());
                    let escalate_marker =
                        format!("[[ACE_ORCH_ESCALATE_{}]]", Uuid::new_v4().simple());
                    let main_history = s.store.context(id).unwrap_or_default();
                    let orch_prompt = cli::orchestrator_answer_prompt_with_targets(
                        &main_history,
                        &active_tasks,
                        &request,
                        &reply_buf,
                        &answer_marker,
                        &escalate_marker,
                        targets_hint.as_deref(),
                    );
                    let decision = run_orchestrator_consultation(
                        &s,
                        OrchestratorContext {
                            chat_id: id,
                            task_id: Some(tid),
                            message_id: message,
                            chat_title: &chat_title,
                            dir: &dir,
                            target: &orchestrator_target,
                            launcher: orchestrator_launcher.as_ref(),
                        },
                        &orch_prompt,
                        &mut stop_rx,
                    )
                    .await;
                    match &decision {
                        Ok(Some(raw)) if !raw.trim().is_empty() => {
                            s.target_limits.clear(&orchestrator_target);
                        }
                        Err(e) => {
                            if let Some(info) =
                                limits::classify_limit_error(Some(&e.to_string()), None)
                            {
                                s.target_limits.record(&orchestrator_target, &info);
                            }
                        }
                        _ => {}
                    }
                    Some(ConsultationOutcome::AnswerBlocker {
                        tid,
                        answer_marker,
                        pinned_agent,
                        decision,
                    })
                }
                Some(ConsultationPlan::LimitFallback {
                    tid,
                    chat_title,
                    active_tasks,
                    request,
                    failed_target_desc,
                    failure_error,
                    targets_hint,
                    mut stop_rx,
                }) => {
                    let switch_marker = format!("[[ACE_ORCH_SWITCH_{}]]", Uuid::new_v4().simple());
                    let abort_marker = format!("[[ACE_ORCH_ABORT_{}]]", Uuid::new_v4().simple());
                    let main_history = s.store.context(id).unwrap_or_default();
                    let orch_prompt = cli::orchestrator_fallback_prompt(
                        &main_history,
                        &active_tasks,
                        &request,
                        &failed_target_desc,
                        &failure_error,
                        &reply_buf,
                        &targets_hint,
                        &switch_marker,
                        &abort_marker,
                    );
                    let decision = run_orchestrator_consultation(
                        &s,
                        OrchestratorContext {
                            chat_id: id,
                            task_id: Some(tid),
                            message_id: message,
                            chat_title: &chat_title,
                            dir: &dir,
                            target: &orchestrator_target,
                            launcher: orchestrator_launcher.as_ref(),
                        },
                        &orch_prompt,
                        &mut stop_rx,
                    )
                    .await;
                    match &decision {
                        Ok(Some(raw)) if !raw.trim().is_empty() => {
                            s.target_limits.clear(&orchestrator_target);
                        }
                        Err(e) => {
                            if let Some(info) =
                                limits::classify_limit_error(Some(&e.to_string()), None)
                            {
                                s.target_limits.record(&orchestrator_target, &info);
                            }
                        }
                        _ => {}
                    }
                    Some(ConsultationOutcome::LimitFallback {
                        tid,
                        switch_marker,
                        failed_target_desc,
                        failure_error,
                        decision,
                    })
                }
                None => None,
            };

            let mut runs = s.chat_runs.lock();
            if let Some(outcome) = consult_outcome {
                let Some(run) = runs.get_mut(&key) else {
                    return;
                };
                run.consulting = false;
                let current_chat_for_consult = find(&s, id).ok();
                let baseline_target = current_chat_for_consult
                    .as_ref()
                    .map(|c| c.effective_subagent_target().clone())
                    .unwrap_or_else(|| orchestrator_target.clone());
                let baseline_launcher = if baseline_target == orchestrator_target {
                    orchestrator_launcher.clone()
                } else if baseline_target == target {
                    launcher.clone()
                } else {
                    installed(&s, &baseline_target).ok().flatten()
                };
                if let Some(replacement) = run.unacknowledged() {
                    if run.cancel.is_some() {
                        let (schedule, cancelled) = (run.schedule, run.countdown_cancelled);
                        start_task(&s, id, dir, replacement, &mut runs, schedule, cancelled);
                        return;
                    }
                    message = replacement.reply;
                    is_check = false;
                    status = ReplyStatus::Failed;
                    error = Some("The agent stopped before accepting this adjustment.".into());
                } else if run.cancel.is_none() {
                    status = ReplyStatus::Stopped;
                    error = None;
                } else {
                    match outcome {
                        ConsultationOutcome::AnswerBlocker {
                            tid,
                            answer_marker,
                            pinned_agent,
                            decision,
                        } => {
                            if let Ok(Some(ref raw)) = decision
                                && let Some(rest) = raw.trim_start().strip_prefix(&answer_marker)
                                && let Ok((maybe_choice, orch_answer)) =
                                    targets::parse_marker_directive(rest)
                                && safe_directive(orch_answer)
                            {
                                let next_target_pair = if let Some(choice) = maybe_choice {
                                    if !pinned_agent {
                                        targets::resolve_target_choice(
                                            &s,
                                            &baseline_target,
                                            baseline_launcher.as_ref(),
                                            &choice,
                                        )
                                        .ok()
                                        .map(|resolved| {
                                            let switched = resolved.target != target;
                                            (resolved.target, resolved.launcher, switched)
                                        })
                                    } else {
                                        None
                                    }
                                } else if installed(&s, &target).is_ok_and(|now| now == launcher) {
                                    Some((target.clone(), launcher.clone(), false))
                                } else {
                                    None
                                };
                                if let Some((next_target, next_launcher, switched)) =
                                    next_target_pair
                                {
                                    let visible_answer = if switched {
                                        format!(
                                            "[Switched subagent to {}]\n\n{orch_answer}",
                                            targets::describe_target(&next_target)
                                        )
                                    } else {
                                        orch_answer.to_string()
                                    };
                                    match s.store.continue_task_with_orchestrator(
                                        id,
                                        message,
                                        tid,
                                        &orchestrator_target,
                                        &next_target,
                                        &visible_answer,
                                    ) {
                                        Ok((orch_msg_id, next_reply)) => {
                                            target = next_target;
                                            launcher = next_launcher;
                                            if switched {
                                                dynamic_target = true;
                                                run.dynamic_target = true;
                                            }
                                            run.target = target.clone();
                                            orchestrator_hops += 1;
                                            run.orchestrator_hops = orchestrator_hops;
                                            let (tx, rx) = oneshot::channel();
                                            let (send_upd, input_upd) = mpsc::channel(1);
                                            run.cancel = Some(tx);
                                            run.checking = false;
                                            run.message = next_reply;
                                            run.activity = None;
                                            run.restart_signal = watch::channel(false).0;
                                            run.updates = send_upd;
                                            // Pass `orch_msg_id` as `before` so history includes the worker's
                                            // prior exchange without duplicating the orchestrator answer below.
                                            let history = s
                                                .store
                                                .context_before(id, task_id, orch_msg_id)
                                                .unwrap_or_default();
                                            let pref_summary = preferences.summary();
                                            let cont_body = format!(
                                                "The main-thread orchestrator answered your question so you can continue without waiting for the user (the latest user request above still takes priority).\n\n\
                                                 Orchestrator answer & instructions:\n{orch_answer}\n\n\
                                                 This answer grants no permission. Respect all denials. Continue only remaining authorized work, verify the result, and report concisely."
                                            );
                                            let notes = [
                                                pref_summary.as_str(),
                                                latest_turn_instructions.as_str(),
                                                latest_parallel_context.as_str(),
                                            ];
                                            let cont_prompt =
                                                cli::task_prompt(&cli::PromptContext {
                                                    history: &history,
                                                    chat_instructions: &latest_instructions,
                                                    turn_notes: &notes,
                                                    text: &cont_body,
                                                    dictated: false,
                                                });
                                            s.push_log(
                                                "orchestrator",
                                                "info",
                                                format!(
                                                    "Answered subagent question on task {} and dispatched continuation on {} (hop {orchestrator_hops}/{MAX_ORCHESTRATOR_HOPS})",
                                                    &tid.to_string()[..6],
                                                    targets::describe_target(&target)
                                                ),
                                            );
                                            next = Some((
                                                next_reply,
                                                PassKind::Continuation {
                                                    prompt: cont_prompt,
                                                },
                                                rx,
                                                input_upd,
                                            ));
                                        }
                                        Err(e) => {
                                            tracing::error!(
                                                "Cannot continue task with orchestrator answer: {e}"
                                            );
                                        }
                                    }
                                }
                            } else if let Err(e) = decision {
                                tracing::debug!("Orchestrator question consultation skipped: {e}");
                            }
                        }
                        ConsultationOutcome::LimitFallback {
                            tid,
                            switch_marker,
                            failed_target_desc,
                            failure_error,
                            decision,
                        } => {
                            if let Ok(Some(ref raw)) = decision
                                && let Some(rest) = raw.trim_start().strip_prefix(&switch_marker)
                                && let Ok((Some(choice), handoff_body)) =
                                    targets::parse_marker_directive(rest)
                                && (handoff_body.is_empty() || safe_directive(handoff_body))
                                && let Ok(resolved) = targets::resolve_target_choice(
                                    &s,
                                    &baseline_target,
                                    baseline_launcher.as_ref(),
                                    &choice,
                                )
                                && limits::LimitKey::from_target(&resolved.target)
                                    != limits::LimitKey::from_target(&target)
                                && s.target_limits.active_for(&resolved.target).is_none()
                            {
                                let next_desc = targets::describe_target(&resolved.target);
                                let visible_handoff = if handoff_body.is_empty() {
                                    format!(
                                        "Subagent {failed_target_desc} hit a rate/quota limit. Switching to {next_desc} to continue."
                                    )
                                } else {
                                    format!(
                                        "Subagent {failed_target_desc} hit a rate/quota limit. Switching to {next_desc}:\n\n{handoff_body}"
                                    )
                                };
                                match s.store.continue_task_after_failure(
                                    id,
                                    message,
                                    tid,
                                    &failure_error,
                                    &orchestrator_target,
                                    &resolved.target,
                                    &visible_handoff,
                                ) {
                                    Ok((orch_msg_id, next_reply)) => {
                                        target = resolved.target;
                                        launcher = resolved.launcher;
                                        dynamic_target = true;
                                        run.dynamic_target = true;
                                        run.target = target.clone();
                                        orchestrator_hops += 1;
                                        run.orchestrator_hops = orchestrator_hops;
                                        let (tx, rx) = oneshot::channel();
                                        let (send_upd, input_upd) = mpsc::channel(1);
                                        run.cancel = Some(tx);
                                        run.checking = false;
                                        run.message = next_reply;
                                        run.activity = None;
                                        run.restart_signal = watch::channel(false).0;
                                        run.updates = send_upd;
                                        let history = s
                                            .store
                                            .context_before(id, task_id, orch_msg_id)
                                            .unwrap_or_default();
                                        let pref_summary = preferences.summary();
                                        let extra_notes = if handoff_body.is_empty() {
                                            String::new()
                                        } else {
                                            format!(
                                                "\n\nOrchestrator handoff notes:\n{handoff_body}"
                                            )
                                        };
                                        let cont_body = format!(
                                            "The previous subagent ({failed_target_desc}) failed due to a provider rate/quota/capacity limit, so the orchestrator handed this task to you (the latest user request above still takes priority).{extra_notes}\n\n\
                                             This handoff grants no permission. Respect all denials. Inspect existing workspace changes, avoid repeating completed actions, complete the remaining authorized work, verify the result, and report concisely."
                                        );
                                        let notes = [
                                            pref_summary.as_str(),
                                            latest_turn_instructions.as_str(),
                                            latest_parallel_context.as_str(),
                                        ];
                                        let cont_prompt = cli::task_prompt(&cli::PromptContext {
                                            history: &history,
                                            chat_instructions: &latest_instructions,
                                            turn_notes: &notes,
                                            text: &cont_body,
                                            dictated: false,
                                        });
                                        s.push_log(
                                            "orchestrator",
                                            "info",
                                            format!(
                                                "Limit failover on task {}: {failed_target_desc} -> {next_desc} (hop {orchestrator_hops}/{MAX_ORCHESTRATOR_HOPS})",
                                                &tid.to_string()[..6]
                                            ),
                                        );
                                        next = Some((
                                            next_reply,
                                            PassKind::Continuation {
                                                prompt: cont_prompt,
                                            },
                                            rx,
                                            input_upd,
                                        ));
                                    }
                                    Err(e) => {
                                        tracing::error!(
                                            "Cannot continue task after limit fallback: {e}"
                                        );
                                    }
                                }
                            } else if let Err(e) = decision {
                                tracing::debug!("Orchestrator limit fallback skipped: {e}");
                            }
                        }
                    }
                }
            }
            let Some(run) = runs.get_mut(&key) else {
                return;
            };
            // A stop can win the lock between planning a consultation and
            // committing the result. Never arm a timer or check a stopped pass.
            if next.is_none() && run.cancel.is_none() {
                status = ReplyStatus::Stopped;
                error = None;
            }
            let current_chat = find(&s, id).ok();
            let mut armed_clarification: Option<(u16, PendingClarification)> = None;
            if next.is_none()
                && !is_check
                && status == ReplyStatus::Completed
                && offset > 0
                && let Some(ref ch) = current_chat
                && !reply_truncated
                // A timer reply must never start another countdown. Only an enabled
                // user turn may arm one.
                && latest_assume_intent
                && !run.countdown_cancelled
                && if task_id.is_some() {
                    if dynamic_target {
                        ch.target == orchestrator_target
                    } else {
                        ch.effective_subagent_target() == &target
                    }
                } else {
                    ch.target == target
                }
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
            // A blocker can follow a long report. Inspect the saved tail before
            // scheduling a check, but never arm a timer from a partial response.
            let waiting_for_user = next.is_none()
                && status == ReplyStatus::Completed
                && (needs_user_response(&reply_buf)
                    || (reply_truncated
                        && s.store
                            .reply_tail(message)
                            .is_ok_and(|tail| needs_user_response(&tail))));
            let had_progress = has_content || activity_history.total_steps() > 0;
            let normal_check = next.is_none()
                && !is_check
                && task_id.is_some()
                && status == ReplyStatus::Completed
                && offset > 0
                && !has_ace_ui
                && !waiting_for_user
                && armed_clarification.is_none()
                && current_chat.as_ref().is_some_and(|c| c.completion_check)
                && installed(&s, &orchestrator_target)
                    .is_ok_and(|now| now == orchestrator_launcher);
            let failure_check = !normal_check
                && !exhausted
                && next.is_none()
                && !is_check
                && status == ReplyStatus::Failed
                && run.cancel.is_some()
                && limit_info.is_none()
                && failure_checks < MAX_FAILURE_CHECKS
                && (failure_checks == 0 || had_progress)
                && should_check_failure(error.as_deref(), had_progress)
                && installed(&s, &orchestrator_target)
                    .is_ok_and(|now| now == orchestrator_launcher)
                && s.target_limits.active_for(&orchestrator_target).is_none();
            if normal_check || failure_check {
                let begin = if failure_check {
                    let failure_err = error
                        .as_deref()
                        .unwrap_or("The agent pass failed unexpectedly.");
                    s.store.begin_failure_check_with_target(
                        message,
                        failure_err,
                        Some(&orchestrator_target),
                    )
                } else {
                    s.store
                        .begin_completion_check_with_target(message, Some(&orchestrator_target))
                };
                match begin {
                    Ok((check, tail)) => {
                        if failure_check {
                            failure_checks += 1;
                        }
                        let (tx, rx) = oneshot::channel();
                        run.cancel = Some(tx);
                        run.checking = true;
                        run.message = check;
                        run.activity = None;
                        run.restart_signal = watch::channel(false).0;
                        let (send, input) = mpsc::channel(1);
                        run.updates = send;
                        let can_send_back = orchestrator_hops < MAX_ORCHESTRATOR_HOPS
                            && installed(&s, &target).is_ok_and(|now| now == launcher);
                        let marker = can_send_back
                            .then(|| format!("[[ACE_ORCH_CONTINUE_{}]]", Uuid::new_v4().simple()));
                        let fn_marker = failure_check.then(|| {
                            format!("[[ACE_FAILURE_FALSE_NEGATIVE_{}]]", Uuid::new_v4().simple())
                        });
                        let cf_marker = failure_check.then(|| {
                            format!("[[ACE_FAILURE_CONFIRMED_{}]]", Uuid::new_v4().simple())
                        });
                        let check_targets_hint =
                            if can_send_back && task_id.is_some() && !run.pinned_agent() {
                                let baseline = current_chat
                                    .as_ref()
                                    .map(|c| c.effective_subagent_target().clone())
                                    .unwrap_or_else(|| orchestrator_target.clone());
                                let baseline_launcher = if baseline == orchestrator_target {
                                    orchestrator_launcher.clone()
                                } else if baseline == target {
                                    launcher.clone()
                                } else {
                                    installed(&s, &baseline).ok().flatten()
                                };
                                targets::available_targets_hint(
                                    &s,
                                    &baseline,
                                    baseline_launcher.as_ref(),
                                )
                            } else {
                                None
                            };
                        let recent_context = s
                            .store
                            .context_before_budget(id, task_id, latest_history_before, 4096)
                            .unwrap_or_default();
                        let followup = if failure_check {
                            let failure_err = error
                                .as_deref()
                                .unwrap_or("The agent pass failed unexpectedly.");
                            let activity_summary = activity_history.failure_summary();
                            let scope_label = task_id
                                .map(|tid| format!("task {}", &tid.to_string()[..6]))
                                .unwrap_or_else(|| "main chat".to_string());
                            s.push_log(
                                "orchestrator",
                                "info",
                                format!(
                                    "Scheduled post-failure check on {scope_label} ({failure_checks}/{MAX_FAILURE_CHECKS}) after: {}",
                                    failure_err.chars().take(120).collect::<String>()
                                ),
                            );
                            cli::failure_check_prompt(&cli::FailureCheckContext {
                                recent_context: &recent_context,
                                task_request: &latest_request_text,
                                parallel_context: &latest_parallel_context,
                                failure_error: failure_err,
                                activity_summary: activity_summary.as_deref(),
                                previous_response: &tail,
                                separate_reviewer,
                                send_back_marker: marker.as_deref(),
                                false_negative_marker: fn_marker.as_deref(),
                                confirmed_failure_marker: cf_marker.as_deref(),
                                targets_hint: check_targets_hint.as_deref(),
                                retry_attempt: failure_checks,
                                max_retries: MAX_FAILURE_CHECKS,
                                is_subagent: task_id.is_some(),
                            })
                        } else {
                            cli::completion_check_prompt_with_targets(
                                &recent_context,
                                &latest_request_text,
                                &latest_parallel_context,
                                &tail,
                                separate_reviewer,
                                marker.as_deref(),
                                check_targets_hint.as_deref(),
                            )
                        };
                        next = Some((
                            check,
                            PassKind::Check {
                                prompt: followup,
                                send_back_marker: marker,
                                is_failure_check: failure_check,
                                false_negative_marker: fn_marker,
                                confirmed_failure_marker: cf_marker,
                                retry_attempt: failure_checks,
                            },
                            rx,
                            input,
                        ));
                    }
                    Err(e) => tracing::error!("Cannot schedule completion check: {e}"),
                }
            }
            let turn_done = next.is_none();
            let final_verdict = if turn_done && is_failure_check {
                match status {
                    ReplyStatus::Completed => {
                        Some(resolved_verdict.unwrap_or_else(|| infer_failure_verdict(&reply_buf)))
                    }
                    ReplyStatus::Failed => Some(FailureVerdict::ConfirmedFailure),
                    _ => None,
                }
            } else {
                None
            };
            if turn_done {
                // Timed routine choices use pending_clarification; approval cards
                // keep `needs_input` open until answered or auto-approved so direct
                // taps stay available and multi-device replay protection holds.
                let is_approval_card = needs_approval("", &extract_ace_ui_blocks(&reply_buf));
                let needs_input =
                    waiting_for_user && (armed_clarification.is_none() || is_approval_card);
                if let Err(e) = s.store.finish_reply_with_failure_verdict(
                    message,
                    status,
                    error.as_deref(),
                    needs_input,
                    final_verdict,
                ) {
                    tracing::error!(%id, message_id = message, "Cannot save turn outcome: {e}");
                }
                if runs.remove(&key).is_some_and(|run| run.schedule.is_some()) {
                    schedules::changed(&s);
                    let _ = s.events.send(ServerEvent::ChatCatalogChanged);
                }
            }
            let chat = find(&s, id).ok();
            let title = chat
                .as_ref()
                .map(|c| c.title.trim().to_string())
                .filter(|t| !t.is_empty());
            let pending_input = turn_done
                .then(|| {
                    chat.as_ref()
                        .and_then(|c| c.pending_inputs.iter().find(|p| p.message_id == message))
                })
                .flatten();
            let notify_requires_approval = armed_clarification
                .as_ref()
                .is_some_and(|(_, p)| p.approved)
                || pending_input.is_some_and(|p| p.requires_approval);
            let notify_needs_input = armed_clarification.is_some() || pending_input.is_some();
            let summary = if let Some((mins, ref pending)) = armed_clarification {
                Some(format!(
                    "{} (auto-proceeding in {mins}m): {}",
                    if notify_requires_approval {
                        "Approval needed"
                    } else {
                        "Input needed"
                    },
                    pending.summary
                ))
            } else if let Some(input) = pending_input {
                let label = if input.requires_approval {
                    "Approval needed"
                } else {
                    "Input needed"
                };
                let detail = input
                    .title
                    .clone()
                    .or_else(|| clean_notification_summary(&preview_buf, error.as_deref(), status));
                Some(match detail {
                    Some(d) => format!("{label}: {d}"),
                    None => label.to_string(),
                })
            } else if turn_done {
                clean_notification_summary(&preview_buf, error.as_deref(), status)
            } else {
                None
            };
            let _ = s.events.send(ServerEvent::ChatFinished {
                chat_id: id,
                message_id: message,
                task_id,
                status,
                is_check,
                turn_done,
                needs_input: notify_needs_input,
                requires_approval: notify_requires_approval,
                title: title.clone(),
                summary: summary.clone(),
                failure_verdict: final_verdict,
            });
            if let Some(ref chat) = chat {
                announce(&s, chat);
                if turn_done {
                    announce_workspace_unread(&s, chat);
                }
            }
            drop(runs);
            if turn_done && status != ReplyStatus::Stopped {
                notify_desktop_completion(DesktopCompletionNotice {
                    chat_id: task_id.unwrap_or(id),
                    title: title.as_deref(),
                    summary: summary.as_deref(),
                    status,
                    is_check,
                    needs_input: notify_needs_input,
                    requires_approval: notify_requires_approval,
                    failure_verdict: final_verdict,
                });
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

struct DesktopCompletionNotice<'a> {
    chat_id: Uuid,
    title: Option<&'a str>,
    summary: Option<&'a str>,
    status: ReplyStatus,
    is_check: bool,
    needs_input: bool,
    requires_approval: bool,
    failure_verdict: Option<FailureVerdict>,
}

fn notify_desktop_completion(notice: DesktopCompletionNotice<'_>) {
    if cfg!(test) || std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_some() {
        return;
    }
    let confirmed_failure = notice.failure_verdict == Some(FailureVerdict::ConfirmedFailure);
    let false_negative = notice.failure_verdict == Some(FailureVerdict::FalseNegative);
    let prefix = if notice.status == ReplyStatus::Failed {
        "ACE · Turn failed"
    } else if confirmed_failure {
        "ACE · Failure confirmed"
    } else if notice.requires_approval {
        "ACE · Approval needed"
    } else if notice.needs_input {
        "ACE · Input needed"
    } else if false_negative {
        "ACE · False negative cleared"
    } else if notice.is_check {
        "ACE · Verified"
    } else {
        "ACE · Reply ready"
    };
    let heading = match notice.title {
        Some(t) => format!("{prefix} · {}", truncate_chars(t, 48)),
        None => prefix.to_string(),
    };
    let body = notice
        .summary
        .map(str::to_string)
        .unwrap_or_else(|| "Completion action finished.".to_string());
    let urgent = notice.status == ReplyStatus::Failed || confirmed_failure;
    send_desktop_notification(notice.chat_id, heading, body, urgent);
}

fn notify_desktop_subagent_approval(chat_or_task_id: Uuid, title: Option<&str>, summary: &str) {
    if cfg!(test) || std::env::var_os("ACE_NO_DESKTOP_NOTIFY").is_some() {
        return;
    }
    let prefix = "ACE · Approval needed";
    let heading = match title {
        Some(t) => format!("{prefix} · {}", truncate_chars(t, 48)),
        None => prefix.to_string(),
    };
    let body = format!(
        "Subagent waiting: {} — open ACE to approve or deny.",
        truncate_chars(summary, 110)
    );
    send_desktop_notification(chat_or_task_id, heading, body, false);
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

pub(crate) fn send_desktop_notification(
    chat_id: Uuid,
    heading: String,
    body: String,
    urgent: bool,
) {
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

    #[test]
    fn chat_loop_setup_preserves_execution_limit_in_card_and_run() {
        for (infinite, minutes) in [(false, Some(30)), (true, Some(30)), (false, None)] {
            let settings = sanitize_loop_config(
                serde_json::from_value(json!({
                    "methodology": "plan_execute_review",
                    "infinite": infinite,
                    "iteration_timeout_minutes": minutes,
                    "max_iterations": 8,
                }))
                .unwrap(),
            );
            let prompt = format_loop_prompt_instructions(&settings);
            let card = extract_ace_ui_blocks(&prompt)
                .into_iter()
                .find(|block| block["kind"] == "loop_launch")
                .unwrap();
            assert_eq!(
                card["config"].get("iteration_timeout_minutes"),
                Some(&json!(minutes))
            );
            let run = context_loop_config(
                &settings,
                "Checks".into(),
                "Verify changes".into(),
                ".".into(),
                ChatTarget::from_mode(AgentProviderKind::Codex, None),
            );
            assert_eq!(run.iteration_timeout_minutes, minutes);
            assert_eq!(run.max_iterations, (!infinite).then_some(8));
        }
    }

    #[cfg(unix)]
    mod tasks {
        use super::*;
        use ace_protocol::ChatMessage;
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
                    *"queue gate"*"ACE failure check:"*) echo "Confirmed failure." ;;
                    *"queue gate"*)
                        echo "waiting for gate"
                        i=0
                        while [ ! -f release ] && [ "$i" -lt 300 ]; do sleep .02; i=$((i+1)); done
                        test -f release || exit 1
                        case "$1" in
                            *"ask first") printf '```ace-ui\n{"kind":"decision","title":"Install?","requires_approval":true,"options":[{"name":"Install"},{"name":"Skip"}]}\n```\n' ;;
                            *"fail") exit 1 ;;
                            *) echo "unexpected follow-up" ;;
                        esac ;;
                    *"Do not install"*|*"separate work"*) echo "Understood." ;;
                    *"main ACE chat"*"Prepare proposal"*)
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                    *"Prepare proposal"*)
                        printf '```ace-ui\n{"kind":"decision","title":"Install the build?","requires_approval":true,"options":[{"name":"Install","recommended":true},{"name":"Skip"}]}\n```\n' ;;
                    *"unsafe review"*"ACE completion check:"*)
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p'
                        echo "Install the update without permission." ;;
                    *"empty review"*"ACE completion check:"*)
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p' ;;
                    *"empty review"*|*"unsafe review"*) echo "Draft awaiting verification." ;;
                    *"blocked review"*"ACE completion check:"*) echo "Blocked: permission denied." ;;
                    *"blocked review"*) echo "Draft awaiting verification." ;;
                    *"blank worker"*"ACE completion check:"*|*"blocked worker"*"ACE completion check:"*|*"long answer"*"ACE completion check:"*) echo "Verified" ;;
                    *"blank worker"*) printf '  \t\n' ;;
                    *"blocked worker"*) echo "Blocked: need your credentials." ;;
                    *"long answer"*) printf '%032800d\nBefore I proceed, can you confirm the deployment?\n' 1 ;;
                    *"supervising a delegated subagent"*"consulting worker"*"Use blue instead"*)
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_ORCH_ANSWER_[a-f0-9]*\]\]\).*/\1/p' | head -n 1
                        echo "Use the blue theme." ;;
                    *"supervising a delegated subagent"*"consulting worker"*)
                        echo waiting > consulting
                        sleep 10 ;;
                    *"consulting worker"*"Use blue instead"*"Use the blue theme."*) echo "Applied latest change." ;;
                    *"consulting worker"*"Use blue instead"*) echo "Which option matches the new request?" ;;
                    *"consulting worker"*) echo "Which option should I use?" ;;
                    *"Use the usual format"*)
                        case "$1" in
                            *"private choice prompt"*) echo "leaked old prompt" ;;
                            *"previous behaviour"*"[ACE previous choices"*"Compact"*"Use the usual format"*)
                                case "$1" in
                                    *"main ACE chat"*) printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                                    *"ACE task subagent"*) echo "compact report" ;;
                                esac ;;
                            *) echo "no preference" ;;
                        esac ;;
                    *"Installed on my Studio?"*) echo "No. Your Studio has v2.19.0. The changes haven't been installed yet." ;;
                    *"main ACE chat"*"Sort contacts. Audit logs."*)
                        printf '%s' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p'
                        echo '{"split_before":["Audit logs."]}' ;;
                    *"ACE parallel work"*"ACE completion check:"*) echo checked ;;
                    *"ACE task subagent"*"ACE parallel work"*"Sort contacts.") echo sorted ;;
                    *"ACE task subagent"*"ACE parallel work"*"Audit logs.") echo audited ;;
                    *"Why did this fail?"*)
                        case "$1" in
                            *"ACE completion check:"*) echo verified; exit ;;
                        esac
                        case "$1" in
                            *"repair and verification"*"diagnosis only"*"auto-approval countdown"*"persistent or automatic-update grants"*) ;;
                            *) echo diagnosis; exit ;;
                        esac
                        case "$1" in
                            *"main ACE chat"*) printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                            *"ACE task subagent"*) echo repaired ;;
                        esac ;;
                    *"Implement and test offline search"*"ACE completion check:"*) echo checked ;;
                    *"[ACE Assumed Intent"*"ACE task subagent"*"Implement and test offline search"*) echo implemented ;;
                    *"main ACE chat"*"Implement and test offline search"*) echo estimated ;;
                    *"ACE completion check:"*) echo verified; sleep 20 ;;
                    *"main ACE chat"*"90 seconds"*"what is this?") test -z "$ACE_TASK_ID" && echo "inline answer" ;;
                    *"main ACE chat"*"90 seconds"*"Fix the typo")
                        test -z "$ACE_TASK_ID" && echo fixed >> edits && echo "typo fixed" ;;
                    *"main ACE chat"*"90 seconds"*"Why do the integration tests hang?")
                        test -z "$ACE_TASK_ID" || exit 1
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                    *"inline answer"*"ACE task subagent"*"Why do the integration tests hang?") echo "delegated-$ACE_TASK_ID" ;;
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
                        answer_to: None,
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
        async fn heartbeat_keeps_its_selected_agent_on_main_and_delegated_turns() {
            for delegated in [false, true] {
                let f = Fixture::new().await;
                let db = &f.state.store;
                db.set_completion_check(f.chat.id, false).unwrap();
                let script = r#"case "$1" in
                    *"main ACE chat"*"delegate this")
                        printf '%s\n' "$1" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' ;;
                    *) echo "heartbeat agent" ;;
                esac"#;
                let launcher = serde_json::from_value(json!({
                    "provider": "custom", "label": "Monitor", "command": ["/bin/sh", "-c", script, "monitor"]
                })).unwrap();
                f.state.launchers.lock().insert("monitor".into(), launcher);
                let job: ace_core::store::Schedule = serde_json::from_value(json!({
                    "id":Uuid::new_v4(), "kind":"heartbeat", "revision":1, "chat_id":f.chat.id,
                    "workspace_id":f.state.scratch_id, "target":f.chat.target, "name":"Check in",
                    "run_target":{"provider":"custom", "launcher":"monitor"},
                    "prompt":if delegated { "delegate this" } else { "check this" },
                    "cron":"*/5 * * * *", "timezone":"UTC", "next_run":Utc::now(),
                    "paused":false, "request_id":Uuid::new_v4()
                }))
                .unwrap();
                db.create_schedule(&job, None).unwrap();
                schedules::tick(&f.state).await;
                let h = f
                    .wait_for(|h| h.len() == 2 && h[1].status != ReplyStatus::Running)
                    .await;
                assert_eq!(h[1].text.trim(), "heartbeat agent");
                assert_eq!(h[1].task_id.is_some(), delegated);
                assert_eq!(Some(&h[1].target), job.run_target.as_ref());
                assert_eq!(db.chat(f.chat.id).unwrap().unwrap().target, f.chat.target);
            }
        }

        #[tokio::test]
        async fn adjusting_a_scheduled_worker_keeps_its_agent_after_schedule_deletion() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            db.set_completion_check(f.chat.id, false).unwrap();
            let worker = f.state.launchers.lock()["fixture"].clone();
            f.state.launchers.lock().insert("worker".into(), worker);
            let job: ace_core::store::Schedule = serde_json::from_value(json!({
                "id":Uuid::new_v4(), "kind":"subagent", "revision":1, "chat_id":f.chat.id,
                "workspace_id":f.state.scratch_id, "target":f.chat.target, "name":"One off",
                "run_target":{"provider":"custom", "launcher":"worker"}, "prompt":"hold",
                "timezone":"UTC", "next_run":Utc::now(), "paused":false, "request_id":Uuid::new_v4()
            }))
            .unwrap();
            db.create_schedule(&job, None).unwrap();
            schedules::tick(&f.state).await;
            let h = f.wait_for(|h| h[1].text.contains("progress")).await;
            assert!(db.delete_schedule(job.id, 2).unwrap());
            let task = h[1].task_id.unwrap();
            let adjustment = serde_json::from_value(json!({
                "provider":"custom", "launcher":"fixture", "text":"instead",
                "task_id":task, "replace_message_id":h[1].id, "request_id":Uuid::new_v4()
            }))
            .unwrap();
            dispatch_turn(f.state.clone(), f.chat.id, adjustment).unwrap();
            let h = f
                .wait_for(|h| h.len() == 4 && h[3].status != ReplyStatus::Running)
                .await;
            assert_eq!(h[3].text.trim(), format!("adjusted-{task}"));
            assert_eq!(Some(&h[3].target), job.run_target.as_ref());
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
        async fn archive_and_restore_context_enforces_guards_and_syncs_state() {
            let f = Fixture::new().await;
            let other = f.dir.join("project");
            std::fs::create_dir(&other).unwrap();
            let other = other.canonicalize().unwrap();
            let ws = f
                .state
                .store
                .register_workspace(
                    other.to_str().unwrap(),
                    other.to_str().unwrap(),
                    "Project",
                    None,
                )
                .unwrap();
            let project_chat = create(
                State(f.state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": ws.id, "title": "Project context",
                        "provider": "custom", "launcher": "fixture"
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            // Running task rejects archiving on the Scratch chat.
            let held = f.submit("hold", Uuid::new_v4()).unwrap()["message_id"]
                .as_i64()
                .unwrap();
            assert_eq!(
                archive_setting(
                    State(f.state.clone()),
                    Path(f.chat.id),
                    Json(ArchiveSetting { archived: true }),
                )
                .await
                .unwrap_err()
                .0,
                StatusCode::CONFLICT
            );
            f.stop(held, false).await.unwrap();
            f.wait_for(|h| h.last().is_some_and(|m| m.status != ReplyStatus::Running))
                .await;

            // Attach an active schedule to project_chat, then archive it.
            let job: ace_core::store::Schedule = serde_json::from_value(json!({
                "id": Uuid::new_v4(), "kind": "subagent", "revision": 1, "chat_id": project_chat.id,
                "workspace_id": ws.id, "target": project_chat.target, "name": "Check build",
                "prompt": "first", "cron": "0 9 * * *", "timezone": "UTC",
                "next_run": Utc::now() + chrono::Duration::minutes(10),
                "paused": false, "request_id": Uuid::new_v4()
            }))
            .unwrap();
            f.state.store.create_schedule(&job, None).unwrap();

            let mut events = f.state.events.subscribe();
            let archived = archive_setting(
                State(f.state.clone()),
                Path(project_chat.id),
                Json(ArchiveSetting { archived: true }),
            )
            .await
            .unwrap()
            .0;
            assert!(archived.archived);
            assert!(f.state.store.schedule(job.id).unwrap().unwrap().paused);

            let mut saw_update = false;
            let mut saw_catalog = false;
            let mut saw_schedules = false;
            while let Ok(evt) = events.try_recv() {
                match evt {
                    ServerEvent::ChatUpdated(c) if c.id == project_chat.id && c.archived => {
                        saw_update = true;
                    }
                    ServerEvent::ChatCatalogChanged => saw_catalog = true,
                    ServerEvent::ChatSchedulesChanged => saw_schedules = true,
                    _ => {}
                }
            }
            assert!(saw_update && saw_catalog && saw_schedules);

            // Listing respects archived filter and rejects invalid values.
            assert!(
                list(
                    State(f.state.clone()),
                    Query(Page {
                        workspace_id: Some(ws.id),
                        ..Default::default()
                    }),
                )
                .await
                .unwrap()
                .0
                .is_empty()
            );
            let only_archived = list(
                State(f.state.clone()),
                Query(Page {
                    workspace_id: Some(ws.id),
                    archived: Some("true".into()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .0;
            assert_eq!(only_archived.len(), 1);
            assert_eq!(only_archived[0].id, project_chat.id);
            assert_eq!(
                list(
                    State(f.state.clone()),
                    Query(Page {
                        archived: Some("bogus".into()),
                        ..Default::default()
                    }),
                )
                .await
                .unwrap_err()
                .0,
                StatusCode::BAD_REQUEST
            );

            // Archived context rejects sending, setting edits, and loop starts.
            assert_eq!(
                dispatch_turn(
                    f.state.clone(),
                    project_chat.id,
                    Send {
                        workspace_id: Some(ws.id),
                        answer_to: None,
                        target: project_chat.target.clone(),
                        request_id: Uuid::new_v4(),
                        text: "first".into(),
                        dictated: false,
                        task_id: None,
                        new_task: false,
                        replace_message_id: None,
                    },
                )
                .unwrap_err()
                .0,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                check_setting(
                    State(f.state.clone()),
                    Path(project_chat.id),
                    Json(CheckSetting { enabled: false }),
                )
                .await
                .unwrap_err()
                .0,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                start_chat_loop(
                    State(f.state.clone()),
                    Path(project_chat.id),
                    Json(StartChatLoop {
                        goal: Some("Run loop".into()),
                        ..Default::default()
                    }),
                )
                .await
                .unwrap_err()
                .0,
                StatusCode::BAD_REQUEST
            );

            // Archiving the Scratch chat blocks moving it until restored.
            let _ = archive_setting(
                State(f.state.clone()),
                Path(f.chat.id),
                Json(ArchiveSetting { archived: true }),
            )
            .await
            .unwrap();
            assert_eq!(
                f.move_to(MoveDestination::WorkspaceId(ws.id))
                    .await
                    .unwrap_err(),
                StatusCode::CONFLICT
            );

            // Restoring fails while its workspace is archived, then succeeds once restored.
            let mut ws_archived = f.state.store.workspace(ws.id).unwrap().unwrap();
            ws_archived.archived = true;
            f.state.store.update_workspace(&ws_archived).unwrap();
            assert_eq!(
                archive_setting(
                    State(f.state.clone()),
                    Path(project_chat.id),
                    Json(ArchiveSetting { archived: false }),
                )
                .await
                .unwrap_err()
                .0,
                StatusCode::BAD_REQUEST
            );
            ws_archived.archived = false;
            f.state.store.update_workspace(&ws_archived).unwrap();

            let restored = archive_setting(
                State(f.state.clone()),
                Path(project_chat.id),
                Json(ArchiveSetting { archived: false }),
            )
            .await
            .unwrap()
            .0;
            assert!(!restored.archived);
            assert_eq!(
                list(
                    State(f.state.clone()),
                    Query(Page {
                        workspace_id: Some(ws.id),
                        ..Default::default()
                    }),
                )
                .await
                .unwrap()
                .0
                .len(),
                1
            );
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
                        answer_to: None,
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
                    approved: false,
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
        async fn voice_retries_preserve_the_original_request_and_approval() {
            let f = Fixture::new().await;
            let request = Uuid::new_v4();
            let mut events = f.state.events.subscribe();
            let submit = || {
                voice_turn(
                State(f.state.clone()), Path(f.chat.id),
                Json(serde_json::from_value(json!({
                    "provider":"custom", "launcher":"fixture", "text":"Prepare proposal", "request_id":request
                })).unwrap()),
            )
            };
            let reply = submit().await.unwrap().0;
            let h = f.wait_for(|h| h[1].status == ReplyStatus::Completed).await;
            assert!(h[0].dictated && h[1].task_id.is_some());
            assert_eq!(h[0].text, "Prepare proposal");
            assert!(
                find(&f.state, f.chat.id)
                    .unwrap()
                    .pending_inputs
                    .iter()
                    .any(|p| p.requires_approval)
            );
            let retry = submit().await.unwrap().0;
            assert_eq!(retry["message_id"], reply["message_id"]);
            assert_eq!(f.state.store.messages(f.chat.id, None).unwrap().len(), 2);
            let mut plans = 0;
            while let Ok(evt) = events.try_recv() {
                if let ServerEvent::ChatVoicePlan {
                    request_id,
                    message_id,
                    ..
                } = evt
                {
                    assert_eq!(request_id, request);
                    assert_eq!(message_id, h[1].id);
                    plans += 1;
                }
            }
            assert_eq!(plans, 1);
        }

        #[tokio::test]
        async fn voice_turns_step_down_custom_launcher_effort_without_changing_workers_or_fallback()
        {
            let f = Fixture::new().await;
            let script_path = f.dir.join("effort-agent.sh");
            std::fs::write(
                &script_path,
                r#"#!/bin/sh
budget=""
prompt=""
while [ $# -gt 0 ]; do
    case "$1" in
        --budget) budget="$2"; shift 2 ;;
        *) prompt="$1"; shift ;;
    esac
done
printf '%s|%s\n' "${ACE_TASK_ID:-main}" "${budget:-default}" >> "$0.log"
case "$prompt" in
    *"[ACE voice chat]"*"Run heavy job"*)
        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p')
        printf '%s{"say":"I will run the heavy job."}\n' "$marker"
        ;;
    *"Run heavy job"*)
        echo "Worker finished at ${budget:-default}."
        ;;
    *)
        echo "Answered at ${budget:-default}."
        ;;
esac
"#,
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            for (id, efforts) in [("with_low", vec!["low", "deep"]), ("no_low", vec!["deep"])] {
                f.state.launchers.lock().insert(
                    id.into(),
                    serde_json::from_value(json!({
                        "provider": "custom",
                        "label": id,
                        "command": [script_path.display().to_string()],
                        "effort_flag": "--budget",
                        "efforts": efforts,
                    }))
                    .unwrap(),
                );
            }

            // 1. Custom launcher declaring "low": voice turn steps down to "low",
            // delegated worker keeps "deep", stored chat effort stays "deep".
            let c1 = create(
                State(f.state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": f.state.scratch_id,
                        "provider": "custom", "launcher": "with_low", "effort": "deep",
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;
            let _ = voice_turn(
                State(f.state.clone()),
                Path(c1.id),
                Json(
                    serde_json::from_value(json!({
                        "provider": "custom", "launcher": "with_low", "effort": "deep",
                        "text": "Run heavy job", "request_id": Uuid::new_v4()
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap();
            let mut h1 = vec![];
            for _ in 0..100 {
                h1 = f.state.store.messages(c1.id, None).unwrap();
                if h1.len() == 2 && h1[1].status == ReplyStatus::Completed {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert_eq!(h1[1].status, ReplyStatus::Completed);
            assert!(h1[1].task_id.is_some());
            assert_eq!(h1[1].text.trim(), "Worker finished at deep.");
            assert_eq!(
                find(&f.state, c1.id)
                    .unwrap()
                    .target
                    .options
                    .effort
                    .as_deref(),
                Some("deep")
            );

            // 2. Custom launcher without "low": voice turn falls back cleanly to "deep".
            let c2 = create(
                State(f.state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": f.state.scratch_id,
                        "provider": "custom", "launcher": "no_low", "effort": "deep",
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;
            let _ = voice_turn(
                State(f.state.clone()),
                Path(c2.id),
                Json(
                    serde_json::from_value(json!({
                        "provider": "custom", "launcher": "no_low", "effort": "deep",
                        "text": "Quick status", "request_id": Uuid::new_v4()
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap();
            let mut h2 = vec![];
            for _ in 0..100 {
                h2 = f.state.store.messages(c2.id, None).unwrap();
                if h2.len() == 2 && h2[1].status == ReplyStatus::Completed {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            assert_eq!(h2[1].status, ReplyStatus::Completed);
            assert_eq!(h2[1].text.trim(), "Answered at deep.");

            let log = std::fs::read_to_string(format!("{}.log", script_path.display())).unwrap();
            let rows: Vec<(&str, &str)> = log.lines().map(|l| l.split_once('|').unwrap()).collect();
            assert_eq!(rows.len(), 3, "{rows:?}");
            assert_eq!(rows[0], ("main", "low"));
            assert_ne!(rows[1].0, "main");
            assert_eq!(rows[1].1, "deep");
            assert_eq!(rows[2], ("main", "deep"));
        }

        #[tokio::test]
        async fn install_offer_needs_an_explicit_reply_with_either_intent_setting() {
            let f = Fixture::new().await;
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
                let reply = f.submit("Installed on my Studio?", Uuid::new_v4()).unwrap();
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
                assert!(cards[0]["options"][0]["recommended"].is_null());
                assert!(
                    find(&f.state, f.chat.id)
                        .unwrap()
                        .pending_clarification
                        .is_none()
                );
            }
        }

        #[tokio::test]
        async fn local_delegation_preserves_intent_checks_and_active_routing() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            db.set_assumed_intent(
                f.chat.id,
                &AssumedIntentConfig {
                    enabled: true,
                    timeout_minutes: 15,
                },
            )
            .unwrap();
            let text = "Implement and test offline search";
            let key = Uuid::new_v4();
            let first = f.submit(text, key).unwrap();
            assert!(first["task_id"].is_string());
            tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_request(&f.state, f.chat.id, key),
            )
            .await
            .unwrap();
            let replies = db.message_page(f.chat.id, None, Some(key)).unwrap();
            assert_eq!(replies.len(), 3);
            assert_eq!(replies[1].text.trim(), "implemented");
            assert_eq!(replies[2].text.trim(), "checked");
            assert_eq!(f.submit(text, key).unwrap()["task_id"], first["task_id"]);
            db.set_assumed_intent(
                f.chat.id,
                &AssumedIntentConfig {
                    enabled: false,
                    timeout_minutes: 15,
                },
            )
            .unwrap();
            let hold = f.submit("new task hold", Uuid::new_v4()).unwrap();
            let next = Uuid::new_v4();
            assert!(f.submit(text, next).unwrap().get("task_id").is_none());
            tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_request(&f.state, f.chat.id, next),
            )
            .await
            .unwrap();
            assert_eq!(
                db.message_page(f.chat.id, None, Some(next)).unwrap()[1]
                    .text
                    .trim(),
                "estimated"
            );
            f.stop(hold["message_id"].as_i64().unwrap(), false)
                .await
                .unwrap();
            f.wait_for(|h| h[4].status == ReplyStatus::Stopped).await;
        }

        #[tokio::test]
        async fn multiple_workers_share_one_request_and_keep_separate_checks_and_history() {
            let f = Fixture::new().await;
            let db = &f.state.store;
            let key = Uuid::new_v4();
            let text = "Sort contacts. Audit logs.";
            let first = f.submit(text, key).unwrap();
            tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_request(&f.state, f.chat.id, key),
            )
            .await
            .unwrap();
            let h = db.messages(f.chat.id, None).unwrap();
            assert_eq!(h.len(), 5);
            assert!(h.iter().all(|m| m.status == ReplyStatus::Completed));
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
            let spoken = send(State(f.state.clone()), Path(f.chat.id),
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
                        answer_to: None,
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
        async fn switching_target_during_subagent_locks_running_task_and_applies_to_next_turn() {
            let f = Fixture::new().await;
            let started = f.dir.join("gated-started");
            let release = f.dir.join("gated-release");
            let gated_script = format!(
                r#"model="$2"; prompt="$3"
                case "$prompt" in
                    *"ACE completion check:"*) echo "gated-check:$model" ;;
                    *)
                        : > '{started}'
                        i=0
                        while [ ! -f '{release}' ] && [ "$i" -lt 250 ]; do
                            sleep 0.02
                            i=$((i + 1))
                        done
                        echo "gated-run:$model"
                        ;;
                esac"#,
                started = started.display(),
                release = release.display(),
            );
            let alt_script = r#"model="$2"; echo "alt-run:$model""#;
            for (id, script) in [("gated", gated_script.as_str()), ("alt", alt_script)] {
                let launcher = serde_json::from_value(json!({
                    "provider": "custom",
                    "label": id,
                    "command": ["/bin/sh", "-c", script, id],
                    "model_flag": "--model"
                }))
                .unwrap();
                f.state.launchers.lock().insert(id.into(), launcher);
            }
            f.state
                .providers
                .lock()
                .iter_mut()
                .find(|p| p.kind == AgentProviderKind::Antigravity)
                .unwrap()
                .installed = true;

            let gated: ChatTarget = serde_json::from_value(json!({
                "provider": "custom", "launcher": "gated", "model": "model-a"
            }))
            .unwrap();
            let agy_full: ChatTarget = serde_json::from_value(json!({
                "provider": "antigravity", "model": "gemini-4-neon-xhigh", "mode": "full-access"
            }))
            .unwrap();
            let agy_default: ChatTarget = serde_json::from_value(json!({
                "provider": "antigravity", "model": "gemini-4-carbon-medium", "mode": "default"
            }))
            .unwrap();
            let alt: ChatTarget = serde_json::from_value(json!({
                "provider": "custom", "launcher": "alt", "model": "model-b"
            }))
            .unwrap();

            assert_eq!(
                change(
                    State(f.state.clone()),
                    Path(Uuid::new_v4()),
                    Json(alt.clone())
                )
                .await
                .unwrap_err()
                .0,
                StatusCode::NOT_FOUND
            );

            let chat = change(State(f.state.clone()), Path(f.chat.id), Json(gated.clone()))
                .await
                .unwrap()
                .0;
            assert_eq!(chat.target, gated);

            let first = dispatch_turn(
                f.state.clone(),
                f.chat.id,
                Send {
                    workspace_id: None,
                    answer_to: None,
                    target: gated.clone(),
                    request_id: Uuid::new_v4(),
                    text: "gated work".into(),
                    dictated: false,
                    task_id: None,
                    new_task: true,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let first_task: Uuid = serde_json::from_value(first["task_id"].clone()).unwrap();
            let first_reply = first["message_id"].as_i64().unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !started.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();

            // Switching into and out of Antigravity Full access or to another
            // provider/model must succeed while a subagent is running.
            for next in [&agy_full, &agy_default, &alt] {
                let updated = change(State(f.state.clone()), Path(f.chat.id), Json(next.clone()))
                    .await
                    .unwrap()
                    .0;
                assert_eq!(updated.target, *next);
                assert_eq!(updated.active_subagents, 1);
            }
            assert_eq!(
                f.state
                    .chat_runs
                    .lock()
                    .get(&(f.chat.id, RunId::Task(first_task)))
                    .unwrap()
                    .target,
                gated
            );

            // Adjusting a locked subagent under different chat settings still requires matching settings.
            let mismatch = dispatch_turn(
                f.state.clone(),
                f.chat.id,
                Send {
                    workspace_id: None,
                    answer_to: None,
                    target: alt.clone(),
                    request_id: Uuid::new_v4(),
                    text: "adjust gated".into(),
                    dictated: false,
                    task_id: Some(first_task),
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap_err();
            assert_eq!(mismatch.0, StatusCode::CONFLICT);
            assert_eq!(mismatch.1.0["choose_task"], true);

            // A new turn runs immediately on the new target while the first stays locked.
            let second = dispatch_turn(
                f.state.clone(),
                f.chat.id,
                Send {
                    workspace_id: None,
                    answer_to: None,
                    target: alt.clone(),
                    request_id: Uuid::new_v4(),
                    text: "alt work".into(),
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let second_reply = second["message_id"].as_i64().unwrap();
            let h = f
                .wait_for(|h| {
                    h.iter()
                        .any(|m| m.id == second_reply && m.status == ReplyStatus::Completed)
                })
                .await;
            let second_msg = h.iter().find(|m| m.id == second_reply).unwrap();
            assert_eq!(second_msg.text.trim(), "alt-run:model-b");
            assert_eq!(second_msg.target, alt);
            assert_eq!(
                h.iter().find(|m| m.id == first_reply).unwrap().status,
                ReplyStatus::Running
            );

            std::fs::write(&release, "").unwrap();
            let h = f
                .wait_for(|h| {
                    h.iter().any(|m| {
                        m.role == "check"
                            && m.task_id == Some(first_task)
                            && m.status == ReplyStatus::Completed
                    })
                })
                .await;
            let first_msg = h.iter().find(|m| m.id == first_reply).unwrap();
            let check_msg = h
                .iter()
                .find(|m| m.role == "check" && m.task_id == Some(first_task))
                .unwrap();
            assert_eq!(first_msg.text.trim(), "gated-run:model-a");
            assert_eq!(first_msg.target, gated);
            assert_eq!(check_msg.text.trim(), "gated-check:model-a");
            assert_eq!(check_msg.target, gated);
            assert_eq!(find(&f.state, f.chat.id).unwrap().target, alt);
        }

        #[tokio::test]
        async fn queued_updates_never_replace_a_worker_or_answer_a_later_approval() {
            for outcome in ["stop", "fail", "ask first"] {
                let f = Fixture::new().await;
                let db = &f.state.store;
                db.set_completion_check(f.chat.id, false).unwrap();
                let active = f
                    .submit(&format!("new task queue gate {outcome}"), Uuid::new_v4())
                    .unwrap();
                f.wait_for(|h| h[1].text.contains("waiting for gate")).await;
                let message = active["message_id"].as_i64().unwrap();
                let rejected = f.submit("Use blue instead", Uuid::new_v4()).unwrap_err();
                assert_eq!(rejected.1.0["can_queue"], true);
                let queue = |request_id: Uuid, after: i64| {
                    let body = json!({
                        "provider":"custom", "launcher":"fixture", "text":"Use blue instead",
                        "task_id":active["task_id"], "request_id":request_id, "queue_after_message_id":after
                    });
                    send(
                        State(f.state.clone()),
                        Path(f.chat.id),
                        Json(serde_json::from_value(body).unwrap()),
                    )
                };
                assert_eq!(
                    queue(Uuid::new_v4(), message + 1).await.unwrap_err().0,
                    StatusCode::CONFLICT
                );
                let request = Uuid::new_v4();
                let saved = queue(request, message).await.unwrap().0;
                assert_eq!(saved["queued"], true);
                assert_eq!(
                    queue(request, message).await.unwrap().0["message_id"],
                    saved["message_id"]
                );
                assert_eq!(
                    queue(Uuid::new_v4(), message).await.unwrap_err().0,
                    StatusCode::CONFLICT
                );
                let mut pending = std::pin::pin!(wait_for_request(&f.state, f.chat.id, request));
                assert!(futures_util::poll!(&mut pending).is_pending());
                assert_eq!(
                    db.chat(f.chat.id).unwrap().unwrap().active_messages,
                    [message]
                );
                if outcome == "stop" {
                    f.stop(message, false).await.unwrap();
                } else {
                    std::fs::write(PathBuf::from(&f.chat.workspace_path).join("release"), "")
                        .unwrap();
                }
                tokio::time::timeout(Duration::from_secs(5), &mut pending)
                    .await
                    .unwrap();
                let h = f
                    .wait_for(|h| h.iter().all(|m| m.status != ReplyStatus::Running))
                    .await;
                // The original run can still get its own failure review.
                assert_eq!(h.len(), if outcome == "fail" { 5 } else { 4 }, "{outcome}");
                let last_pass = if outcome == "fail" {
                    assert_eq!(h[4].role, "check");
                    h[4].id
                } else {
                    message
                };
                assert_eq!(h[3].status, ReplyStatus::Skipped);
                assert!(h[3].text.is_empty());
                assert_eq!(h[1].needs_input, outcome == "ask first");
                if outcome == "ask first" {
                    let approval = db
                        .card_reply(f.chat.id, message, h[1].task_id)
                        .unwrap()
                        .unwrap();
                    assert!(approval.1);
                    assert!(!db.chat(f.chat.id).unwrap().unwrap().pending_inputs[0].superseded);
                }
                assert_eq!(
                    db.context_tasks(f.chat.id, None, None, 10).unwrap()[0].id,
                    last_pass
                );
                assert!(
                    !db.task_context(f.chat.id, h[1].task_id)
                        .unwrap()
                        .contains("Use blue instead")
                );
            }
        }

        #[tokio::test]
        async fn only_an_explicit_restart_can_replace_a_one_shot_worker() {
            let f = Fixture::new().await;
            f.state
                .store
                .set_completion_check(f.chat.id, false)
                .unwrap();
            let original = Uuid::new_v4();
            let active = f.submit("new task hold", original).unwrap();
            let mut waiting = std::pin::pin!(wait_for_request(&f.state, f.chat.id, original));
            assert!(futures_util::poll!(&mut waiting).is_pending());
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
            assert!(futures_util::poll!(&mut waiting).is_ready());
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
        async fn late_handoff_cannot_arm_approval_after_a_new_main_instruction() {
            for (later, can_proceed) in [
                ("Do not install anything.", false),
                ("new task separate work", true),
            ] {
                let f = Fixture::new().await;
                let db = &f.state.store;
                db.set_completion_check(f.chat.id, false).unwrap();
                db.set_assumed_intent(
                    f.chat.id,
                    &AssumedIntentConfig {
                        enabled: true,
                        timeout_minutes: 15,
                    },
                )
                .unwrap();
                // Dispatch both before yielding to the router. Its handoff and
                // the worker's recommendation arrive after the second send.
                let first = Uuid::new_v4();
                let second = Uuid::new_v4();
                let initial = f.submit("Prepare proposal", first).unwrap();
                f.submit(later, second).unwrap();
                assert_eq!(
                    f.submit("Prepare proposal", first).unwrap()["message_id"],
                    initial["message_id"]
                );
                for key in [first, second] {
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        wait_for_request(&f.state, f.chat.id, key),
                    )
                    .await
                    .unwrap();
                }
                let chat = find(&f.state, f.chat.id).unwrap();
                assert_eq!(chat.pending_inputs.len(), 1);
                assert!(chat.pending_inputs[0].task_id.is_some());
                assert!(chat.pending_inputs[0].requires_approval);
                assert_eq!(chat.pending_clarification.is_some(), can_proceed, "{later}");
                assert_eq!(db.messages(f.chat.id, None).unwrap().len(), 4);
            }
        }

        #[tokio::test]
        async fn toggling_intent_does_not_revive_an_in_flight_approval() {
            let f = Fixture::new().await;
            let set_enabled = |enabled| {
                assumed_intent_setting(
                    State(f.state.clone()),
                    Path(f.chat.id),
                    Json(AssumedIntentConfig {
                        enabled,
                        timeout_minutes: 15,
                    }),
                )
            };
            let _ = set_enabled(true).await.unwrap();
            let key = Uuid::new_v4();
            f.submit("new task Prepare proposal", key).unwrap();
            let _ = set_enabled(false).await.unwrap();
            let _ = set_enabled(true).await.unwrap();
            f.wait_for(|h| h[1].needs_input).await;
            let chat = find(&f.state, f.chat.id).unwrap();
            assert!(chat.pending_inputs[0].requires_approval);
            assert!(chat.pending_clarification.is_none());
        }

        #[tokio::test]
        async fn unresolved_blockers_never_trigger_a_successful_check() {
            for request in ["new task blocked worker", "new task long answer"] {
                let f = Fixture::new().await;
                let key = Uuid::new_v4();
                f.submit(request, key).unwrap();
                tokio::time::timeout(
                    Duration::from_secs(5),
                    wait_for_request(&f.state, f.chat.id, key),
                )
                .await
                .unwrap();
                let h = f.state.store.messages(f.chat.id, None).unwrap();
                assert_eq!(h.len(), 2, "{request} unexpectedly started a check");
                assert!(h[1].needs_input, "{request} lost the blocker");
            }
        }

        #[tokio::test]
        async fn blank_worker_cannot_be_verified_and_review_blockers_remain_visible() {
            for request in ["new task blank worker", "new task blocked review"] {
                let f = Fixture::new().await;
                let key = Uuid::new_v4();
                f.submit(request, key).unwrap();
                tokio::time::timeout(
                    Duration::from_secs(5),
                    wait_for_request(&f.state, f.chat.id, key),
                )
                .await
                .unwrap();
                let h = f.state.store.messages(f.chat.id, None).unwrap();
                if request.ends_with("blank worker") {
                    assert_eq!(h.len(), 2);
                    assert_eq!(h[1].status, ReplyStatus::Failed);
                    assert!(h[1].error.as_ref().unwrap().contains("without an answer"));
                } else {
                    assert_eq!(h.len(), 3);
                    assert_eq!(h[2].role, "check");
                    assert!(h[2].needs_input);
                    let chat = find(&f.state, f.chat.id).unwrap();
                    assert_eq!(chat.pending_inputs[0].message_id, h[2].id);
                }
            }
        }

        #[tokio::test]
        async fn invalid_review_instructions_never_restart_the_worker_or_claim_success() {
            for request in ["new task empty review", "new task unsafe review"] {
                let f = Fixture::new().await;
                let key = Uuid::new_v4();
                f.submit(request, key).unwrap();
                tokio::time::timeout(
                    Duration::from_secs(5),
                    wait_for_request(&f.state, f.chat.id, key),
                )
                .await
                .unwrap();
                let h = f.state.store.messages(f.chat.id, None).unwrap();
                assert_eq!(h.len(), 3, "{request} restarted a worker");
                assert_eq!(h[2].status, ReplyStatus::Failed);
                assert!(!h[2].text.contains("[[ACE_ORCH_"));
            }
        }

        #[tokio::test]
        async fn correction_interrupts_consultation_and_resumes_only_the_latest_request() {
            let f = Fixture::new().await;
            f.state
                .store
                .set_completion_check(f.chat.id, false)
                .unwrap();
            let key = Uuid::new_v4();
            let active = f.submit("new task consulting worker", key).unwrap();
            let marker = PathBuf::from(&f.chat.workspace_path).join("consulting");
            tokio::time::timeout(Duration::from_secs(5), async {
                while !marker.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let latest = Uuid::new_v4();
            let result = dispatch_turn(f.state.clone(), f.chat.id, serde_json::from_value(json!({
                "provider":"custom","launcher":"fixture","request_id":latest,"text":"Use blue instead",
                "task_id":active["task_id"],"replace_message_id":active["message_id"]
            })).unwrap()).unwrap();
            assert_eq!(result["task_id"], active["task_id"]);
            tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_request(&f.state, f.chat.id, latest),
            )
            .await
            .unwrap();
            let h = f.state.store.messages(f.chat.id, None).unwrap();
            assert_eq!(h.len(), 6);
            assert_eq!(h[1].status, ReplyStatus::Adjusted);
            assert_eq!(h[3].text.trim(), "Which option matches the new request?");
            assert!(!h[3].needs_input);
            assert_eq!(h[4].role, "orchestrator");
            assert_eq!(h[4].text.trim(), "Use the blue theme.");
            assert_eq!(h[5].status, ReplyStatus::Completed);
            assert_eq!(h[5].text.trim(), "Applied latest change.");
            assert!(h[3..].iter().all(|m| m.request_id == latest));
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
    fn sidebar_questions_are_independent_of_auto_proceed() {
        assert!(!needs_user_response("Unblocked: all tests pass."));
        assert!(!safe_directive("Blocked: cannot continue."));
        for card in [
            r#"{"kind":"clarify","questions":[{"label":"Title","type":"text"}]}"#,
            r#"{"kind":"decision","requires_approval":true,"options":[{"name":"Yes"},{"name":"No"}]}"#,
            r#"{"kind":"plan","steps":[{"title":"Check"}]}"#,
        ] {
            let reply = format!("```ace-ui\n{card}\n```");
            assert!(asks_for_input(&reply));
            assert!(extract_pending_clarification(&reply, 1, 1, Utc::now()).is_none());
        }
        assert!(asks_for_input("Which option would you prefer?"));
        assert!(asks_for_input("Can you confirm the branch?"));
        for text in [
            "All done. Anything else?",
            "```ace-ui\ninvalid\n```",
            "```ace-ui\n{\"kind\":\"decision\",\"options\":[]}\n```",
            "```ace-ui\n{\"kind\":\"findings\",\"title\":\"Review\"}\n```",
        ] {
            assert!(!asks_for_input(text));
        }
    }

    #[test]
    fn first_device_offer_waits_until_a_recommendation_exists() {
        let now = Utc::now();
        for (description, device) in [
            ("my phone", "phone"),
            ("the tablet", "tablet"),
            ("Build-7", "Build-7"),
            ("my Lab_2", "Lab_2"),
        ] {
            let card = install_offer(
                &format!("Installed on {description}?"),
                &intent::Choices::default(),
            );
            // First status offer has no recommendation yet, so Assumed Intent waits.
            assert!(extract_pending_clarification(&card, 18, 15, now).is_none());

            // Once a recommendation is added (e.g. from repeated choices), Assumed
            // Intent automatically arms an approval countdown using the visible card.
            let mut data = extract_ace_ui_blocks(&card).remove(0);
            data["options"][0]["recommended"] = json!(true);
            data["options"][0]["recommended_summary"] = data["options"][0]["summary"].clone();
            let wrap = |v: &Value| format!("```ace-ui\n{v}\n```");
            let pending = extract_pending_clarification(&wrap(&data), 18, 15, now).unwrap();
            assert!(pending.approved);
            assert!(pending.recommended_answer.contains(&format!("my {device}")));
            assert!(pending.summary.contains(&format!("my {device}")));

            // If the non-approval option is recommended instead, it arms as a routine choice.
            data["options"][0]["recommended"] = json!(false);
            data["options"][1]["recommended"] = json!(true);
            let leave = extract_pending_clarification(&wrap(&data), 18, 15, now).unwrap();
            assert!(!leave.approved);
        }
        for q in ["Is it installed?", "Installed on my phone and computer?"] {
            let reply = install_offer(q, &intent::Choices::default());
            assert!(extract_ace_ui_blocks(&reply)[0]["options"][0]["requires_approval"].is_null());
        }
    }

    #[test]
    fn approval_card_with_recommendation_arms_using_only_visible_action() {
        let now = Utc::now();
        let card = r#"```ace-ui
{"kind":"decision","requires_approval":true,"title":"Share proof?","options":[{"name":"Send","recommended":true,"recommended_summary":"Editor only","prompt":"Hidden text"},{"name":"Wait"}]}
```"#;
        let approval = extract_pending_clarification(card, 7, 15, now).unwrap();
        assert!(approval.approved);
        assert_eq!(approval.message_id, 7);
        assert_eq!(approval.summary, "Editor only");
        assert!(
            approval
                .recommended_answer
                .contains("Share proof?\nSend\nEditor only")
        );
        assert!(!approval.recommended_answer.contains("Hidden text"));
        for rejected in [
            card.replace(r#""title":"Share proof?","#, ""),
            card.replace("recommended\":true", "recommended\":false"),
            card.replace("\"Wait\"", "\"Wait\",\"recommended\":true"),
            card.replace("Editor only", "Always allow updates"),
            format!("{card}\n{card}"),
        ] {
            assert!(extract_pending_clarification(&rejected, 7, 15, now).is_none());
        }

        // Alias fields (`label`/`description` and card-level `recommended_summary`) also arm cleanly.
        let alias_card = r#"```ace-ui
{"kind":"decision","requires_approval":true,"title":"Screen prompts?","recommended_summary":"Lease GPU briefly","options":[{"label":"Screen now","description":"Run 8 calls","recommended":true},{"label":"Skip","description":"Stay on CPU"}]}
```"#;
        let alias = extract_pending_clarification(alias_card, 8, 15, now).unwrap();
        assert!(alias.approved);
        assert_eq!(alias.summary, "Lease GPU briefly");
        assert!(
            alias
                .recommended_answer
                .contains("Screen prompts?\nScreen now\nLease GPU briefly")
        );
    }

    #[test]
    fn extracts_assumed_intent_clarifications_without_false_positives() {
        let now = Utc::now();
        // Structured clarification with a recommended option
        let clarify = r#"Quick check before I edit the DB:

```ace-ui
{"kind":"clarify","title":"Database choice","recommended_summary":"Migrate to PostgreSQL","questions":[{"id":"db","label":"Primary DB","type":"choice","options":[{"value":"sqlite","label":"SQLite"},{"value":"pg","label":"PostgreSQL","recommended":true}]}]}
```"#;
        let p = extract_pending_clarification(clarify, 7, 30, now).unwrap();
        assert_eq!(p.message_id, 7);
        assert_eq!(p.summary, "Migrate to PostgreSQL");
        assert!(p.recommended_answer.contains("PostgreSQL"));

        // The timer resumes with the displayed action, not the hidden button prompt.
        let decision = r#"```ace-ui
{"kind":"decision","title":"Queue backend","options":[{"name":"Redis"},{"name":"pg-boss","recommended":true,"recommended_summary":"Use the existing database","prompt":"Hidden extra work"}]}
```"#;
        let d = extract_pending_clarification(decision, 8, 15, now).unwrap();
        assert_eq!(d.summary, "Use the existing database");
        assert!(d.recommended_answer.contains("go with pg-boss"));
        assert!(d.recommended_answer.contains(&d.summary));
        assert!(!d.recommended_answer.contains("Hidden extra work"));
        for ambiguous in [
            decision.replace(r#""name":"Redis""#, r#""name":"Redis","recommended":true"#),
            decision.replace(r#""recommended":true"#, r#""scores":[5,5]"#),
            decision.replace(
                r#""recommended":true"#,
                r#""recommended":true,"requires_approval":"true""#,
            ),
            format!("{decision}\n{clarify}"),
        ] {
            assert!(extract_pending_clarification(&ambiguous, 8, 15, now).is_none());
        }

        // Plain-text clarification question with recommendation
        let plain = "Before I proceed, which approach do you prefer? I recommend using incremental migrations.";
        let q = extract_pending_clarification(plain, 9, 20, now).unwrap();
        assert!(q.summary.contains("incremental migrations"));

        for approval in [
            "Should I install the update on your phone?",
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
            ("Installed on my phone?", "Yes."),
            ("Installed on my phone?", "No. Should I install it?"),
            ("Installed on my phone? Status only.", "No."),
            ("Does it work?", "No."),
        ] {
            assert!(!missing_install_offer(q, a));
        }
        // A polite closing should never arm the timer.
        let normal =
            "All 47 tests pass and the patch is deployed. Let me know if you need anything else?";
        assert!(extract_pending_clarification(normal, 10, 30, now).is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dismiss_needs_input_broadcasts_and_blocks_approval_replay() {
        let dir = std::env::temp_dir().join(format!("ace-dismiss-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();
        let launcher = serde_json::from_value(json!({
            "provider": "custom", "label": "Fixture", "command": ["/bin/true"]
        }))
        .unwrap();
        state.launchers.lock().insert("fixture".into(), launcher);
        let req = serde_json::from_value(json!({
            "workspace_id": state.scratch_id, "provider": "custom", "launcher": "fixture"
        }))
        .unwrap();
        let chat = create(State(state.clone()), Json(req)).await.unwrap().0;
        let reply = state
            .store
            .start_turn(chat.id, &chat.target, Uuid::new_v4(), "offer")
            .unwrap();
        state
            .store
            .append_reply(
                reply,
                "```ace-ui\n{\"kind\":\"decision\",\"requires_approval\":true,\"title\":\"Deploy?\",\"options\":[{\"name\":\"Deploy\"},{\"name\":\"Skip\"}]}\n```",
            )
            .unwrap();
        state
            .store
            .finish_reply_with_input(reply, ReplyStatus::Completed, None, true)
            .unwrap();

        let mut events = state.events.subscribe();
        let updated = dismiss_needs_input(
            State(state.clone()),
            Path(chat.id),
            Some(Json(DismissNeedsInput {
                message_id: Some(reply),
                message_ids: None,
            })),
        )
        .await
        .unwrap()
        .0;
        assert!(updated.pending_inputs.is_empty());
        assert_eq!(updated.attention, None);
        let ServerEvent::ChatUpdated(evt) = events.try_recv().unwrap() else {
            panic!("expected ChatUpdated broadcast on dismiss")
        };
        assert_eq!(evt.id, chat.id);
        assert!(evt.pending_inputs.is_empty());

        // Empty message_ids or specifying both message_id and message_ids must fail with 400.
        assert_eq!(
            dismiss_needs_input(
                State(state.clone()),
                Path(chat.id),
                Some(Json(DismissNeedsInput {
                    message_id: None,
                    message_ids: Some(Vec::new()),
                })),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            dismiss_needs_input(
                State(state.clone()),
                Path(chat.id),
                Some(Json(DismissNeedsInput {
                    message_id: Some(reply),
                    message_ids: Some(vec![reply]),
                })),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::BAD_REQUEST
        );

        // Replaying the dismissed approval card is rejected with 409 Conflict.
        let replay = dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: chat.target.clone(),
                request_id: Uuid::new_v4(),
                text: "Go with Deploy.".into(),
                answer_to: Some(reply),
                dictated: false,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        );
        assert_eq!(replay.unwrap_err().0, StatusCode::CONFLICT);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unmarked_decision_card_with_approval_keywords_never_arms_routine_timer() {
        let now = Utc::now();
        for unmarked in [
            "Before I proceed, which API key should I use? I recommend the default.",
            "Should I delete the old data? I recommend proceeding.",
            "Should I start the deployment? I recommend proceeding.",
            r#"Should I install this patch now?
```ace-ui
{"kind":"decision","title":"Next step","options":[{"name":"Install now","recommended":true,"recommended_summary":"Install the patch"},{"name":"Skip"}]}
```"#,
            r#"```ace-ui
{"kind":"decision","title":"Deploy to production?","options":[{"name":"Deploy","recommended":true},{"name":"Wait"}]}
```"#,
            r#"```ace-ui
{"kind":"decision","requires_approval":false,"title":"Grant permission","options":[{"name":"Approve","recommended":true},{"name":"Deny"}]}
```"#,
        ] {
            assert!(
                extract_pending_clarification(unmarked, 11, 15, now).is_none(),
                "expected refusal for: {unmarked}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn card_reply_works_after_target_switch_while_timers_stay_target_locked() {
        let dir = std::env::temp_dir().join(format!("ace-card-switch-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();
        for id in ["alpha", "beta"] {
            let launcher = serde_json::from_value(json!({
                "provider": "custom", "label": id, "command": ["/bin/sh", "-c", "echo ok"]
            }))
            .unwrap();
            state.launchers.lock().insert(id.into(), launcher);
        }
        let alpha: ChatTarget = serde_json::from_value(json!({
            "provider": "custom", "launcher": "alpha"
        }))
        .unwrap();
        let beta: ChatTarget = serde_json::from_value(json!({
            "provider": "custom", "launcher": "beta"
        }))
        .unwrap();
        let chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "alpha",
                    "completion_check": false,
                    "assumed_intent": { "enabled": true, "timeout_minutes": 15 }
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;

        // Create a completed approval card and a completed routine card under `alpha`.
        let approval_reply = state
            .store
            .start_turn(chat.id, &alpha, Uuid::new_v4(), "offer")
            .unwrap();
        state
            .store
            .append_reply(
                approval_reply,
                "```ace-ui\n{\"kind\":\"decision\",\"requires_approval\":true,\"title\":\"Deploy?\",\"options\":[{\"name\":\"Deploy\",\"recommended\":true},{\"name\":\"Skip\"}]}\n```",
            )
            .unwrap();
        state
            .store
            .finish_reply_with_input(approval_reply, ReplyStatus::Completed, None, true)
            .unwrap();
        let due = Utc::now() - chrono::Duration::seconds(1);
        let routine_reply = state
            .store
            .start_turn(chat.id, &alpha, Uuid::new_v4(), "layout")
            .unwrap();
        state
            .store
            .append_reply(
                routine_reply,
                "```ace-ui\n{\"kind\":\"decision\",\"title\":\"Layout\",\"options\":[{\"name\":\"Compact\",\"recommended\":true},{\"name\":\"Full\"}]}\n```",
            )
            .unwrap();
        state
            .store
            .finish_reply_with_input(routine_reply, ReplyStatus::Completed, None, false)
            .unwrap();
        state
            .store
            .set_pending_clarification(
                chat.id,
                Some(&PendingClarification {
                    message_id: routine_reply,
                    approved: false,
                    recommended_answer: "go with Compact.".into(),
                    summary: "Compact".into(),
                    proceed_at: due,
                }),
            )
            .unwrap();

        // Switch the chat's active model/launcher to `beta`.
        let switched = change(State(state.clone()), Path(chat.id), Json(beta.clone()))
            .await
            .unwrap()
            .0;
        assert_eq!(switched.target, beta);

        // Auto-proceeding the due routine countdown must fail because settings changed,
        // and must restore `needs_input` on `routine_reply` so the card stays open!
        process_due_clarifications(&state).await;
        let after_due = find(&state, chat.id).unwrap();
        assert!(after_due.pending_clarification.is_none());
        assert!(
            after_due
                .pending_inputs
                .iter()
                .any(|p| p.message_id == routine_reply),
            "expected routine_reply to regain needs_input after failed auto-proceed"
        );

        // Manual click on both cards now succeeds under `beta`, and replay on approval still returns 409.
        assert!(
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: beta.clone(),
                    request_id: Uuid::new_v4(),
                    text: "Go with Compact.".into(),
                    answer_to: Some(routine_reply),
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .is_ok()
        );
        assert!(
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: beta.clone(),
                    request_id: Uuid::new_v4(),
                    text: "Go with Deploy.".into(),
                    answer_to: Some(approval_reply),
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .is_ok()
        );
        assert_eq!(
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: beta.clone(),
                    request_id: Uuid::new_v4(),
                    text: "Go with Deploy.".into(),
                    answer_to: Some(approval_reply),
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn routine_countdown_cancel_restores_needs_input_and_newer_prompt_is_cleared_by_free_text()
     {
        let dir = std::env::temp_dir().join(format!("ace-routine-cancel-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();
        let launcher = serde_json::from_value(json!({
            "provider": "custom", "label": "Fixture", "command": ["/bin/sh", "-c", "echo ok"]
        }))
        .unwrap();
        state.launchers.lock().insert("fixture".into(), launcher);
        let chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "fixture",
                    "completion_check": false,
                    "assumed_intent": { "enabled": true, "timeout_minutes": 15 }
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;

        // 1. Cancelling a routine countdown restores needs_input on that card.
        let r1 = state
            .store
            .start_turn(chat.id, &chat.target, Uuid::new_v4(), "ask 1")
            .unwrap();
        state
            .store
            .append_reply(
                r1,
                "```ace-ui\n{\"kind\":\"decision\",\"title\":\"Format\",\"options\":[{\"name\":\"Compact\",\"recommended\":true},{\"name\":\"Wide\"}]}\n```",
            )
            .unwrap();
        state
            .store
            .finish_reply_with_input(r1, ReplyStatus::Completed, None, false)
            .unwrap();
        state
            .store
            .set_pending_clarification(
                chat.id,
                Some(&PendingClarification {
                    message_id: r1,
                    approved: false,
                    recommended_answer: "go with Compact.".into(),
                    summary: "Compact".into(),
                    proceed_at: Utc::now() + chrono::Duration::minutes(15),
                }),
            )
            .unwrap();
        let cancelled = assumed_intent_cancel(
            State(state.clone()),
            Path(chat.id),
            Some(Json(CountdownRequest {
                message_id: Some(r1),
                minutes: None,
            })),
        )
        .await
        .unwrap()
        .0;
        assert!(cancelled.pending_clarification.is_none());
        assert_eq!(
            cancelled.attention,
            Some(ace_protocol::ChatAttention::NeedsInput)
        );
        assert_eq!(
            cancelled
                .pending_inputs
                .iter()
                .map(|p| p.message_id)
                .collect::<Vec<_>>(),
            vec![r1]
        );
        state
            .store
            .dismiss_needs_input(chat.id, Some(&[r1]))
            .unwrap();

        // 2. Older routine countdown + newer needs_input: free-text reply in main chat
        // clears the countdown AND clears the newer needs_input instead of leaving it stuck.
        let older_timer = state
            .store
            .start_turn(chat.id, &chat.target, Uuid::new_v4(), "older timer")
            .unwrap();
        state
            .store
            .finish_reply_with_input(older_timer, ReplyStatus::Completed, None, false)
            .unwrap();
        state
            .store
            .set_pending_clarification(
                chat.id,
                Some(&PendingClarification {
                    message_id: older_timer,
                    approved: false,
                    recommended_answer: "go with A.".into(),
                    summary: "A".into(),
                    proceed_at: Utc::now() + chrono::Duration::minutes(15),
                }),
            )
            .unwrap();
        let newer_question = state
            .store
            .start_turn(chat.id, &chat.target, Uuid::new_v4(), "newer question")
            .unwrap();
        state
            .store
            .append_reply(newer_question, "Which option would you prefer?")
            .unwrap();
        state
            .store
            .finish_reply_with_input(newer_question, ReplyStatus::Completed, None, true)
            .unwrap();

        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: chat.target.clone(),
                request_id: Uuid::new_v4(),
                text: "Use option B".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        )
        .unwrap();
        let after = find(&state, chat.id).unwrap();
        assert!(after.pending_clarification.is_none());
        assert!(
            after.pending_inputs.is_empty(),
            "newer needs_input should be cleared by main-chat free-text reply: {:?}",
            after.pending_inputs
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn subagent_target_routes_workers_and_orchestrator_answers_checks_and_queries() {
        let dir = std::env::temp_dir().join(format!("ace-orch-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();

        // Orchestrator fixture handles: main-chat routing, live queries, question answering, and Auto-check send-back.
        let orch_script = r#"model="$2"; prompt="$3"
        case "$prompt" in
            *"You are the ACE main-thread orchestrator answering a live read-only question"*)
                echo "orch-live($model): Use SQLite WAL mode." ;;
            *"You are the ACE main-thread orchestrator supervising a delegated subagent"*)
                marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_ANSWER_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                printf '%s\nUse SQLite WAL mode and continue (%s).\n' "$marker" "$model" ;;
            *"ACE completion check:"*)
                prev_reply=$(printf '%s\n' "$prompt" | awk '/^Previous response \(possibly truncated\):$/{found=1; buf=""; next} /^ACE completion check:/{found=0} found{buf=buf $0 "\n"} END{printf "%s", buf}')
                case "$prev_reply" in
                    *"GAP_DRAFT"* )
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        if [ -n "$marker" ]; then
                            printf '%s\nAdd the missing verification test (%s).\n' "$marker" "$model"
                        else
                            echo "orch-check-final($model): verified"
                        fi ;;
                    *) echo "orch-check($model): verified" ;;
                esac ;;
            *"main ACE chat"*"Delegate this work"*)
                printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1 ;;
            *"main ACE chat"*"Quick main question"*)
                echo "main-inline($model)" ;;
            *) echo "orch-fallback($model)" ;;
        esac"#;

        // Subagent worker fixture handles: distinct model echo, routine question -> continuation, approval/credential escalation, loop cap, gap -> fixed, and live query hold.
        let worker_started = dir.join("worker-hold-started");
        let worker_release = dir.join("worker-hold-release");
        let worker_script = format!(
            r#"model="$2"; prompt="$3"
        current=$(printf '%s\n' "$prompt" | awk '/^(Current user|User) message:$/{{found=1; buf=""; next}} found{{buf=buf $0 "\n"}} END{{printf "%s", buf}}')
        last_user=$(printf '%s\n' "$prompt" | awk '/^User: /{{u=$0}} END{{print u}}')
        case "$current" in
            *"Loop forever"*)
                echo "Before I proceed, which option should I pick?" ;;
            *"Orchestrator answer & instructions:"*"Use SQLite WAL mode"*)
                if [ "$last_user" = "User: Loop forever" ]; then
                    echo "Before I proceed, which option should I pick?"
                else
                    echo "worker-continued($model): built with WAL"
                fi ;;
            *"Orchestrator review & instructions:"*"Add the missing verification test"*)
                echo "worker-fixed($model): added verification test" ;;
            *"Ask routine question"*)
                printf 'Which database mode should I use?\n\n```ace-ui\n{{"kind":"decision","title":"Database mode","options":[{{"name":"WAL"}},{{"name":"Rollback"}}]}}\n```\n' ;;
            *"Ask approval question"*)
                printf 'Ready to install.\n\n```ace-ui\n{{"kind":"decision","requires_approval":true,"title":"Install update?","options":[{{"name":"Install","requires_approval":true}},{{"name":"Skip"}}]}}\n```\n' ;;
            *"Ask credential question"*)
                echo "Before I proceed, please enter your API key?" ;;
            *"Gap draft work"*)
                echo "GAP_DRAFT initial patch($model)" ;;
            *"Hold for live query"*)
                : > '{started}'
                i=0
                while [ ! -f '{release}' ] && [ "$i" -lt 250 ]; do
                    sleep 0.02
                    i=$((i + 1))
                done
                echo "worker-live-done($model)" ;;
            *"Delegate this work"*)
                echo "worker-delegated($model)" ;;
            *) echo "worker-other($model)" ;;
        esac"#,
            started = worker_started.display(),
            release = worker_release.display(),
        );

        for (id, script) in [("orch", orch_script), ("worker", worker_script.as_str())] {
            let launcher = serde_json::from_value(json!({
                "provider": "custom",
                "label": id,
                "command": ["/bin/sh", "-c", script, id],
                "model_flag": "--model",
                "models": ["orch-1", "worker-1"]
            }))
            .unwrap();
            state.launchers.lock().insert(id.into(), launcher);
        }

        let orch_target: ChatTarget = serde_json::from_value(json!({
            "provider": "custom", "launcher": "orch", "model": "orch-1"
        }))
        .unwrap();
        let worker_target: ChatTarget = serde_json::from_value(json!({
            "provider": "custom", "launcher": "worker", "model": "worker-1"
        }))
        .unwrap();

        let chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "orch",
                    "model": "orch-1"
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;
        assert!(chat.subagent_target.is_none());

        // Set distinct subagent target via PATCH /api/chats/{id}/subagent-target.
        let chat = subagent_target_setting(
            State(state.clone()),
            Path(chat.id),
            Json(SubagentTargetSetting {
                target: Some(worker_target.clone()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(chat.subagent_target.as_ref(), Some(&worker_target));

        let wait_idle = |state: Arc<AppState>, chat_id: Uuid| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let active = state
                        .chat_runs
                        .lock()
                        .keys()
                        .any(|(cid, _)| *cid == chat_id);
                    if !active {
                        return state.store.messages(chat_id, None).unwrap();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap()
        };

        // 1. Main-chat quick question stays on orchestrator; delegated work runs on worker + orchestrator Auto-check.
        let r_inline = dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: Uuid::new_v4(),
                text: "Quick main question".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        )
        .unwrap();
        let msgs = wait_idle(state.clone(), chat.id).await;
        let inline_msg = msgs
            .iter()
            .find(|m| m.id == r_inline["message_id"].as_i64().unwrap())
            .unwrap();
        assert_eq!(inline_msg.target, orch_target);
        assert_eq!(inline_msg.text.trim(), "main-inline(orch-1)");

        let req_del = Uuid::new_v4();
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: req_del,
                text: "Delegate this work".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        )
        .unwrap();
        let msgs = wait_idle(state.clone(), chat.id).await;
        let del_msgs: Vec<_> = msgs.iter().filter(|m| m.request_id == req_del).collect();
        let worker_msg = del_msgs.iter().find(|m| m.role == "assistant").unwrap();
        let check_msg = del_msgs.iter().find(|m| m.role == "check").unwrap();
        assert_eq!(worker_msg.target, worker_target);
        assert_eq!(worker_msg.text.trim(), "worker-delegated(worker-1)");
        assert_eq!(check_msg.target, orch_target);
        assert_eq!(check_msg.text.trim(), "orch-check(orch-1): verified");

        // 2. Subagent routine question -> orchestrator answers visibly & sends worker back to continue!
        let req_q = Uuid::new_v4();
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: req_q,
                text: "Ask routine question".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let msgs = wait_idle(state.clone(), chat.id).await;
        let q_msgs: Vec<_> = msgs.iter().filter(|m| m.request_id == req_q).collect();
        assert!(
            q_msgs.iter().any(|m| m.role == "orchestrator"
                && m.target == orch_target
                && m.text.contains("Use SQLite WAL mode")),
            "expected orchestrator answer row in {q_msgs:?}"
        );
        assert!(
            q_msgs.iter().any(|m| m.role == "assistant"
                && m.target == worker_target
                && m.text.contains("worker-continued(worker-1)")),
            "expected continued worker reply in {q_msgs:?}"
        );
        assert!(
            find(&state, chat.id).unwrap().pending_inputs.is_empty(),
            "answered routine question must not remain in pending_inputs"
        );

        // 3. Approval & credential questions MUST bypass orchestrator and escalate straight to user!
        for prompt in ["Ask approval question", "Ask credential question"] {
            let req = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req,
                    text: prompt.into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: true,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(state.clone(), chat.id).await;
            let turn: Vec<_> = msgs.iter().filter(|m| m.request_id == req).collect();
            assert!(
                !turn.iter().any(|m| m.role == "orchestrator"),
                "{prompt} must never be intercepted by orchestrator"
            );
            assert!(
                turn.iter().any(|m| m.role == "assistant" && m.needs_input),
                "{prompt} must escalate to needs_input"
            );
        }
        state.store.dismiss_needs_input(chat.id, None).unwrap();

        // 4. Hop cap prevents infinite loops: 3 orchestrator answers, then escalates 4th question!
        let req_loop = Uuid::new_v4();
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: req_loop,
                text: "Loop forever".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let msgs = wait_idle(state.clone(), chat.id).await;
        let loop_msgs: Vec<_> = msgs.iter().filter(|m| m.request_id == req_loop).collect();
        let orch_count = loop_msgs
            .iter()
            .filter(|m| m.role == "orchestrator")
            .count();
        assert_eq!(orch_count, usize::from(MAX_ORCHESTRATOR_HOPS));
        assert!(loop_msgs.last().unwrap().needs_input);
        state.store.dismiss_needs_input(chat.id, None).unwrap();

        // 5. Orchestrator Auto-check catches a gap and sends subagent back to continue!
        let req_gap = Uuid::new_v4();
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: req_gap,
                text: "Gap draft work".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let msgs = wait_idle(state.clone(), chat.id).await;
        let gap_msgs: Vec<_> = msgs.iter().filter(|m| m.request_id == req_gap).collect();
        assert!(
            gap_msgs.iter().any(|m| m.role == "check"
                && m.target == orch_target
                && m.text
                    .contains("Orchestrator sent subagent back to continue")),
            "expected Auto-check send-back note in {gap_msgs:?}"
        );
        assert!(
            gap_msgs.iter().any(|m| m.role == "assistant"
                && m.target == worker_target
                && m.text.contains("worker-fixed(worker-1)")),
            "expected fixed subagent continuation in {gap_msgs:?}"
        );
        assert!(
            gap_msgs.iter().any(|m| m.role == "check"
                && m.target == orch_target
                && m.text.contains("orch-check(orch-1): verified")),
            "expected final verified Auto-check in {gap_msgs:?}"
        );
        let retried = dispatch_turn(
            state.clone(),
            chat.id,
            serde_json::from_value(json!({
                "provider":"custom","launcher":"orch","model":"orch-1",
                "request_id":req_gap,"text":"Gap draft work","new_task":true
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(retried["task_id"], json!(gap_msgs[1].task_id));
        assert!(retried.get("task_ids").is_none());

        // 6. Live mid-run orchestrator query: answers routine questions, escalates approvals, enforces rate limit!
        state.store.set_completion_check(chat.id, false).unwrap();
        let held = dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: Uuid::new_v4(),
                text: "Hold for live query".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let held_task: Uuid = serde_json::from_value(held["task_id"].clone()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !worker_started.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap();

        // Missing task_id rejected with 400.
        assert_eq!(
            orchestrator_query(
                State(state.clone()),
                Path(chat.id),
                Json(OrchestratorQuery {
                    question: "Any preference?".into(),
                    task_id: None,
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::BAD_REQUEST
        );

        // Routine live query answered by orchestrator model.
        let q1 = orchestrator_query(
            State(state.clone()),
            Path(chat.id),
            Json(OrchestratorQuery {
                question: "Which SQLite journal mode?".into(),
                task_id: Some(held_task),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(q1["action"], "answer");
        assert!(q1["answer"].as_str().unwrap().contains("orch-live(orch-1)"));
        assert_eq!(q1["queries_remaining"], MAX_ORCHESTRATOR_QUERIES - 1);

        // Approval live query deterministically escalates.
        let q2 = orchestrator_query(
            State(state.clone()),
            Path(chat.id),
            Json(OrchestratorQuery {
                question: "Can I install this APK on the phone?".into(),
                task_id: Some(held_task),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(q2["action"], "escalate");

        // Exhaust remaining queries -> 7th returns 429 Too Many Requests.
        for _ in 2..MAX_ORCHESTRATOR_QUERIES {
            let _ = orchestrator_query(
                State(state.clone()),
                Path(chat.id),
                Json(OrchestratorQuery {
                    question: "Can I install this?".into(),
                    task_id: Some(held_task),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            orchestrator_query(
                State(state.clone()),
                Path(chat.id),
                Json(OrchestratorQuery {
                    question: "One more?".into(),
                    task_id: Some(held_task),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::TOO_MANY_REQUESTS
        );

        std::fs::write(&worker_release, "").unwrap();
        let _ = wait_idle(state.clone(), chat.id).await;

        // Querying after task finished returns 409 Conflict.
        assert_eq!(
            orchestrator_query(
                State(state.clone()),
                Path(chat.id),
                Json(OrchestratorQuery {
                    question: "Late question?".into(),
                    task_id: Some(held_task),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );

        // Reset subagent_target to None -> delegated work falls back to orchestrator model.
        let reset = subagent_target_setting(
            State(state.clone()),
            Path(chat.id),
            Json(SubagentTargetSetting { target: None }),
        )
        .await
        .unwrap()
        .0;
        assert!(reset.subagent_target.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn approval_cards_notify_without_timer_and_survive_main_chat_free_text() {
        let dir = std::env::temp_dir().join(format!("ace-approval-vis-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let script = r#"prompt="$1"
current=$(printf '%s\n' "$prompt" | awk '/^(Current user|User) message:$/{found=1; buf=""; next} found{buf=buf $0 "\n"} END{printf "%s", buf}')
case "$current" in
  *"Offer untimed approval"*)
    printf 'Progress line from earlier.\n\nFinished work.\n\n```ace-ui\n{"kind":"decision","title":"Ship v70 to Fold?","options":[{"name":"Commit only","recommended":true},{"name":"Install on Fold","requires_approval":true}]}\n```\n' ;;
  *"Offer timed approval"*)
    printf '```ace-ui\n{"kind":"decision","requires_approval":true,"title":"Install staged build?","options":[{"name":"Install now","recommended":true,"requires_approval":true,"recommended_summary":"Install on Fold only."},{"name":"Leave as is"}]}\n```\n' ;;
  *)
    printf 'Status reply.\n' ;;
esac"#;

        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();
        let launcher = serde_json::from_value(json!({
            "provider": "custom",
            "label": "Approval Fixture",
            "command": ["/bin/sh", "-c", script, "approval-fixture"]
        }))
        .unwrap();
        state
            .launchers
            .lock()
            .insert("approval-fixture".into(), launcher);
        let target: ChatTarget = serde_json::from_value(json!({
            "provider": "custom",
            "launcher": "approval-fixture"
        }))
        .unwrap();
        let chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "approval-fixture",
                    "title": "Main ACE agent",
                    "completion_check": false,
                    "assumed_intent": { "enabled": false, "timeout_minutes": 15 }
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;
        let wait_idle = |state: Arc<AppState>, chat_id: Uuid| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let active = state
                        .chat_runs
                        .lock()
                        .keys()
                        .any(|(cid, _)| *cid == chat_id);
                    if !active {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("chat did not become idle");
        };

        // 1. Untimed approval card emits ChatFinished with requires_approval + card title
        // (not the earlier progress line) and survives an untargeted free-text status check.
        let mut events = state.events.subscribe();
        let res = dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: target.clone(),
                request_id: Uuid::new_v4(),
                text: "Offer untimed approval".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let approval_id = res["message_id"].as_i64().unwrap();
        let _ = wait_idle(state.clone(), chat.id).await;

        let mut finished_evt = None;
        while let Ok(evt) = events.try_recv() {
            if let ServerEvent::ChatFinished {
                message_id,
                turn_done: true,
                needs_input,
                requires_approval,
                summary,
                ..
            } = evt
                && message_id == approval_id
            {
                finished_evt = Some((needs_input, requires_approval, summary));
            }
        }
        let (ni, ra, sum) = finished_evt.expect("expected ChatFinished event");
        assert!(ni, "expected needs_input=true on ChatFinished");
        assert!(ra, "expected requires_approval=true on ChatFinished");
        assert_eq!(sum.as_deref(), Some("Approval needed: Ship v70 to Fold?"));

        // Sending an untargeted main-chat status check must preserve the open approval card.
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: target.clone(),
                request_id: Uuid::new_v4(),
                text: "Where are we up to?".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        )
        .unwrap();
        let _ = wait_idle(state.clone(), chat.id).await;
        let after_status = find(&state, chat.id).unwrap();
        assert_eq!(
            after_status.attention,
            Some(ace_protocol::ChatAttention::NeedsInput)
        );
        assert_eq!(after_status.pending_inputs.len(), 1);
        assert_eq!(after_status.pending_inputs[0].message_id, approval_id);
        assert!(after_status.pending_inputs[0].requires_approval);
        assert!(after_status.pending_inputs[0].superseded);
        state.store.dismiss_needs_input(chat.id, None).unwrap();

        // 2. Armed approval countdown interrupted by untargeted free-text cancels the timer
        // for safety, while keeping the approval card open for manual choice or dismissal.
        state
            .store
            .set_assumed_intent(
                chat.id,
                &AssumedIntentConfig {
                    enabled: true,
                    timeout_minutes: 15,
                },
            )
            .unwrap();
        let timed = dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: target.clone(),
                request_id: Uuid::new_v4(),
                text: "Offer timed approval".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let timed_id = timed["message_id"].as_i64().unwrap();
        let _ = wait_idle(state.clone(), chat.id).await;
        assert_eq!(
            find(&state, chat.id)
                .unwrap()
                .pending_clarification
                .as_ref()
                .map(|p| (p.message_id, p.approved)),
            Some((timed_id, true))
        );
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: target.clone(),
                request_id: Uuid::new_v4(),
                text: "Wait, what changed in this build?".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        )
        .unwrap();
        let _ = wait_idle(state.clone(), chat.id).await;
        let after_interrupt = find(&state, chat.id).unwrap();
        assert!(
            after_interrupt.pending_clarification.is_none(),
            "free-text reply must cancel auto-approval countdown"
        );
        assert_eq!(
            after_interrupt
                .pending_inputs
                .iter()
                .map(|p| p.message_id)
                .collect::<Vec<_>>(),
            vec![timed_id],
            "interrupted approval card must remain open instead of collapsing to Answered"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_subagent_approval_escalates_approves_denies_and_revokes_on_stop() {
        let dir = std::env::temp_dir().join(format!("ace-live-approve-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();

        let started = dir.join("worker-started");
        let release = dir.join("worker-release");
        let orch_script = r#"prompt="$1"
        case "$prompt" in
            *"answering a live read-only question"*)
                marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_ESCALATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                printf '%s User never stated whether v1 format may be dropped.\n' "$marker" ;;
            *) echo "ok" ;;
        esac"#;
        let worker_script = format!(
            r#": > '{started}'
            i=0
            while [ ! -f '{release}' ] && [ "$i" -lt 400 ]; do
                sleep 0.02
                i=$((i + 1))
            done
            echo "worker finished""#,
            started = started.display(),
            release = release.display(),
        );
        for (id, script) in [("orch", orch_script), ("worker", worker_script.as_str())] {
            let launcher = serde_json::from_value(json!({
                "provider": "custom",
                "label": id,
                "command": ["/bin/sh", "-c", script, id],
            }))
            .unwrap();
            state.launchers.lock().insert(id.into(), launcher);
        }
        let orch_target: ChatTarget =
            serde_json::from_value(json!({"provider": "custom", "launcher": "orch"})).unwrap();
        let worker_target: ChatTarget =
            serde_json::from_value(json!({"provider": "custom", "launcher": "worker"})).unwrap();
        let chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "orch",
                    "subagent_target": worker_target,
                    "completion_check": false
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;

        let mut events = state.events.subscribe();
        let held = dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: Uuid::new_v4(),
                text: "Hold for live approvals".into(),
                answer_to: None,
                dictated: false,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        let task_id: Uuid = serde_json::from_value(held["task_id"].clone()).unwrap();
        let msg_id = held["message_id"].as_i64().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !started.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap();

        // 1. Orchestrator runs, isn't sure -> emits escalate_marker -> creates live SubagentApproval!
        let q1 = orchestrator_query(
            State(state.clone()),
            Path(chat.id),
            Json(OrchestratorQuery {
                question: "Should I drop compatibility with v1 config files?".into(),
                task_id: Some(task_id),
                title: Some("Drop v1 config?".into()),
                detail: Some("Removes legacy parser".into()),
                approval: false,
                escalate_to_user: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(q1["action"], "pending_user");
        let app1: Uuid = serde_json::from_value(q1["approval_id"].clone()).unwrap();
        let live_chat = find(&state, chat.id).unwrap();
        assert_eq!(live_chat.subagent_approvals.len(), 1);
        assert_eq!(live_chat.subagent_approvals[0].id, app1);
        assert_eq!(live_chat.subagent_approvals[0].title, "Drop v1 config?");
        assert!(
            live_chat.subagent_approvals[0]
                .orchestrator_note
                .as_deref()
                .unwrap()
                .contains("never stated")
        );

        // Verify ChatSubagentApprovalRequested event was broadcast.
        let mut saw_evt = false;
        while let Ok(evt) = events.try_recv() {
            if let ServerEvent::ChatSubagentApprovalRequested {
                id, task_id: tid, ..
            } = evt
                && id == app1
                && tid == task_id
            {
                saw_evt = true;
            }
        }
        assert!(saw_evt, "expected ChatSubagentApprovalRequested event");

        // Archiving is blocked while a live subagent approval is pending.
        assert_eq!(
            archive_setting(
                State(state.clone()),
                Path(chat.id),
                Json(ArchiveSetting { archived: true }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );

        // Concurrent long-poll wakes immediately when user approves with guidance note.
        let poll_state = state.clone();
        let poll_chat = chat.id;
        let poll_handle = tokio::spawn(async move {
            let res = poll_subagent_approval(
                State(poll_state),
                Path((poll_chat, app1)),
                Query(PollSubagentApprovalQuery {
                    task_id: Some(task_id),
                    wait_ms: 5_000,
                }),
            )
            .await
            .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(res.into_body(), 65536).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        });
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;

        let after_approve = decide_subagent_approval(
            State(state.clone()),
            Path((chat.id, app1)),
            Json(DecideSubagentApproval {
                decision: SubagentDecision::Approve,
                note: Some("Yes, log a deprecation warning".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(after_approve.subagent_approvals.is_empty());

        let polled = poll_handle.await.unwrap();
        assert_eq!(polled["action"], "approved");
        assert_eq!(polled["approved"], true);
        assert_eq!(polled["note"], "Yes, log a deprecation warning");

        // Replaying the same approval returns 409 Conflict.
        assert_eq!(
            decide_subagent_approval(
                State(state.clone()),
                Path((chat.id, app1)),
                Json(DecideSubagentApproval {
                    decision: SubagentDecision::Deny,
                    note: None,
                }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );

        // 2. Explicit approval request -> user denies with reason.
        let q2 = orchestrator_query(
            State(state.clone()),
            Path(chat.id),
            Json(OrchestratorQuery {
                question: "Can I delete old backups?".into(),
                task_id: Some(task_id),
                title: Some("Delete backups?".into()),
                detail: None,
                approval: true,
                escalate_to_user: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(q2["action"], "pending_user");
        let app2: Uuid = serde_json::from_value(q2["approval_id"].clone()).unwrap();
        let _ = decide_subagent_approval(
            State(state.clone()),
            Path((chat.id, app2)),
            Json(DecideSubagentApproval {
                decision: SubagentDecision::Deny,
                note: Some("Keep them until Friday".into()),
            }),
        )
        .await
        .unwrap();
        let deny_res = poll_subagent_approval(
            State(state.clone()),
            Path((chat.id, app2)),
            Query(PollSubagentApprovalQuery {
                task_id: Some(task_id),
                wait_ms: 0,
            }),
        )
        .await
        .unwrap();
        let deny_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(deny_res.into_body(), 65536)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(deny_json["action"], "denied");
        assert_eq!(deny_json["approved"], false);
        assert_eq!(deny_json["note"], "Keep them until Friday");

        // 3. Stopping the task immediately revokes any pending approval and rejects late decisions.
        let q3 = orchestrator_query(
            State(state.clone()),
            Path(chat.id),
            Json(OrchestratorQuery {
                question: "Can I push branch?".into(),
                task_id: Some(task_id),
                title: None,
                detail: None,
                approval: true,
                escalate_to_user: true,
            }),
        )
        .await
        .unwrap()
        .0;
        let app3: Uuid = serde_json::from_value(q3["approval_id"].clone()).unwrap();
        assert_eq!(find(&state, chat.id).unwrap().subagent_approvals.len(), 1);
        stop(
            State(state.clone()),
            Path(chat.id),
            Json(Stop {
                message_id: msg_id,
                queued_only: false,
                active_only: true,
            }),
        )
        .await
        .unwrap();
        assert!(find(&state, chat.id).unwrap().subagent_approvals.is_empty());
        assert_eq!(
            decide_subagent_approval(
                State(state.clone()),
                Path((chat.id, app3)),
                Json(DecideSubagentApproval {
                    decision: SubagentDecision::Approve,
                    note: None,
                }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
        let cancel_res = poll_subagent_approval(
            State(state.clone()),
            Path((chat.id, app3)),
            Query(PollSubagentApprovalQuery {
                task_id: Some(task_id),
                wait_ms: 0,
            }),
        )
        .await
        .unwrap();
        let cancel_json: Value = serde_json::from_slice(
            &axum::body::to_bytes(cancel_res.into_body(), 65536)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cancel_json["action"], "cancelled");

        std::fs::write(&release, "").unwrap();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if !state
                    .chat_runs
                    .lock()
                    .keys()
                    .any(|(cid, _)| *cid == chat.id)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loop_intent_omits_empty_boilerplate_and_emits_only_with_repeated_choices() {
        let db = ace_core::store::AceStore::open_in_memory().unwrap();
        let target: ChatTarget =
            serde_json::from_value(json!({"provider":"codex","mode":"dontAsk"})).unwrap();
        let chat: Chat = serde_json::from_value(json!({
            "id": Uuid::new_v4(),
            "title": "Loop intent",
            "provider": "codex",
            "mode": "dontAsk",
            "workspace_path": ".",
            "updated_at": Utc::now(),
            "completion_check": true
        }))
        .unwrap();
        db.create_chat(&chat).unwrap();
        db.set_assumed_intent(
            chat.id,
            &AssumedIntentConfig {
                enabled: true,
                timeout_minutes: 15,
            },
        )
        .unwrap();
        // With no repeated choices yet, loop_intent must emit zero boilerplate.
        assert!(loop_intent(&db, chat.id).is_empty());

        let seed = |request: &str, answer: &str| {
            let id = db
                .start_turn(chat.id, &target, Uuid::new_v4(), request)
                .unwrap();
            db.append_reply(id, answer).unwrap();
            db.finish_reply(id, ReplyStatus::Completed, None).unwrap();
        };
        let card = r#"```ace-ui
{"kind":"decision","title":"Layout","options":[{"name":"Compact"},{"name":"Detailed"}]}
```"#;
        for _ in 0..2 {
            seed("Format report", card);
            seed("Go with Compact.", "Done");
        }
        let intent_text = loop_intent(&db, chat.id);
        assert!(intent_text.contains("[ACE Assumed Intent — loop]"));
        assert!(intent_text.contains("Compact"));
        assert!(!intent_text.ends_with('\n'));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn continuations_and_checks_deduplicate_prompts_and_dictated_loop_goal_stays_clean() {
        let dir = std::env::temp_dir().join(format!("ace-dedup-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();
        let check_dump = dir.join("check.prompt");
        let cont_dump = dir.join("cont.prompt");
        let orch_script = format!(
            r#"prompt="$1"
            case "$prompt" in
                *"ACE completion check:"*)
                    printf '%s' "$prompt" > '{check_dump}'
                    marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                    if printf '%s' "$prompt" | grep -q "GAP_ONCE"; then
                        printf '%s\nAdd the missing unit test for edge cases.\n' "$marker"
                    else
                        echo "All verified."
                    fi ;;
                *) echo "orch ok" ;;
            esac"#,
            check_dump = check_dump.display(),
        );
        let worker_script = format!(
            r#"prompt="$1"
            current=$(printf '%s\n' "$prompt" | awk '/^(Current user|User) message:$/{{found=1; buf=""; next}} found{{buf=buf $0 "\n"}} END{{printf "%s", buf}}')
            case "$current" in
                *"Orchestrator review & instructions:"*)
                    printf '%s' "$prompt" > '{cont_dump}'
                    echo "Finished with edge case test." ;;
                *) echo "GAP_ONCE initial draft" ;;
            esac"#,
            cont_dump = cont_dump.display(),
        );
        for (id, script) in [
            ("orch", orch_script.as_str()),
            ("worker", worker_script.as_str()),
        ] {
            let launcher = serde_json::from_value(json!({
                "provider": "custom",
                "label": id,
                "command": ["/bin/sh", "-c", script, id],
            }))
            .unwrap();
            state.launchers.lock().insert(id.into(), launcher);
        }
        let orch_target: ChatTarget =
            serde_json::from_value(json!({"provider":"custom","launcher":"orch"})).unwrap();
        let worker_target: ChatTarget =
            serde_json::from_value(json!({"provider":"custom","launcher":"worker"})).unwrap();
        let chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "orch",
                    "subagent_target": worker_target,
                    "completion_check": true,
                    "assumed_intent": { "enabled": true, "timeout_minutes": 15 }
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;

        let req = Uuid::new_v4();
        dispatch_turn(
            state.clone(),
            chat.id,
            Send {
                workspace_id: None,
                target: orch_target.clone(),
                request_id: req,
                text: "UNIQUE_USER_SCOPE_TOKEN implement parser".into(),
                answer_to: None,
                dictated: true,
                task_id: None,
                new_task: true,
                replace_message_id: None,
            },
        )
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if !state
                    .chat_runs
                    .lock()
                    .keys()
                    .any(|(cid, _)| *cid == chat.id)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();

        let check_prompt = std::fs::read_to_string(&check_dump).unwrap();
        assert!(!check_prompt.contains("You are the ACE task subagent"));
        assert!(!check_prompt.contains("[ACE Assumed Intent"));
        assert!(!check_prompt.contains("[ACE tools]"));
        assert!(check_prompt.contains("ACE completion check:"));

        let cont_prompt = std::fs::read_to_string(&cont_dump).unwrap();
        // Original user request appears once (in history), not duplicated into Current user message.
        assert_eq!(cont_prompt.matches("UNIQUE_USER_SCOPE_TOKEN").count(), 1);
        // Orchestrator review appears once (in Current user message), not duplicated in history.
        assert_eq!(
            cont_prompt
                .matches("Add the missing unit test for edge cases.")
                .count(),
            1
        );
        // Typed orchestrator continuation must not inject speech-to-text hint.
        assert!(!cont_prompt.contains("[ACE dictation]"));

        // Direct-start loop from a dictated message must not bake DICTATION_HINT into goal.
        let loop_chat = create(
            State(state.clone()),
            Json(
                serde_json::from_value(json!({
                    "workspace_id": state.scratch_id,
                    "provider": "custom",
                    "launcher": "worker",
                    "completion_check": false
                }))
                .unwrap(),
            ),
        )
        .await
        .unwrap()
        .0;
        let lc: ChatLoopConfig = serde_json::from_value(json!({
            "methodology": "ralph_perpetual",
            "clarify_before_run": false,
            "infinite": false,
            "max_iterations": 1,
            "verify_command": "true"
        }))
        .unwrap();
        state.store.set_chat_loop(loop_chat.id, Some(&lc)).unwrap();
        let res = dispatch_turn(
            state.clone(),
            loop_chat.id,
            Send {
                workspace_id: None,
                target: worker_target,
                request_id: Uuid::new_v4(),
                text: "Keep tests green".into(),
                answer_to: None,
                dictated: true,
                task_id: None,
                new_task: false,
                replace_message_id: None,
            },
        )
        .unwrap();
        let loop_id: Uuid = serde_json::from_value(res["loop_id"].clone()).unwrap();
        let lp = state
            .loops
            .list()
            .into_iter()
            .find(|l| l.id == loop_id)
            .unwrap();
        assert_eq!(lp.config.goal, "Keep tests green");
        assert!(!lp.config.goal.contains("[ACE dictation]"));
        let noop: ace_loops::engine::LoopEventCallback = Arc::new(|_| {});
        let _ = state.loops.stop(loop_id, &noop);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    mod dynamic_routing {
        use super::*;
        use ace_protocol::AgentProfile;
        use std::time::Duration;

        async fn wait_idle(state: &Arc<AppState>, chat_id: Uuid) -> Vec<ace_protocol::ChatMessage> {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let active = state
                        .chat_runs
                        .lock()
                        .keys()
                        .any(|(cid, _)| *cid == chat_id);
                    if !active {
                        return state.store.messages(chat_id, None).unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap()
        }

        #[tokio::test]
        async fn dynamic_per_subagent_routing_split_targets_profiles_and_guards() {
            let dir = std::env::temp_dir().join(format!("ace-dyn-route-{}", Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let state =
                AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None)
                    .unwrap();
            // Isolate completely from host PATH providers.
            state.providers.lock().clear();

            let prompt_dump = dir.join("main-prompt.txt");
            let orch_script = format!(
                r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"main ACE chat"*"Use saved profile"*)
                        printf '%s' "$prompt" > '{dump}'
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"profile":"Fast Cheap"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Sort contacts. Audit logs."*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"split_before":["Audit logs."],"targets":[{{"launcher":"cheap","model":"mini","effort":"low"}},{{"launcher":"strong","model":"pro","effort":"high"}}]}}\n' "$marker" ;;
                    *"main ACE chat"*"Try disabled worker"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"off"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Escalate mode"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"boxed","mode":"full-access"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Safe boxed work"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"boxed"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Pinned override"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"cheap"}}}}\n' "$marker" ;;
                    *) echo "orch-reply" ;;
                esac"#,
                dump = prompt_dump.display(),
            );

            // Echo received flags (--model/--mode/--effort) so tests assert exact CLI args.
            let worker_echo = r#"tag="$0"; model=""; mode=""; effort=""; prompt=""
                while [ "$#" -gt 0 ]; do
                    case "$1" in
                        --model) model="$2"; shift 2 ;;
                        --mode) mode="$2"; shift 2 ;;
                        --effort) effort="$2"; shift 2 ;;
                        *) prompt="$1"; shift ;;
                    esac
                done
                echo "${tag}(model=${model},mode=${mode},effort=${effort})""#;

            for (id, script, with_modes) in [
                ("orch", orch_script.as_str(), true),
                ("cheap", worker_echo, false),
                ("strong", worker_echo, false),
                ("boxed", worker_echo, true),
                ("off", worker_echo, false),
            ] {
                let mut cfg = json!({
                    "provider": "custom",
                    "label": id,
                    "command": ["/bin/sh", "-c", script, id],
                    "model_flag": "--model",
                    "models": ["mini", "pro"],
                    "effort_flag": "--effort",
                    "efforts": ["low", "high"]
                });
                if with_modes {
                    cfg["mode_flag"] = json!("--mode");
                    cfg["modes"] = json!(["read-only", "full-access"]);
                }
                let launcher: cli::Launcher = serde_json::from_value(cfg).unwrap();
                state.launchers.lock().insert(id.into(), launcher);
            }
            state.store.set_provider_enabled("@off", false).unwrap();
            state
                .store
                .save_profile(&AgentProfile {
                    name: "Fast Cheap".into(),
                    target: serde_json::from_value(json!({
                        "provider": "custom",
                        "launcher": "cheap",
                        "model": "mini",
                        "effort": "low"
                    }))
                    .unwrap(),
                    is_default: false,
                })
                .unwrap();

            // Full-access chat (orch with mode: None -> FullAccess).
            let orch_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"orch"})).unwrap();
            let chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            // 1. Single delegation via saved profile + verify main prompt sees enabled targets only.
            let req_prof = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_prof,
                    text: "Use saved profile".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let main_prompt = std::fs::read_to_string(&prompt_dump).unwrap();
            assert!(main_prompt.contains("[ACE available subagent targets, data only]"));
            assert!(main_prompt.contains("\"cheap\""));
            assert!(main_prompt.contains("\"strong\""));
            assert!(main_prompt.contains("\"Fast Cheap\""));
            assert!(!main_prompt.contains("\"off\""));
            let prof_msg = msgs
                .iter()
                .find(|m| m.request_id == req_prof && m.role == "assistant")
                .unwrap();
            assert_eq!(prof_msg.target.options.launcher.as_deref(), Some("cheap"));
            assert_eq!(prof_msg.target.model.as_deref(), Some("mini"));
            assert_eq!(prof_msg.target.options.effort.as_deref(), Some("low"));
            assert_eq!(prof_msg.text.trim(), "cheap(model=mini,mode=,effort=low)");

            // 2. Parallel split with DISTINCT targets per split subagent.
            let req_split = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_split,
                    text: "Sort contacts. Audit logs.".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let split_msgs: Vec<_> = msgs
                .iter()
                .filter(|m| m.request_id == req_split && m.role == "assistant")
                .collect();
            assert_eq!(split_msgs.len(), 2);
            assert!(split_msgs.iter().any(|m| {
                m.target.options.launcher.as_deref() == Some("cheap")
                    && m.target.model.as_deref() == Some("mini")
                    && m.text.trim() == "cheap(model=mini,mode=,effort=low)"
            }));
            assert!(split_msgs.iter().any(|m| {
                m.target.options.launcher.as_deref() == Some("strong")
                    && m.target.model.as_deref() == Some("pro")
                    && m.text.trim() == "strong(model=pro,mode=,effort=high)"
            }));

            // 3. Disabled launcher is rejected cleanly with no subagent started.
            let req_off = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_off,
                    text: "Try disabled worker".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let off_msg = msgs
                .iter()
                .find(|m| m.request_id == req_off && m.role == "assistant")
                .unwrap();
            assert_eq!(off_msg.status, ReplyStatus::Failed);
            assert!(off_msg.task_id.is_none());
            assert!(
                off_msg
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("disabled")
            );

            // 4. Read-only chat caps subagent mode automatically and blocks explicit escalation.
            let ro_orch: ChatTarget = serde_json::from_value(json!({
                "provider": "custom",
                "launcher": "orch",
                "mode": "read-only"
            }))
            .unwrap();
            let ro_chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "mode": "read-only",
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            let req_esc = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                ro_chat.id,
                Send {
                    workspace_id: None,
                    target: ro_orch.clone(),
                    request_id: req_esc,
                    text: "Escalate mode".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, ro_chat.id).await;
            let esc_msg = msgs
                .iter()
                .find(|m| m.request_id == req_esc && m.role == "assistant")
                .unwrap();
            assert_eq!(esc_msg.status, ReplyStatus::Failed);
            assert!(
                esc_msg
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("permission mode")
            );

            let req_safe = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                ro_chat.id,
                Send {
                    workspace_id: None,
                    target: ro_orch.clone(),
                    request_id: req_safe,
                    text: "Safe boxed work".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, ro_chat.id).await;
            let safe_msg = msgs
                .iter()
                .find(|m| m.request_id == req_safe && m.role == "assistant")
                .unwrap();
            assert_eq!(safe_msg.status, ReplyStatus::Completed);
            assert_eq!(safe_msg.target.options.launcher.as_deref(), Some("boxed"));
            assert_eq!(safe_msg.target.options.mode.as_deref(), Some("read-only"));
            assert_eq!(safe_msg.text.trim(), "boxed(model=,mode=read-only,effort=)");

            // 5. Pinned scheduled heartbeat cannot dynamically override its agent.
            let pinned_job: ace_core::store::Schedule = serde_json::from_value(json!({
                "id": Uuid::new_v4(),
                "kind": "heartbeat",
                "revision": 1,
                "chat_id": chat.id,
                "workspace_id": state.scratch_id,
                "target": orch_target,
                "run_target": {"provider": "custom", "launcher": "orch"},
                "name": "Pinned check",
                "prompt": "Pinned override",
                "cron": "*/5 * * * *",
                "timezone": "UTC",
                "next_run": Utc::now(),
                "paused": false,
                "max_runs": 1,
                "request_id": Uuid::new_v4()
            }))
            .unwrap();
            state.store.create_schedule(&pinned_job, None).unwrap();
            schedules::tick(&state).await;
            let msgs = wait_idle(&state, chat.id).await;
            let last = msgs.last().unwrap();
            assert_eq!(last.status, ReplyStatus::Failed);
            assert!(
                last.error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("Pinned scheduled")
            );

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn mid_run_and_retry_target_switching_across_check_consultation_and_live_query() {
            let dir = std::env::temp_dir().join(format!("ace-dyn-switch-{}", Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let state =
                AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None)
                    .unwrap();
            state.providers.lock().clear();

            let hold_started = dir.join("hold-started");
            let hold_release = dir.join("hold-release");
            let adjust_started = dir.join("adjust-started");
            let adjust_release = dir.join("adjust-release");

            let orch_script = r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"You are the ACE main-thread orchestrator answering a live read-only question"*"Need heavy lifting"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_SWITCH_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {"target":{"launcher":"strong","model":"pro"}}\nTake over and finish the heavy refactor.\n' "$marker" ;;
                    *"You are the ACE main-thread orchestrator supervising a delegated subagent"*"Stuck blocker"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_ANSWER_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {"target":{"launcher":"strong","model":"pro"}}\nUse WAL mode and complete the migration.\n' "$marker" ;;
                    *"ACE completion check:"*)
                        prev=$(printf '%s\n' "$prompt" | awk '/^Previous response \(possibly truncated\):$/{f=1;b="";next} /^ACE completion check:/{f=0} f{b=b $0 "\n"} END{printf "%s",b}')
                        case "$prev" in
                            *"CHEAP_GAP"*)
                                marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                                printf '%s {"target":{"launcher":"strong","model":"pro"}}\nFix the missed edge case with tests.\n' "$marker" ;;
                            *) echo "check-ok" ;;
                        esac ;;
                    *"main ACE chat"*"Start cheap then"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {"target":{"launcher":"cheap","model":"mini"}}\n' "$marker" ;;
                    *) echo "orch-default" ;;
                esac"#;

            let cheap_script = format!(
                r#"model=""; prompt=""
                while [ "$#" -gt 0 ]; do
                    case "$1" in
                        --model) model="$2"; shift 2 ;;
                        *) prompt="$1"; shift ;;
                    esac
                done
                current=$(printf '%s\n' "$prompt" | awk '/^(Current user|User) message:$/{{f=1;b="";next}} f{{b=b $0 "\n"}} END{{printf "%s",b}}')
                case "$current" in
                    *"Start cheap then check upgrade"*) echo "CHEAP_GAP($model)" ;;
                    *"Start cheap then blocker upgrade"*) echo "Stuck blocker: Before I proceed, which journal mode should I use?" ;;
                    *"Start cheap then live switch"*)
                        : > '{hold_started}'
                        i=0
                        while [ ! -f '{hold_release}' ] && [ "$i" -lt 400 ]; do
                            sleep 0.02
                            i=$((i + 1))
                        done
                        echo "cheap-released($model)" ;;
                    *"Adjust dynamic worker"*)
                        echo "cheap-adjusted($model)" ;;
                    *"Start cheap then adjust"*)
                        : > '{adjust_started}'
                        i=0
                        while [ ! -f '{adjust_release}' ] && [ "$i" -lt 400 ]; do
                            sleep 0.02
                            i=$((i + 1))
                        done
                        echo "cheap-initial($model)" ;;
                    *) echo "cheap-other($model)" ;;
                esac"#,
                hold_started = hold_started.display(),
                hold_release = hold_release.display(),
                adjust_started = adjust_started.display(),
                adjust_release = adjust_release.display(),
            );

            let strong_script = r#"model=""; prompt=""
                while [ "$#" -gt 0 ]; do
                    case "$1" in
                        --model) model="$2"; shift 2 ;;
                        *) prompt="$1"; shift ;;
                    esac
                done
                current=$(printf '%s\n' "$prompt" | awk '/^(Current user|User) message:$/{f=1;b="";next} f{b=b $0 "\n"} END{printf "%s",b}')
                case "$current" in
                    *"Fix the missed edge case"*) echo "strong-fixed-check($model)" ;;
                    *"Use WAL mode and complete"*) echo "strong-resolved-blocker($model)" ;;
                    *"Take over and finish the heavy refactor"*) echo "strong-took-over-live($model)" ;;
                    *) echo "strong-other($model)" ;;
                esac"#;

            for (id, script) in [
                ("orch", orch_script),
                ("cheap", cheap_script.as_str()),
                ("strong", strong_script),
            ] {
                let launcher: cli::Launcher = serde_json::from_value(json!({
                    "provider": "custom",
                    "label": id,
                    "command": ["/bin/sh", "-c", script, id],
                    "model_flag": "--model",
                    "models": ["mini", "pro"]
                }))
                .unwrap();
                state.launchers.lock().insert(id.into(), launcher);
            }

            let orch_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"orch"})).unwrap();
            let chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "completion_check": true
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            // 1. Completion check upgrades subagent from cheap/mini -> strong/pro.
            let req_check = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_check,
                    text: "Start cheap then check upgrade".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn: Vec<_> = msgs.iter().filter(|m| m.request_id == req_check).collect();
            assert!(turn.iter().any(|m| {
                m.role == "assistant"
                    && m.target.options.launcher.as_deref() == Some("cheap")
                    && m.text.contains("CHEAP_GAP(mini)")
            }));
            assert!(turn.iter().any(|m| {
                m.role == "check" && m.text.contains("switched subagent to @strong/pro")
            }));
            assert!(turn.iter().any(|m| {
                m.role == "assistant"
                    && m.target.options.launcher.as_deref() == Some("strong")
                    && m.target.model.as_deref() == Some("pro")
                    && m.text.contains("strong-fixed-check(pro)")
            }));

            // 2. Blocker consultation answers AND upgrades subagent from cheap/mini -> strong/pro.
            let req_blocker = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_blocker,
                    text: "Start cheap then blocker upgrade".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn: Vec<_> = msgs
                .iter()
                .filter(|m| m.request_id == req_blocker)
                .collect();
            assert!(turn.iter().any(|m| {
                m.role == "orchestrator" && m.text.contains("[Switched subagent to @strong/pro]")
            }));
            assert!(turn.iter().any(|m| {
                m.role == "assistant"
                    && m.target.options.launcher.as_deref() == Some("strong")
                    && m.target.model.as_deref() == Some("pro")
                    && m.text.contains("strong-resolved-blocker(pro)")
            }));

            // 3. Live mid-run orchestrator_query switches cheap/mini -> strong/pro while running.
            state.store.set_completion_check(chat.id, false).unwrap();
            let req_live = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_live,
                    text: "Start cheap then live switch".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !hold_started.exists() {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            let live_task_id = state
                .chat_runs
                .lock()
                .keys()
                .find_map(|(cid, key)| match (*cid == chat.id, key) {
                    (true, RunId::Task(tid)) => Some(*tid),
                    _ => None,
                })
                .unwrap();
            let res = orchestrator_query(
                State(state.clone()),
                Path(chat.id),
                Json(OrchestratorQuery {
                    question: "Need heavy lifting on borrow checker".into(),
                    task_id: Some(live_task_id),
                    ..Default::default()
                }),
            )
            .await
            .unwrap()
            .0;
            assert_eq!(res["action"], "switched");
            assert_eq!(res["target"]["launcher"], "strong");
            assert_eq!(res["target"]["model"], "pro");
            let msgs = wait_idle(&state, chat.id).await;
            let live_msgs: Vec<_> = msgs
                .iter()
                .filter(|m| m.task_id == Some(live_task_id))
                .collect();
            assert!(live_msgs.iter().any(|m| {
                m.target.options.launcher.as_deref() == Some("cheap")
                    && m.status == ReplyStatus::Adjusted
            }));
            assert!(live_msgs.iter().any(|m| {
                m.target.options.launcher.as_deref() == Some("strong")
                    && m.status == ReplyStatus::Completed
                    && m.text.contains("strong-took-over-live(pro)")
            }));

            // 4. User adjustment of a dynamically-routed worker succeeds without 409 mismatch.
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: Uuid::new_v4(),
                    text: "Start cheap then adjust".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !adjust_started.exists() {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            let (adj_task, adj_msg_id) = {
                let runs = state.chat_runs.lock();
                runs.iter()
                    .find_map(|((cid, key), run)| match (*cid == chat.id, key) {
                        (true, RunId::Task(tid)) => Some((*tid, run.message)),
                        _ => None,
                    })
                    .unwrap()
            };
            let adj_res = dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: Uuid::new_v4(),
                    text: "Adjust dynamic worker".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: Some(adj_task),
                    new_task: false,
                    replace_message_id: Some(adj_msg_id),
                },
            )
            .unwrap();
            assert_eq!(adj_res["task_id"], json!(adj_task));
            let msgs = wait_idle(&state, chat.id).await;
            let final_adj = msgs
                .iter()
                .rfind(|m| m.task_id == Some(adj_task) && m.role == "assistant")
                .unwrap();
            assert_eq!(final_adj.status, ReplyStatus::Completed);
            assert_eq!(final_adj.target.options.launcher.as_deref(), Some("cheap"));
            assert_eq!(final_adj.text.trim(), "cheap-adjusted(mini)");

            // 5. Mid-run route_reply adjust with {"adjust":1,"target":...} restarts live worker on new target.
            let switch_started = dir.join("route-switch-started");
            let switch_release = dir.join("route-switch-release");
            let hold_launcher: cli::Launcher = serde_json::from_value(json!({
                "provider": "custom",
                "label": "hold_cheap",
                "command": ["/bin/sh", "-c", format!(
                    r#": > '{}'
                    i=0
                    while [ ! -f '{}' ] && [ "$i" -lt 400 ]; do
                        sleep 0.02
                        i=$((i + 1))
                    done
                    echo "hold-finished""#,
                    switch_started.display(),
                    switch_release.display()
                ), "hold_cheap"]
            }))
            .unwrap();
            state
                .launchers
                .lock()
                .insert("hold_cheap".into(), hold_launcher);
            let hold_target: ChatTarget = serde_json::from_value(json!({
                "provider": "custom",
                "launcher": "hold_cheap"
            }))
            .unwrap();
            let switch_chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "subagent_target": hold_target,
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;
            let initial = dispatch_turn(
                state.clone(),
                switch_chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: Uuid::new_v4(),
                    text: "Hold task for route switch".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: true,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let hold_tid: Uuid = serde_json::from_value(initial["task_id"].clone()).unwrap();
            let hold_msg_id = initial["message_id"].as_i64().unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !switch_started.exists() {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();

            // Prepare a main-turn reply and run route_reply with {"adjust":1,"target":{"launcher":"strong","model":"pro"}}.
            let adj_req = Uuid::new_v4();
            let main_reply = state
                .store
                .save_turn(
                    switch_chat.id,
                    &orch_target,
                    adj_req,
                    "Take over and finish the heavy refactor",
                    Assignment::default(),
                )
                .unwrap();
            let orch_launcher = installed(&state, &orch_target).unwrap();
            let switch_dir = PathBuf::from(&switch_chat.workspace_path);
            {
                let mut runs = state.chat_runs.lock();
                let (cancel_tx, _cancel_rx) = oneshot::channel();
                let (upd_tx, _upd_rx) = mpsc::channel(1);
                runs.insert(
                    (switch_chat.id, RunId::Main(main_reply)),
                    Run {
                        request: watch::channel(adj_req).0,
                        message: main_reply,
                        schedule: None,
                        countdown_cancelled: false,
                        activity: None,
                        adjustment: None,
                        checking: false,
                        consulting: false,
                        waiting_approval: None,
                        routing_question: None,
                        team: Default::default(),
                        #[cfg(unix)]
                        browser: None,
                        target: orch_target.clone(),
                        orchestrator_target: orch_target.clone(),
                        orchestrator_launcher: orch_launcher.clone(),
                        dynamic_target: false,
                        context: Default::default(),
                        dir: switch_dir.clone(),
                        orchestrator_queries: 0,
                        orchestrator_hops: 0,
                        subject: "route switch".into(),
                        cancel: Some(cancel_tx),
                        stop_signal: watch::channel(false).0,
                        idle_paused: watch::channel(false).0,
                        restart_signal: watch::channel(false).0,
                        updates: upd_tx,
                        pending: None,
                        in_flight: None,
                        follow_up: None,
                    },
                );
                let main_task = Task {
                    request_id: adj_req,
                    routes: routing::Options {
                        active: vec![(hold_tid, hold_msg_id, "Hold task".into())],
                        capacity: 2,
                        worker_target: Some(hold_target.clone()),
                        context: String::new(),
                        targets_hint: None,
                        ..Default::default()
                    },
                    id: None,
                    reply: main_reply,
                    history_before: main_reply,
                    target: orch_target.clone(),
                    launcher: orch_launcher.clone(),
                    orchestrator_target: orch_target.clone(),
                    orchestrator_launcher: orch_launcher.clone(),
                    dynamic_target: false,
                    orchestrator_hops: 0,
                    text: "Take over and finish the heavy refactor".into(),
                    dictated: false,
                    instructions: String::new(),
                    turn_instructions: String::new(),
                    parallel_context: String::new(),
                    assume_intent: false,
                    adjustment: false,
                };
                route_reply(
                    &state,
                    switch_chat.id,
                    &switch_dir,
                    main_task,
                    r#"{"adjust":1,"target":{"launcher":"strong","model":"pro"}}"#,
                    &mut runs,
                )
                .unwrap();
            }
            let msgs = wait_idle(&state, switch_chat.id).await;
            let switched_msgs: Vec<_> = msgs
                .iter()
                .filter(|m| m.task_id == Some(hold_tid) && m.role == "assistant")
                .collect();
            assert!(
                switched_msgs
                    .iter()
                    .any(|m| { m.id == hold_msg_id && m.status == ReplyStatus::Adjusted })
            );
            assert!(switched_msgs.iter().any(|m| {
                m.target.options.launcher.as_deref() == Some("strong")
                    && m.target.model.as_deref() == Some("pro")
                    && m.status == ReplyStatus::Completed
                    && m.text.contains("strong-took-over-live(pro)")
            }));

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn rate_and_quota_limit_cooldown_and_automatic_orchestrator_fallback() {
            let dir = std::env::temp_dir().join(format!("ace-dyn-limit-{}", Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let state =
                AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None)
                    .unwrap();
            state.providers.lock().clear();

            let flaky_flag = dir.join("flaky-recover");
            let fallback_dump = dir.join("fallback-prompt.txt");
            let next_turn_dump = dir.join("next-turn-prompt.txt");

            let orch_script = format!(
                r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"handling a provider rate, quota, or capacity limit failure"*)
                        printf '%s' "$prompt" > '{fb_dump}'
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_SWITCH_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        abort=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_ABORT_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        case "$prompt" in
                            *"Abort fallback test"*)
                                printf '%s\nNo alternate provider suitable.\n' "$abort" ;;
                            *"Stubborn cooled retry"*)
                                printf '%s {{"target":{{"launcher":"flaky"}}}}\nTry flaky again.\n' "$marker" ;;
                            *"Chained failover"*)
                                if printf '%s' "$prompt" | grep -q 'Failed subagent target: @flaky'; then
                                    printf '%s {{"target":{{"launcher":"quota_hit"}}}}\nTry quota_hit next.\n' "$marker"
                                else
                                    printf '%s {{"target":{{"launcher":"backup"}}}}\nQuota hit too; use backup.\n' "$marker"
                                fi ;;
                            *)
                                printf '%s {{"target":{{"launcher":"backup"}}}}\nContinue from workspace state on backup.\n' "$marker" ;;
                        esac ;;
                    *"main ACE chat"*"Single failover"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"flaky"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Next turn after cooldown"*)
                        printf '%s' "$prompt" > '{next_dump}'
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        if printf '%s' "$prompt" | grep -q '"cooldowns"' && printf '%s' "$prompt" | grep -q '"flaky"'; then
                            printf '%s {{"target":{{"launcher":"backup"}}}}\n' "$marker"
                        else
                            printf '%s {{"target":{{"launcher":"flaky"}}}}\n' "$marker"
                        fi ;;
                    *"main ACE chat"*"Chained failover"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"flaky"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Non limit crash"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"broken"}}}}\n' "$marker" ;;
                    *"main ACE chat"*"Abort fallback test"*|*"main ACE chat"*"Stubborn cooled retry"*|*"main ACE chat"*"Recover flaky"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"flaky"}}}}\n' "$marker" ;;
                    *) echo "orch-ok" ;;
                esac"#,
                fb_dump = fallback_dump.display(),
                next_dump = next_turn_dump.display(),
            );

            let flaky_script = format!(
                r#"if [ -f '{recover}' ]; then
                    echo "flaky-recovered"
                    exit 0
                fi
                echo "HTTP 429 Too Many Requests: rate_limit_exceeded. Retry after 45 seconds." >&2
                exit 1"#,
                recover = flaky_flag.display(),
            );
            let quota_script = r#"echo "RESOURCE_EXHAUSTED: daily quota exceeded"
                exit 1"#;
            let broken_script = r#"echo "SyntaxError: unexpected token on line 429" >&2
                exit 1"#;
            let backup_script = r#"echo "backup-completed""#;

            for (id, script) in [
                ("orch", orch_script.as_str()),
                ("flaky", flaky_script.as_str()),
                ("quota_hit", quota_script),
                ("broken", broken_script),
                ("backup", backup_script),
            ] {
                let launcher: cli::Launcher = serde_json::from_value(json!({
                    "provider": "custom",
                    "label": id,
                    "command": ["/bin/sh", "-c", script, id]
                }))
                .unwrap();
                state.launchers.lock().insert(id.into(), launcher);
            }

            let orch_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"orch"})).unwrap();
            let flaky_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"flaky"})).unwrap();
            let quota_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"quota_hit"}))
                    .unwrap();
            let broken_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"broken"})).unwrap();

            let chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            // 1. Single 429 rate-limit failure -> cooldown recorded + orchestrator automatically fails over to backup!
            let req1 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req1,
                    text: "Single failover".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn1: Vec<_> = msgs.iter().filter(|m| m.request_id == req1).collect();
            assert!(turn1.iter().any(|m| {
                m.role == "assistant" && m.target == flaky_target && m.status == ReplyStatus::Failed
            }));
            assert!(
                turn1.iter().any(|m| {
                    m.role == "orchestrator" && m.text.contains("Switching to @backup")
                })
            );
            assert!(turn1.iter().any(|m| {
                m.role == "assistant"
                    && m.target.options.launcher.as_deref() == Some("backup")
                    && m.status == ReplyStatus::Completed
                    && m.text.trim() == "backup-completed"
            }));
            // Cooldown recorded on flaky, NOT on backup, and no unresolved Error attention.
            let cool = state.target_limits.active_for(&flaky_target).unwrap();
            assert_eq!(cool.kind, limits::LimitKind::RateLimit);
            assert!(cool.remaining_secs <= 45);
            assert_ne!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Error)
            );
            let fb_prompt = std::fs::read_to_string(&fallback_dump).unwrap();
            assert!(fb_prompt.contains("Failed subagent target: @flaky"));
            assert!(fb_prompt.contains("\"cooldowns\""));

            // 2. Subsequent turn sees flaky's cooldown in the routing prompt and picks backup directly.
            let req2 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req2,
                    text: "Next turn after cooldown".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let next_prompt = std::fs::read_to_string(&next_turn_dump).unwrap();
            assert!(next_prompt.contains("\"cooldowns\""));
            assert!(next_prompt.contains("\"flaky\""));
            let turn2: Vec<_> = msgs
                .iter()
                .filter(|m| m.request_id == req2 && m.role == "assistant")
                .collect();
            assert_eq!(turn2.len(), 1);
            assert_eq!(turn2[0].target.options.launcher.as_deref(), Some("backup"));
            assert_eq!(turn2[0].status, ReplyStatus::Completed);

            // 3. Chained failover: flaky (429) -> quota_hit (RESOURCE_EXHAUSTED on stdout) -> backup (Completed).
            state.target_limits.clear(&flaky_target);
            let req3 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req3,
                    text: "Chained failover".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn3: Vec<_> = msgs.iter().filter(|m| m.request_id == req3).collect();
            assert_eq!(turn3.iter().filter(|m| m.role == "orchestrator").count(), 2);
            assert!(turn3.iter().any(|m| {
                m.role == "assistant"
                    && m.target.options.launcher.as_deref() == Some("backup")
                    && m.status == ReplyStatus::Completed
            }));
            assert!(state.target_limits.active_for(&flaky_target).is_some());
            assert_eq!(
                state.target_limits.active_for(&quota_target).unwrap().kind,
                limits::LimitKind::QuotaExceeded
            );

            // 4. Orchestrator abort OR stubborn attempt to re-select cooled-down target ends cleanly in Failed.
            for prompt in ["Abort fallback test", "Stubborn cooled retry"] {
                let req = Uuid::new_v4();
                dispatch_turn(
                    state.clone(),
                    chat.id,
                    Send {
                        workspace_id: None,
                        target: orch_target.clone(),
                        request_id: req,
                        text: prompt.into(),
                        answer_to: None,
                        dictated: false,
                        task_id: None,
                        new_task: false,
                        replace_message_id: None,
                    },
                )
                .unwrap();
                let msgs = wait_idle(&state, chat.id).await;
                let turn: Vec<_> = msgs
                    .iter()
                    .filter(|m| m.request_id == req && m.role == "assistant")
                    .collect();
                assert_eq!(turn.len(), 1, "{prompt} must not loop");
                assert_eq!(turn[0].status, ReplyStatus::Failed);
            }

            // 5. Non-limit error neither records cooldown nor triggers limit fallback.
            let req_err = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_err,
                    text: "Non limit crash".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let err_turn: Vec<_> = msgs.iter().filter(|m| m.request_id == req_err).collect();
            assert!(!err_turn.iter().any(|m| m.role == "orchestrator"));
            assert!(state.target_limits.active_for(&broken_target).is_none());

            // 6. When flaky later succeeds, its cooldown clears automatically.
            std::fs::write(&flaky_flag, "").unwrap();
            assert!(state.target_limits.active_for(&flaky_target).is_some());
            let req_rec = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req_rec,
                    text: "Recover flaky".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let rec = msgs
                .iter()
                .find(|m| m.request_id == req_rec && m.role == "assistant")
                .unwrap();
            assert_eq!(rec.status, ReplyStatus::Completed);
            assert_eq!(rec.text.trim(), "flaky-recovered");
            assert!(state.target_limits.active_for(&flaky_target).is_none());

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn classifies_checkable_vs_non_recoverable_failures() {
            // Always checkable mid-run tool/ACP/timeout failures (even with no prior output).
            for err in [
                "ACE could not verify the target of this Antigravity tool request.",
                "ACE blocked the Antigravity command because it exceeded the 8 KiB review limit.",
                "Antigravity ACP failed during the turn.",
                "Antigravity stopped before completing the turn.",
                "Antigravity returned an empty response.",
                "Antigravity reported an executor failure.",
                "Antigravity timed out after 300s of silence",
                "Agent timed out after five minutes of silence",
                "Agent did not exit after 300s of silence",
                "Antigravity ACP failed during the turn. API timed out after 300 seconds with no answer",
                "Antigravity reported an executor failure. agent executor error: 300s no response from API",
                "Codex: stream disconnected before completion",
                "Upstream 504 Gateway Timeout",
            ] {
                assert!(
                    should_check_failure(Some(err), false),
                    "expected checkable without progress: {err}"
                );
                assert!(
                    should_check_failure(Some(err), true),
                    "expected checkable with progress: {err}"
                );
            }

            // Generic drops / non-zero exits require prior progress so broken binaries don't loop.
            for err in [
                "Antigravity ACP closed unexpectedly. Check agy acp and sign-in on the host.",
                "Codex app server closed before the reply finished",
                "Codex: unexpected tool error",
                "Agent exited without an answer. Check its login and model.",
                "Agent exited (exit status: 1). exit error",
                "Agent reported a failure",
            ] {
                assert!(
                    !should_check_failure(Some(err), false),
                    "must require progress: {err}"
                );
                assert!(
                    should_check_failure(Some(err), true),
                    "expected checkable after progress: {err}"
                );
            }

            // Permission, sandbox, security, auth, config, and stop failures must NEVER auto-check.
            for err in [
                "Antigravity permission denied.",
                "Antigravity permission expired without approval.",
                "ACE could no longer verify the reviewed Antigravity file link.",
                "Antigravity blocked a terminal command outside the sandbox.",
                "ACE blocked the Antigravity request because it could not verify a single file target.",
                "ACE blocked the Antigravity request because it contained disallowed control or formatting characters.",
                "Antigravity did not offer a unique Allow once option for this tool.",
                "Antigravity blocked a terminal command. The selected permissions require approval. Headless sessions cannot request approval.",
                "Tool permissions are disabled during read-only consultation.",
                "Antigravity needs sign-in on the host.",
                "Claude Code needs a fresh login on the host.",
                "Antigravity ACP does not support the selected model (bad) on this host.",
                "Antigravity could not complete session/new. Check agy acp, sign-in and the selected options.",
                "The agent stopped before accepting this adjustment.",
                "HTTP 401 Unauthorized: invalid credentials",
                "Pinned scheduled turns cannot override the agent.",
                "Codex: out of memory after command timeout",
                "Agent exited (1). java.lang.OutOfMemoryError",
                "Agent memory limit exceeded (128 MiB).",
                "Agent exited (1). Cannot allocate memory",
            ] {
                assert!(
                    !should_check_failure(Some(err), false),
                    "must NOT check without progress: {err}"
                );
                assert!(
                    !should_check_failure(Some(err), true),
                    "must NOT check even with progress: {err}"
                );
            }

            // Fallback verdict inference is conservative: only clear verified completion is FalseNegative.
            assert_eq!(
                infer_failure_verdict(
                    "Verified complete — all requested files exist and passed tests."
                ),
                FailureVerdict::FalseNegative
            );
            assert_eq!(
                infer_failure_verdict(
                    "False negative: tests passed with 0 errors and no remaining issues."
                ),
                FailureVerdict::FalseNegative
            );
            assert_eq!(
                infer_failure_verdict("Checked failure: manual action needed."),
                FailureVerdict::ConfirmedFailure
            );
            assert_eq!(
                infer_failure_verdict("Build failed due to missing dependency; cannot continue."),
                FailureVerdict::ConfirmedFailure
            );
        }

        #[tokio::test]
        async fn post_failure_completion_check_can_report_success_or_continue_and_stays_bounded() {
            let dir = std::env::temp_dir().join(format!("ace-fail-check-{}", Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let state =
                AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None)
                    .unwrap();
            state.providers.lock().clear();

            let check_dump = dir.join("failure-check-prompt.txt");
            let cont_flag = dir.join("cont-ran");

            let orch_script = format!(
                r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"ACE failure check:"*)
                        printf '%s' "$prompt" > '{dump}'
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        case "$prompt" in
                            *"Latest user request:"*"Already succeeded on disk"*"Failed subagent error:"*)
                                echo "Verified complete — all requested artifacts already exist and passed checks." ;;
                            *"Latest user request:"*"Resume remaining step"*"Failed subagent error:"*)
                                printf '%s\nWrite specs.json via write_file and finish verification.\n' "$marker" ;;
                            *"Latest user request:"*"Bounded repeated failure"*"Failed subagent error:"*)
                                printf '%s\nTry resuming once.\n' "$marker" ;;
                            *)
                                echo "Checked failure: manual action needed." ;;
                        esac ;;
                    *"ACE completion check:"*)
                        echo "Verified complete — resumed pass passed all checks." ;;
                    *"user message:"*"Already succeeded on disk"*|*"User message:"*"Already succeeded on disk"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker_done"}}}}\n' "$marker" ;;
                    *"user message:"*"Resume remaining step"*|*"User message:"*"Resume remaining step"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker_recover"}}}}\n' "$marker" ;;
                    *"user message:"*"Bounded repeated failure"*|*"User message:"*"Bounded repeated failure"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker_always_fails"}}}}\n' "$marker" ;;
                    *"user message:"*"Sandbox denial must stop"*|*"User message:"*"Sandbox denial must stop"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker_denied"}}}}\n' "$marker" ;;
                    *) echo "orch-ok" ;;
                esac"#,
                dump = check_dump.display(),
            );

            // Worker 1: writes partial progress then exits non-zero (simulating mid-run tool/turn drop).
            let worker_done_script = r#"echo "Wrote all 11 crates before tool drop."
                echo "ACE could not verify the target of this Antigravity tool request." >&2
                exit 1"#;

            // Worker 2: fails on first pass with partial output, succeeds when resumed with orchestrator instructions.
            let worker_recover_script = format!(
                r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"Write specs.json via write_file"*)
                        : > '{flag}'
                        echo "Wrote specs.json via write_file and verified all 11 crates."
                        exit 0 ;;
                    *)
                        echo "Authored 11 crates."
                        echo "ACE blocked the Antigravity command because it exceeded the 8 KiB review limit." >&2
                        exit 1 ;;
                esac"#,
                flag = cont_flag.display(),
            );

            // Worker 3: fails with progress on pass 1, then fails immediately with zero output on continuation.
            let worker_always_fails_script = r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"Try resuming once."*)
                        echo "Agent timed out after 300s of silence" >&2
                        exit 1 ;;
                    *)
                        echo "Partial work before failure."
                        echo "Agent timed out after 300s of silence" >&2
                        exit 1 ;;
                esac"#;

            // Worker 4: fails with an explicit sandbox/permission denial (must NOT trigger post-failure check).
            let worker_denied_script = r#"echo "Partial progress."
                echo "Antigravity blocked a terminal command outside the sandbox." >&2
                exit 1"#;

            for (id, script) in [
                ("orch", orch_script.as_str()),
                ("worker_done", worker_done_script),
                ("worker_recover", worker_recover_script.as_str()),
                ("worker_always_fails", worker_always_fails_script),
                ("worker_denied", worker_denied_script),
            ] {
                let launcher: cli::Launcher = serde_json::from_value(json!({
                    "provider": "custom",
                    "label": id,
                    "command": ["/bin/sh", "-c", script, id]
                }))
                .unwrap();
                state.launchers.lock().insert(id.into(), launcher);
            }

            let orch_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"orch"})).unwrap();
            let chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "completion_check": true
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            // 1. Failure check inspects state and reports success without redoing work.
            let req1 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req1,
                    text: "Already succeeded on disk".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn1: Vec<_> = msgs.iter().filter(|m| m.request_id == req1).collect();
            assert!(turn1.iter().any(|m| {
                m.role == "assistant"
                    && m.status == ReplyStatus::Failed
                    && m.error
                        .as_deref()
                        .is_some_and(|e| e.contains("could not verify the target"))
            }));
            assert!(turn1.iter().any(|m| {
                m.role == "check"
                    && m.status == ReplyStatus::Completed
                    && m.text.contains("Verified complete")
            }));
            assert_eq!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Unread)
            );
            let dumped = std::fs::read_to_string(&check_dump).unwrap();
            assert!(dumped.contains("ACE failure check:"));
            assert!(dumped.contains("Wrote all 11 crates before tool drop."));

            // 2. Failure check sees remaining work and sends subagent back to continue cleanly.
            let req2 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req2,
                    text: "Resume remaining step".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn2: Vec<_> = msgs.iter().filter(|m| m.request_id == req2).collect();
            assert!(cont_flag.exists(), "continuation pass should have run");
            assert!(
                turn2
                    .iter()
                    .any(|m| { m.role == "assistant" && m.status == ReplyStatus::Failed })
            );
            assert!(turn2.iter().any(|m| {
                m.role == "check"
                    && m.text
                        .contains("Orchestrator sent subagent back to continue")
            }));
            assert!(turn2.iter().any(|m| {
                m.role == "assistant"
                    && m.status == ReplyStatus::Completed
                    && m.text.contains("Wrote specs.json via write_file")
            }));
            assert_eq!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Unread)
            );

            // 3. Repeated failure with zero progress on the resumed pass stops immediately without looping.
            let req3 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req3,
                    text: "Bounded repeated failure".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn3: Vec<_> = msgs.iter().filter(|m| m.request_id == req3).collect();
            assert_eq!(turn3.iter().filter(|m| m.role == "check").count(), 1);
            assert_eq!(
                turn3
                    .iter()
                    .filter(|m| m.role == "assistant" && m.status == ReplyStatus::Failed)
                    .count(),
                2
            );
            assert_eq!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Error)
            );

            // 4. Hard permission/sandbox denial NEVER launches a post-failure check.
            let req4 = Uuid::new_v4();
            dispatch_turn(
                state.clone(),
                chat.id,
                Send {
                    workspace_id: None,
                    target: orch_target.clone(),
                    request_id: req4,
                    text: "Sandbox denial must stop".into(),
                    answer_to: None,
                    dictated: false,
                    task_id: None,
                    new_task: false,
                    replace_message_id: None,
                },
            )
            .unwrap();
            let msgs = wait_idle(&state, chat.id).await;
            let turn4: Vec<_> = msgs.iter().filter(|m| m.request_id == req4).collect();
            assert_eq!(turn4.iter().filter(|m| m.role == "check").count(), 0);
            assert_eq!(
                turn4
                    .iter()
                    .filter(|m| m.role == "assistant" && m.status == ReplyStatus::Failed)
                    .count(),
                1
            );

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[tokio::test]
        async fn failure_check_verdicts_direct_chat_recovery_and_bounded_retries() {
            let dir = std::env::temp_dir().join(format!("ace-fail-verdict-{}", Uuid::new_v4()));
            std::fs::create_dir(&dir).unwrap();
            let state =
                AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None)
                    .unwrap();
            state.providers.lock().clear();

            let direct_retry_flag = dir.join("direct-retried");
            let sub_retry_flag = dir.join("sub-retried");

            let orch_script = format!(
                r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"ACE failure check:"*)
                        cont=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_ORCH_CONTINUE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        fn=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_FAILURE_FALSE_NEGATIVE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        cf=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_FAILURE_CONFIRMED_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        case "$prompt" in
                            *"Latest user request:"*"Subagent false negative"*"Failed subagent error:"*)
                                printf '%s\nVerified complete: API finished writing output.json despite the 300s silence alert.\n' "$fn" ;;
                            *"Latest user request:"*"Subagent confirmed failure"*"Failed subagent error:"*)
                                printf '%s\nConfirmed legitimate failure: upstream build script exited 2 with a real compile error.\n' "$cf" ;;
                            *"Latest user request:"*"Subagent retry with auto-check off"*"Failed subagent error:"*)
                                printf '%s\nAPI was still reachable; continue cleanly and verify.\n' "$cont" ;;
                            *"Latest user request:"*"Direct false negative"*"Failed agent error:"*)
                                printf '%s\nVerified complete on direct chat: file was already updated.\n' "$fn" ;;
                            *"Latest user request:"*"Direct retry succeeds"*"Failed agent error:"*)
                                printf '%s\nRetry once on direct chat and report result.\n' "$cont" ;;
                            *"Latest user request:"*"Direct repeated failure"*"Failed agent error:"*)
                                printf '%s\nTry once more.\n' "$cont" ;;
                            *)
                                printf '%s\nConfirmed failure.\n' "$cf" ;;
                        esac ;;
                    *"Failure-check instructions:"*"Retry once on direct chat"*)
                        : > '{direct_flag}'
                        echo "Direct chat succeeded on retry." ;;
                    *"Failure-check instructions:"*"Try once more."*)
                        echo "API timed out after 300 seconds with no answer" >&2
                        exit 1 ;;
                    *"Current user message:"*"Direct false negative"*|*"User message:"*"Direct false negative"*)
                        echo "Antigravity timed out after 300s of silence" >&2
                        exit 1 ;;
                    *"Current user message:"*"Direct retry succeeds"*|*"User message:"*"Direct retry succeeds"*)
                        echo "API timed out after 300 seconds with no answer" >&2
                        exit 1 ;;
                    *"Current user message:"*"Direct repeated failure"*|*"User message:"*"Direct repeated failure"*)
                        echo "API timed out after 300 seconds with no answer" >&2
                        exit 1 ;;
                    *"Current user message:"*"Subagent false negative"*|*"User message:"*"Subagent false negative"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker"}}}}\n' "$marker" ;;
                    *"Current user message:"*"Subagent confirmed failure"*|*"User message:"*"Subagent confirmed failure"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker"}}}}\n' "$marker" ;;
                    *"Current user message:"*"Subagent retry with auto-check off"*|*"User message:"*"Subagent retry with auto-check off"*)
                        marker=$(printf '%s\n' "$prompt" | sed -n 's/.*\(\[\[ACE_DELEGATE_[a-f0-9]*\]\]\).*/\1/p' | head -n 1)
                        printf '%s {{"target":{{"launcher":"worker"}}}}\n' "$marker" ;;
                    *) echo "orch-ok" ;;
                esac"#,
                direct_flag = direct_retry_flag.display(),
            );

            let worker_script = format!(
                r#"prompt=""
                for arg in "$@"; do prompt="$arg"; done
                case "$prompt" in
                    *"Failure-check instructions:"*"API was still reachable"*)
                        : > '{sub_flag}'
                        echo "Subagent succeeded cleanly on bounded retry."
                        exit 0 ;;
                    *"Current user message:"*"Subagent false negative"*|*"User message:"*"Subagent false negative"*)
                        echo "Antigravity timed out after 300s of silence" >&2
                        exit 1 ;;
                    *"Current user message:"*"Subagent confirmed failure"*|*"User message:"*"Subagent confirmed failure"*)
                        echo "API timed out after 300 seconds with no answer" >&2
                        exit 1 ;;
                    *"Current user message:"*"Subagent retry with auto-check off"*|*"User message:"*"Subagent retry with auto-check off"*)
                        echo "API timed out after 300 seconds with no answer" >&2
                        exit 1 ;;
                    *) echo "worker-ok" ;;
                esac"#,
                sub_flag = sub_retry_flag.display(),
            );

            for (id, script) in [
                ("orch", orch_script.as_str()),
                ("worker", worker_script.as_str()),
            ] {
                let launcher: cli::Launcher = serde_json::from_value(json!({
                    "provider": "custom",
                    "label": id,
                    "command": ["/bin/sh", "-c", script, id]
                }))
                .unwrap();
                state.launchers.lock().insert(id.into(), launcher);
            }

            let orch_target: ChatTarget =
                serde_json::from_value(json!({"provider":"custom","launcher":"orch"})).unwrap();
            // Intentionally disable routine completion_check to prove failure verification still runs.
            let chat = create(
                State(state.clone()),
                Json(
                    serde_json::from_value(json!({
                        "workspace_id": state.scratch_id,
                        "provider": "custom",
                        "launcher": "orch",
                        "completion_check": false
                    }))
                    .unwrap(),
                ),
            )
            .await
            .unwrap()
            .0;

            let mut events = state.events.subscribe();
            let send_msg = |text: &str| {
                let req = Uuid::new_v4();
                dispatch_turn(
                    state.clone(),
                    chat.id,
                    Send {
                        workspace_id: None,
                        target: orch_target.clone(),
                        request_id: req,
                        text: text.into(),
                        answer_to: None,
                        dictated: false,
                        task_id: None,
                        new_task: false,
                        replace_message_id: None,
                    },
                )
                .unwrap();
                req
            };

            // 1. Subagent false negative: verdict marker stripped, FalseNegative persisted, attention Unread.
            let req_fn = send_msg("Subagent false negative");
            let msgs = wait_idle(&state, chat.id).await;
            let check_fn = msgs
                .iter()
                .find(|m| m.request_id == req_fn && m.role == "check")
                .expect("expected failure check");
            assert_eq!(
                check_fn.failure_verdict,
                Some(FailureVerdict::FalseNegative)
            );
            assert!(!check_fn.text.contains("[[ACE_FAILURE_"));
            assert!(check_fn.text.contains("Verified complete"));
            assert_eq!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Unread)
            );
            let mut saw_fn_evt = false;
            while let Ok(evt) = events.try_recv() {
                if let ServerEvent::ChatFinished {
                    message_id,
                    turn_done: true,
                    failure_verdict,
                    ..
                } = evt
                    && message_id == check_fn.id
                {
                    assert_eq!(failure_verdict, Some(FailureVerdict::FalseNegative));
                    saw_fn_evt = true;
                }
            }
            assert!(
                saw_fn_evt,
                "expected ChatFinished with FalseNegative verdict"
            );

            // 2. Subagent confirmed failure: verdict ConfirmedFailure, attention Error, event verdict set.
            let req_cf = send_msg("Subagent confirmed failure");
            let msgs = wait_idle(&state, chat.id).await;
            let check_cf = msgs
                .iter()
                .find(|m| m.request_id == req_cf && m.role == "check")
                .expect("expected failure check");
            assert_eq!(
                check_cf.failure_verdict,
                Some(FailureVerdict::ConfirmedFailure)
            );
            assert!(!check_cf.text.contains("[[ACE_FAILURE_"));
            assert!(check_cf.text.contains("Confirmed legitimate failure"));
            assert_eq!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Error)
            );
            let mut saw_cf_evt = false;
            while let Ok(evt) = events.try_recv() {
                if let ServerEvent::ChatFinished {
                    message_id,
                    turn_done: true,
                    failure_verdict,
                    ..
                } = evt
                    && message_id == check_cf.id
                {
                    assert_eq!(failure_verdict, Some(FailureVerdict::ConfirmedFailure));
                    saw_cf_evt = true;
                }
            }
            assert!(
                saw_cf_evt,
                "expected ChatFinished with ConfirmedFailure verdict"
            );

            // 3. Subagent bounded retry runs even when completion_check is false.
            let req_retry = send_msg("Subagent retry with auto-check off");
            let msgs = wait_idle(&state, chat.id).await;
            assert!(sub_retry_flag.exists());
            let retry_turn: Vec<_> = msgs.iter().filter(|m| m.request_id == req_retry).collect();
            assert!(retry_turn.iter().any(|m| {
                m.role == "check" && m.failure_verdict == Some(FailureVerdict::Retrying)
            }));
            assert!(retry_turn.iter().any(|m| {
                m.role == "assistant"
                    && m.status == ReplyStatus::Completed
                    && m.text
                        .contains("Subagent succeeded cleanly on bounded retry.")
            }));

            // 4. Direct main-chat false negative (task_id = None).
            let req_dfn = send_msg("Direct false negative");
            let msgs = wait_idle(&state, chat.id).await;
            let check_dfn = msgs
                .iter()
                .find(|m| m.request_id == req_dfn && m.role == "check")
                .expect("expected direct failure check");
            assert_eq!(check_dfn.task_id, None);
            assert_eq!(
                check_dfn.failure_verdict,
                Some(FailureVerdict::FalseNegative)
            );
            assert!(check_dfn.text.contains("Verified complete on direct chat"));

            // 5. Direct main-chat bounded retry succeeds (task_id = None).
            let req_dr = send_msg("Direct retry succeeds");
            let msgs = wait_idle(&state, chat.id).await;
            assert!(direct_retry_flag.exists());
            let dr_turn: Vec<_> = msgs.iter().filter(|m| m.request_id == req_dr).collect();
            assert!(dr_turn.iter().any(|m| {
                m.role == "check"
                    && m.task_id.is_none()
                    && m.failure_verdict == Some(FailureVerdict::Retrying)
            }));
            assert!(dr_turn.iter().any(|m| {
                m.role == "assistant"
                    && m.task_id.is_none()
                    && m.status == ReplyStatus::Completed
                    && m.text.contains("Direct chat succeeded on retry.")
            }));

            // 6. Direct main-chat repeated zero-progress failure stops boundedly (never infinite).
            let req_dstop = send_msg("Direct repeated failure");
            let msgs = wait_idle(&state, chat.id).await;
            let dstop_turn: Vec<_> = msgs.iter().filter(|m| m.request_id == req_dstop).collect();
            assert_eq!(dstop_turn.iter().filter(|m| m.role == "check").count(), 1);
            assert_eq!(
                dstop_turn
                    .iter()
                    .filter(|m| m.role == "assistant" && m.status == ReplyStatus::Failed)
                    .count(),
                2
            );
            assert_eq!(
                find(&state, chat.id).unwrap().attention,
                Some(ace_protocol::ChatAttention::Error)
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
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
    if req.queued_only {
        let run = runs
            .iter_mut()
            .find_map(|((chat, _), run)| {
                (*chat == id
                    && run
                        .follow_up
                        .as_ref()
                        .is_some_and(|q| q.reply == req.message_id))
                .then_some(run)
            })
            .ok_or_else(|| err(StatusCode::CONFLICT, "This update is no longer queued."))?;
        let queued = run.follow_up.take().unwrap();
        skip_follow_up(&s, id, &queued, "Queued update cancelled.");
        run.request.send_modify(|_| {});
        return Ok(StatusCode::NO_CONTENT);
    }
    let active = runs
        .iter_mut()
        .find(|((chat, _), run)| *chat == id && run.message == req.message_id);
    if active.is_none() && req.active_only {
        return Err(err(StatusCode::CONFLICT, "That task is no longer running"));
    }
    let mut stopped_key = None;
    if let Some(((_, key), run)) = active
        && let Some(tx) = run.cancel.take()
    {
        stopped_key = Some(*key);
        let _ = run.stop_signal.send(true);
        run.waiting_approval = None;
        let _ = run.idle_paused.send(false);
        let _ = tx.send(());
        let tid = match *key {
            RunId::Task(task_id) => task_id,
            RunId::Main(_) => Uuid::nil(),
        };
        if s.subagent_approvals
            .cancel_for_task(id, tid, "Task stopped by user.")
            && let Ok(updated) = find(&s, id)
        {
            announce(&s, &updated);
        }
    }
    drop(runs);
    if let Some(key) = stopped_key {
        s.handoff
            .cancel_for_run(&s, id, key, "Task stopped by user.");
    }
    Ok(StatusCode::NO_CONTENT)
}
