//! Delayed and recurring prompts share the normal ACE chat dispatch path.
use super::{
    App, AppState, Chat, ChatTarget, Error, Origin, Send, ServerEvent, Workers, announce, bad,
    catalog, check_workspace, dispatch_locked, err, find, installed, internal,
};
use ace_core::store::{Schedule, ScheduleKind, ScheduleRun};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use croner::Cron;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/schedules", get(list).post(create))
        .route("/api/schedules/{id}/runs", get(logs).post(run_once))
        .route(
            "/api/schedules/{id}",
            get(show).put(edit).patch(toggle).delete(remove),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    name: Option<String>,
    prompt: String,
    delay_seconds: Option<i64>,
    at: Option<DateTime<Utc>>,
    cron: Option<String>,
    timezone: Option<String>,
    // Attach to an existing context or create a dedicated context atomically.
    chat_id: Option<Uuid>,
    workspace_id: Option<i64>,
    target: Option<ChatTarget>,
    // An omitted field preserves a saved choice on edits from older clients.
    // An explicit null returns to the chat default.
    #[serde(default, deserialize_with = "run_target_change")]
    run_target: Option<Option<ChatTarget>>,
    kind: Option<ScheduleKind>,
    archive_on_finish: Option<bool>,
    isolate: Option<bool>,
    max_runs: Option<u32>,
    expires_at: Option<DateTime<Utc>>,
    expires_in_seconds: Option<i64>,
    #[serde(default)]
    clear_limits: bool,
    #[serde(default)]
    run_now: bool,
}

fn run_target_change<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<ChatTarget>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

fn next_cron(pattern: &str, timezone: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, Error> {
    if pattern.len() > 160 || !pattern.is_ascii() || pattern.split_whitespace().count() != 5 {
        return Err(bad(
            "Use five cron fields (minute, hour, day, month, weekday)",
        ));
    }
    let zone: Tz = timezone
        .parse()
        .map_err(|_| bad("Use an IANA time zone name or UTC"))?;
    pattern
        .parse::<Cron>()
        .map_err(|_| bad("Invalid cron expression"))?
        .find_next_occurrence(&now.with_timezone(&zone), false)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|_| bad("No upcoming occurrence for this cron expression"))
}

fn next_run(plan: &Plan, zone: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, Error> {
    match (plan.delay_seconds, plan.at, plan.cron.as_deref()) {
        (Some(n), None, None) if n > 0 => TimeDelta::try_seconds(n)
            .and_then(|d| now.checked_add_signed(d))
            .filter(|d| d.timestamp() <= 253402300799)
            .ok_or_else(|| bad("Delay is too long")),
        (None, Some(at), None) if at > now && at.timestamp() <= 253402300799 => Ok(at),
        (None, None, Some(cron)) => next_cron(cron, zone, now),
        _ => Err(bad(
            "Choose one positive delay, future date or cron expression",
        )),
    }
}

pub(super) fn changed(s: &AppState) {
    let _ = s.events.send(ServerEvent::ChatSchedulesChanged);
}

fn lookup(s: &AppState, id: Uuid) -> Result<Schedule, Error> {
    s.store
        .schedule(id)
        .map_err(internal)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Schedule not found"))
}

fn stale() -> Error {
    err(
        StatusCode::CONFLICT,
        "Schedule changed on the host. Reopen it to see the latest version.",
    )
}

#[derive(Deserialize)]
struct Version {
    revision: u64,
}

// A schedule can be visible even when its workspace has never been opened.
#[derive(Serialize)]
struct ScheduleSummary {
    #[serde(flatten)]
    job: Schedule,
    chat_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_subagent_target: Option<ChatTarget>,
    #[serde(default)]
    chat_archived: bool,
    running: bool,
    // Older clients show the parent context's activity in this list.
    active_subagents: usize,
}

async fn list(State(s): App) -> Result<Json<Vec<ScheduleSummary>>, Error> {
    let jobs = s.store.scheduled_contexts().map_err(internal)?;
    let mut counts = HashMap::new();
    let mut running = HashSet::new();
    for ((chat, key), run) in s.chat_runs.lock().iter() {
        if let Some(id) = run.schedule_id() {
            running.insert(id);
        }
        if matches!(key, super::RunId::Task(_)) {
            *counts.entry(*chat).or_insert(0) += 1;
        }
    }
    Ok(Json(
        jobs.into_iter()
            .map(
                |(job, chat_title, chat_archived, subagent)| ScheduleSummary {
                    active_subagents: job
                        .chat_id
                        .and_then(|id| counts.get(&id).copied())
                        .unwrap_or_default(),
                    running: running.contains(&job.id),
                    chat_title,
                    chat_subagent_target: subagent,
                    chat_archived,
                    job,
                },
            )
            .collect(),
    ))
}

async fn show(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Schedule>, Error> {
    Ok(Json(lookup(&s, id)?))
}

async fn logs(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Vec<ScheduleRun>>, Error> {
    lookup(&s, id)?;
    Ok(Json(s.store.schedule_runs(id).map_err(internal)?))
}

fn validate_workspace(
    s: &AppState,
    id: i64,
    target: &ChatTarget,
) -> Result<ace_protocol::Workspace, Error> {
    let w = catalog::lookup(s, id)?;
    if w.archived || !std::path::Path::new(&w.path).is_dir() {
        return Err(bad("Restore the workspace before scheduling a message."));
    }
    installed(s, target)?;
    Ok(w)
}

fn validate_context(s: &AppState, chat: &Chat, job: &Schedule) -> Result<(), Error> {
    if chat.archived {
        return Err(bad(
            "Restore this context before scheduling or running messages.",
        ));
    }
    check_workspace(s, chat, Some(job.workspace_id))?;
    if chat.target != job.target {
        return Err(bad(
            "Agent settings changed. Restore the original settings or create a new schedule.",
        ));
    }
    if chat.loop_config.is_some() {
        return Err(bad(
            "Choose a context without a loop for scheduled messages.",
        ));
    }
    validate_workspace(s, job.workspace_id, &job.target)?;
    Ok(())
}

fn save(s: &AppState, plan: Plan, editing: Option<(Uuid, u64)>) -> Result<Json<Schedule>, Error> {
    let now = Utc::now();
    let zone = plan
        .timezone
        .clone()
        .unwrap_or_else(|| iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into()));
    if zone.parse::<Tz>().is_err() {
        return Err(bad("Unknown time zone"));
    }
    let due = next_run(&plan, &zone, now)?;
    let prompt = plan.prompt.trim();
    if prompt.is_empty() || prompt.contains('\0') {
        return Err(bad("Enter a prompt shorter than 64 KiB"));
    }
    let name = plan
        .name
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            prompt
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(60)
                .collect()
        });
    catalog::valid_name(&name)?;
    if scheduled_text(&name, prompt).len() > super::MAX_MESSAGE_BYTES {
        return Err(bad("Enter a prompt shorter than 64 KiB"));
    }
    let _guard = s.chat_runs.lock();
    let old = editing
        .map(|(id, rev)| {
            let job = lookup(s, id)?;
            if job.revision != rev {
                return Err(stale());
            }
            Ok(job)
        })
        .transpose()?;
    let previous = old.as_ref();
    let kind = plan.kind.or(previous.map(|j| j.kind)).unwrap_or_default();
    if let Some(old) = previous {
        if old.run_now
            || old.kind != kind
            || plan.run_now
            || plan.workspace_id.is_some_and(|id| id != old.workspace_id)
            || plan.chat_id.is_some_and(|id| Some(id) != old.chat_id)
        {
            return Err(bad(
                "The schedule destination is fixed. Wait for any queued run before editing.",
            ));
        }
        if kind == ScheduleKind::Heartbeat && old.prompt != prompt {
            return Err(bad("Create a new heartbeat to change the prompt."));
        }
        if let Some(id) = old.chat_id {
            validate_context(s, &find(s, id)?, old)?;
        }
    }
    let fresh = kind == ScheduleKind::Fresh;
    let chat_id = previous.and_then(|j| j.chat_id).or(plan.chat_id);
    let workspace = previous.map(|j| j.workspace_id).or(plan.workspace_id);
    if kind == ScheduleKind::Heartbeat && (plan.cron.is_none() || chat_id.is_none() || plan.run_now)
    {
        return Err(bad(
            "A heartbeat needs a recurring time and an existing chat.",
        ));
    }
    if fresh && chat_id.is_some() {
        return Err(bad("Choose a workspace for fresh runs."));
    }
    let (workspace_id, target) = if let Some(id) = chat_id {
        let chat = find(s, id)?;
        if plan.target.as_ref().is_some_and(|t| *t != chat.target) {
            return Err(bad("Use the context's original workspace and provider."));
        }
        check_workspace(s, &chat, workspace)?;
        let path = chat.worktree_path.as_ref().unwrap_or(&chat.workspace_path);
        let wid = s
            .store
            .workspaces()
            .map_err(internal)?
            .into_iter()
            .find(|w| &w.path == path)
            .ok_or_else(|| bad("Workspace unavailable"))?
            .id;
        (wid, chat.target)
    } else {
        (
            workspace.ok_or_else(|| bad("Choose a workspace or context"))?,
            plan.target
                .or_else(|| previous.map(|j| j.target.clone()))
                .ok_or_else(|| bad("Choose an agent"))?,
        )
    };
    let w = validate_workspace(s, workspace_id, &target)?;
    let run_target = plan
        .run_target
        .unwrap_or_else(|| previous.and_then(|job| job.run_target.clone()));
    if let Some(agent) = &run_target {
        if fresh {
            return Err(bad("Choose the agent on the fresh chat itself."));
        }
        installed(s, agent)?;
    }
    let isolate = plan
        .isolate
        .unwrap_or_else(|| previous.is_some_and(|j| j.isolate));
    let archive_on_finish = plan
        .archive_on_finish
        .unwrap_or_else(|| previous.map_or(fresh, |j| j.archive_on_finish));
    if !fresh && (isolate || archive_on_finish) {
        return Err(bad("Isolation and archiving apply only to fresh chats."));
    }
    if isolate && workspace_id == s.scratch_id {
        return Err(bad("Choose a Git workspace for isolation."));
    }
    let run_count = previous.map_or(0, |j| j.run_count);
    let limits = previous.filter(|_| !plan.clear_limits);
    let max_runs = plan.max_runs.or_else(|| limits.and_then(|j| j.max_runs));
    let expires_at = match (plan.expires_at, plan.expires_in_seconds) {
        (Some(at), None) => Some(at),
        (None, Some(n)) if n > 0 => Some(
            TimeDelta::try_seconds(n)
                .and_then(|d| now.checked_add_signed(d))
                .ok_or_else(|| bad("Expiry is too far away"))?,
        ),
        (None, None) => limits.and_then(|j| j.expires_at),
        _ => return Err(bad("Choose one future expiry.")),
    };
    if max_runs.is_some_and(|n| n <= run_count) || expires_at.is_some_and(|at| at <= now) {
        return Err(bad(
            "Use a future expiry and a run limit above the number already started.",
        ));
    }
    let new_chat =
        (!fresh && chat_id.is_none()).then(|| new_context(&w, Uuid::new_v4(), &name, &target));
    let mut job = Schedule {
        id: previous.map_or_else(Uuid::new_v4, |j| j.id),
        revision: previous.map_or(1, |j| j.revision),
        chat_id: chat_id.or_else(|| new_chat.as_ref().map(|chat| chat.id)),
        workspace_id,
        target,
        run_target,
        kind,
        isolate,
        archive_on_finish,
        run_count,
        max_runs,
        expires_at,
        run_now: plan.run_now,
        name,
        prompt: prompt.to_string(),
        cron: plan.cron,
        timezone: zone,
        next_run: Some(due),
        last_run: previous.and_then(|j| j.last_run),
        paused: previous.is_some_and(|j| j.paused),
        error: None,
        request_id: Uuid::new_v4(),
    };
    if previous.is_some() {
        if !s.store.update_schedule(&mut job).map_err(internal)? {
            return Err(stale());
        }
    } else {
        if let Some(id) = chat_id {
            validate_context(s, &find(s, id)?, &job)?;
        }
        s.store
            .create_schedule(&job, new_chat.as_ref())
            .map_err(internal)?;
        if let Some(chat) = new_chat {
            let _ = s.events.send(ServerEvent::ChatCatalogChanged);
            announce(s, &chat);
        }
    }
    changed(s);
    Ok(Json(job))
}

fn new_context(w: &ace_protocol::Workspace, id: Uuid, name: &str, target: &ChatTarget) -> Chat {
    Chat {
        id,
        title: name.to_owned(),
        target: target.clone(),
        subagent_target: None,
        worktree_path: (w.root != w.path).then(|| w.path.clone()),
        workspace_path: w.root.clone(),
        updated_at: Utc::now(),
        active_message: None,
        active_messages: vec![],
        active_subagents: 0,
        active_from: None,
        completion_check: false,
        loop_config: None,
        assumed_intent: None,
        pending_clarification: None,
        pending_inputs: Vec::new(),
        subagent_approvals: Vec::new(),
        attention: None,
        unread: false,
        unread_marker: None,
        archived: false,
        last_message_id: None,
    }
}

async fn create(
    State(s): App,
    Json(plan): Json<Plan>,
) -> Result<(StatusCode, Json<Schedule>), Error> {
    Ok((StatusCode::CREATED, save(&s, plan, None)?))
}

async fn edit(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
    Json(plan): Json<Plan>,
) -> Result<Json<Schedule>, Error> {
    save(&s, plan, Some((id, v.revision)))
}

#[derive(Deserialize)]
struct Toggle {
    paused: bool,
}

fn validate_destination(s: &AppState, job: &Schedule) -> Result<(), Error> {
    if let Some(id) = job.chat_id {
        validate_context(s, &find(s, id)?, job)?;
        if let Some(agent) = &job.run_target {
            installed(s, agent)?;
        }
    } else {
        validate_workspace(s, job.workspace_id, &job.target)?;
    }
    Ok(())
}

async fn run_once(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
) -> Result<Json<Schedule>, Error> {
    let runs = s.chat_runs.lock();
    let mut job = lookup(&s, id)?;
    if job.revision != v.revision {
        return Err(stale());
    }
    if job.kind == ScheduleKind::Heartbeat || finished(&job, Utc::now()) {
        return Err(bad("This schedule cannot run manually."));
    }
    if job.run_now || runs.values().any(|r| r.schedule_id() == Some(id)) {
        return Err(bad("A run is already in progress."));
    }
    validate_destination(&s, &job)?;
    // Persist the request before dispatch, including when its chat is busy.
    job.run_now = true;
    job.error = None;
    if !s.store.update_schedule(&mut job).map_err(internal)? {
        return Err(stale());
    }
    changed(&s);
    Ok(Json(job))
}

async fn toggle(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
    Json(req): Json<Toggle>,
) -> Result<Json<Schedule>, Error> {
    let _guard = s.chat_runs.lock();
    let mut job = lookup(&s, id)?;
    if job.revision != v.revision {
        return Err(stale());
    }
    if job.next_run.is_none() {
        return Err(bad("Set a new time to run this task again."));
    }
    if job.paused == req.paused && !job.run_now {
        return Ok(Json(job));
    }
    if !req.paused {
        validate_destination(&s, &job)?;
        if finished(&job, Utc::now()) {
            return Err(bad("This schedule has reached its limit."));
        }
        if let Some(cron) = &job.cron {
            job.next_run = Some(next_cron(cron, &job.timezone, Utc::now())?);
        }
        job.error = None;
    }
    if req.paused {
        job.run_now = false;
    }
    job.paused = req.paused;
    if !s.store.update_schedule(&mut job).map_err(internal)? {
        return Err(stale());
    }
    changed(&s);
    Ok(Json(job))
}

async fn remove(
    State(s): App,
    Path(id): Path<Uuid>,
    Query(v): Query<Version>,
) -> Result<StatusCode, Error> {
    let _guard = s.chat_runs.lock();
    if !s.store.delete_schedule(id, v.revision).map_err(internal)? {
        return Err(stale());
    }
    changed(&s);
    let _ = s.events.send(ServerEvent::ChatCatalogChanged);
    Ok(StatusCode::NO_CONTENT)
}

fn scheduled_text(name: &str, prompt: &str) -> String {
    format!("[ACE scheduled run] {name}\n{prompt}")
}

fn finished(job: &Schedule, now: DateTime<Utc>) -> bool {
    job.max_runs.is_some_and(|n| job.run_count >= n) || job.expires_at.is_some_and(|end| now >= end)
}

// A fresh chat has the occurrence's durable UUID. After a crash we can find
// either the empty chat or its already submitted message without rerunning it.
async fn prepare(
    s: &Arc<AppState>,
    job: &Schedule,
) -> Result<Option<ace_protocol::Workspace>, Error> {
    if job.kind != ScheduleKind::Fresh || s.store.chat(job.request_id).map_err(internal)?.is_some()
    {
        return Ok(None);
    }
    let w = validate_workspace(s, job.workspace_id, &job.target)?;
    if !job.isolate {
        return Ok(Some(w));
    }
    // Never run Git under the global chat lock or fall back to a shared checkout.
    catalog::register(s, catalog::Location::isolated(w.path, job.name.clone()))
        .await
        .map(Some)
}

fn submit(
    s: &Arc<AppState>,
    job: &Schedule,
    runs: &mut Workers,
    workspace: Option<ace_protocol::Workspace>,
) -> Result<Uuid, Error> {
    let id = job.chat_id.unwrap_or(job.request_id);
    if s.store
        .reply_for(id, job.request_id)
        .map_err(internal)?
        .is_some()
    {
        return Ok(id);
    }
    validate_destination(s, job)?;
    if let Some(w) = workspace {
        let chat = new_context(&w, id, &job.name, &job.target);
        s.store.create_chat(&chat).map_err(internal)?;
        let _ = s.events.send(ServerEvent::ChatCatalogChanged);
    }
    let chat = find(s, id)?;
    let workspace_id = if job.isolate {
        let path = chat
            .worktree_path
            .as_ref()
            .ok_or_else(|| bad("Missing schedule worktree"))?;
        s.store
            .workspaces()
            .map_err(internal)?
            .into_iter()
            .find(|w| &w.path == path && !w.archived)
            .ok_or_else(|| bad("Restore the schedule worktree."))?
            .id
    } else {
        job.workspace_id
    };
    let req = Send {
        answer_to: None,
        workspace_id: Some(workspace_id),
        target: job.target.clone(),
        request_id: job.request_id,
        text: scheduled_text(&job.name, &job.prompt),
        dictated: false,
        task_id: None,
        new_task: job.kind != ScheduleKind::Heartbeat,
        replace_message_id: None,
    };
    dispatch_locked(s.clone(), id, req, Origin::Schedule(job), runs)?;
    Ok(id)
}

fn advance(job: &mut Schedule, now: DateTime<Utc>) -> Result<(), Error> {
    job.last_run = Some(now);
    job.run_count = job.run_count.saturating_add(1);
    job.next_run = if finished(job, now) {
        None
    } else if job.run_now {
        job.next_run
    } else {
        job.cron
            .as_deref()
            .map(|cron| next_cron(cron, &job.timezone, now))
            .transpose()?
    };
    job.run_now = false;
    job.request_id = Uuid::new_v4();
    Ok(())
}

async fn dispatch_due(s: &Arc<AppState>, mut job: Schedule) -> Result<(), Error> {
    let prepared = if finished(&job, Utc::now()) {
        Ok(None)
    } else {
        prepare(s, &job).await
    };
    let mut runs = s.chat_runs.lock();
    // The user may have edited, paused or deleted the job while Git was working.
    if s.store
        .schedule(job.id)
        .map_err(internal)?
        .is_none_or(|j| j.revision != job.revision)
    {
        return Ok(());
    }
    let now = Utc::now();
    let mut run = None;
    if finished(&job, now) {
        job.next_run = None;
        job.run_now = false;
        job.paused = false;
    } else {
        if runs.values().any(|r| r.schedule_id() == Some(job.id)) {
            return Ok(());
        }
        if let Some(id) = job.chat_id
            && let Some(chat) = s.store.chat(id).map_err(internal)?
            && (chat.active_message.is_some()
                || chat.pending_clarification.is_some()
                || runs.keys().any(|(c, _)| *c == id))
        {
            return Ok(());
        }
        let result = prepared
            .and_then(|workspace| submit(s, &job, &mut runs, workspace))
            .and_then(|id| {
                run = Some((id, job.request_id, job.run_now));
                advance(&mut job, now)
            });
        if let Err((_, Json(body))) = result {
            job.run_now = false;
            job.paused = true;
            job.error = Some(
                body["error"]
                    .as_str()
                    .unwrap_or("Unable to start scheduled task")
                    .to_owned(),
            );
        }
    }
    if s.store.advance_schedule(&mut job, run).map_err(internal)? {
        changed(s);
    }
    Ok(())
}

pub(crate) async fn tick(s: &Arc<AppState>) {
    let jobs = match s.store.due_schedules(Utc::now()) {
        Ok(jobs) => jobs,
        Err(e) => {
            tracing::warn!("Could not read schedules: {e}");
            return;
        }
    };
    for job in jobs {
        if !finished(&job, Utc::now())
            && s.chat_runs
                .lock()
                .values()
                .any(|r| r.schedule_id() == Some(job.id))
        {
            continue;
        }
        if let Err((_, Json(body))) = dispatch_due(s, job).await {
            tracing::warn!("Could not advance schedule: {}", body["error"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cron_follows_local_clock_and_skips_missed_runs() {
        let now = "2026-03-27T09:00:00Z".parse().unwrap();
        let next = next_cron("0 9 * * 1-5", "Europe/London", now).unwrap();
        assert_eq!(
            next,
            "2026-03-30T08:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert!(next_cron("60 * * * *", "UTC", now).is_err());
        assert!(next_cron("* * * * * *", "UTC", now).is_err());
        assert!(next_cron("* * * * *", "unknown", now).is_err());
    }
}
