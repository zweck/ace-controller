//! Agent-friendly commands use the same authenticated host routes as the UI.
mod tools;
use anyhow::{Context as _, Result, bail, ensure};
use clap::{Args, Subcommand};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::{io::Read, path::PathBuf, time::Duration};
use uuid::Uuid;

const SKILL: &str = include_str!("../../../skills/ace-controller/SKILL.md");

#[derive(Subcommand)]
pub enum Control {
    #[command(flatten)]
    Agent(tools::AgentTool),
    /// Register and reload host-only provider definitions
    #[command(subcommand)]
    Provider(crate::provider::Provider),
    /// Inspect and manage workspaces on the running host (JSON)
    #[command(subcommand)]
    Workspace(Workspace),
    /// Manage contexts, send messages and inspect turns (JSON)
    #[command(subcommand, visible_alias = "thread")]
    Context(Thread),
    /// Schedule future agent prompts on the ACE host (JSON)
    #[command(subcommand)]
    Schedule(Schedule),
    /// List the host's providers, profiles and settings, or a provider's models
    Catalog {
        #[arg(long)]
        models: Option<String>,
    },
    /// Print the bundled agent skill, or install it under a skills directory
    Skill {
        #[arg(long, value_name = "SKILLS_DIRECTORY")]
        install: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum Schedule {
    /// Show each scheduled task, including paused and sent items
    List,
    /// Inspect one schedule and its current revision
    Show { id: Uuid },
    /// Show the latest 50 runs with status and context IDs
    Logs { id: Uuid },
    /// Queue an extra run without changing the next scheduled time
    RunOnce { id: Uuid },
    /// Send a prompt later. Choose one of --in, --at, --every or --cron.
    Create {
        /// A context ID. Defaults to the agent's current ACE context.
        #[arg(long, env = "ACE_CONTEXT_ID")]
        context: Option<Uuid>,
        /// Start in a fresh context on every run. Defaults to the current workspace and settings.
        #[arg(long, conflicts_with = "heartbeat")]
        fresh: bool,
        /// Select a workspace for fresh runs (ID, scratch or default)
        #[arg(long, conflicts_with = "heartbeat")]
        workspace: Option<String>,
        /// Send a recurring prompt to the current main chat
        #[arg(long)]
        heartbeat: bool,
        /// Queue an extra immediate run, leaving the regular cadence intact
        #[arg(long, conflicts_with = "heartbeat")]
        run_now: bool,
        /// Create a new Git worktree for each fresh run
        #[arg(long)]
        isolate: bool,
        /// Keep finished fresh runs in the workspace list
        #[arg(long)]
        no_archive_on_finish: bool,
        #[command(flatten)]
        selection: Box<Selection>,
        #[command(flatten)]
        plan: SchedulePlan,
    },
    /// Replace the prompt and timing of a reviewed schedule, preserving its chat
    Edit {
        id: Uuid,
        /// Current revision from schedule show
        #[arg(long)]
        revision: u64,
        #[command(flatten)]
        plan: SchedulePlan,
    },
    /// Pause future dispatches
    Pause { id: Uuid },
    /// Resume dispatches for a paused schedule
    Resume { id: Uuid },
    /// Remove future runs, keeping all chat history
    #[command(visible_alias = "cancel")]
    Delete { id: Uuid },
}

#[derive(Args)]
pub struct SchedulePlan {
    /// Read the prompt from stdin when omitted
    prompt: Option<String>,
    #[arg(long)]
    name: Option<String>,
    /// Delay such as 30s, 15m, 2h or 1d
    #[arg(long = "in", value_parser = delay_seconds, conflicts_with_all = ["at", "cron"])]
    delay: Option<i64>,
    /// Absolute timestamp with UTC offset (RFC 3339)
    #[arg(long, conflicts_with = "cron")]
    at: Option<String>,
    /// Five fields, e.g. "0 9 * * 1-5" for weekdays at 09:00
    #[arg(long)]
    cron: Option<String>,
    /// Wall-clock intervals dividing an hour or a day, such as 5m or 2h
    #[arg(long, value_parser = cadence, conflicts_with_all = ["at","delay","cron"])]
    every: Option<String>,
    /// Total dispatch limit including immediate and manual runs
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    max_runs: Option<u32>,
    /// Stop after this duration, e.g. 12h
    #[arg(long, value_parser = delay_seconds)]
    expires_in: Option<i64>,
    /// IANA time zone for recurring runs. Defaults to the host time zone.
    #[arg(long)]
    timezone: Option<String>,
}

impl SchedulePlan {
    fn body(self) -> Result<Value> {
        let Self {
            prompt,
            name,
            delay,
            at,
            cron,
            every,
            max_runs,
            expires_in,
            timezone,
        } = self;
        let cron = cron.or(every);
        ensure!(
            timezone.is_none() || cron.is_some(),
            "--timezone needs --cron or --every"
        );
        ensure!(
            delay.is_some() || at.is_some() || cron.is_some(),
            "Use --in, --at, --cron or --every"
        );
        let prompt = match prompt {
            Some(prompt) => prompt,
            None => {
                let mut input = String::new();
                std::io::stdin().take(65537).read_to_string(&mut input)?;
                input
            }
        };
        Ok(json!({
            "name":name, "prompt":prompt, "delay_seconds":delay,
            "at":at, "cron":cron, "timezone":timezone,
            "max_runs":max_runs, "expires_in_seconds":expires_in
        }))
    }
}

fn cadence(value: &str) -> Result<String, String> {
    let seconds = delay_seconds(value)?;
    match seconds {
        60 => Ok("* * * * *".into()),
        3600 => Ok("0 * * * *".into()),
        86400 => Ok("0 0 * * *".into()),
        n if n % 60 == 0 && 3600 % n == 0 => Ok(format!("*/{} * * * *", n / 60)),
        n if n % 3600 == 0 && 86400 % n == 0 => Ok(format!("0 */{} * * *", n / 3600)),
        _ => Err(
            "Use whole minutes dividing an hour or whole hours dividing a day, or use --cron"
                .into(),
        ),
    }
}

fn delay_seconds(value: &str) -> Result<i64, String> {
    let (number, unit) = value.split_at(value.trim_end_matches(['s', 'm', 'h', 'd']).len());
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return Err("Use s, m, h or d, for example 15m".into()),
    };
    number
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(|| "Enter a positive whole number and a time unit".into())
}

#[derive(Subcommand)]
pub enum Workspace {
    /// Active and archived workspaces plus the default path and Scratch ID
    List,
    /// Show the permanent casual-chat workspace
    Scratch,
    /// Register an existing folder or create an isolated Git checkout
    Create {
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        isolate: bool,
    },
    /// Edit metadata without changing the files
    Edit {
        id: i64,
        #[arg(long)]
        name: Option<String>,
        #[arg(long,action=clap::ArgAction::Set)]
        pinned: Option<bool>,
        #[arg(long,action=clap::ArgAction::Set)]
        archived: Option<bool>,
    },
}

#[derive(Args, Default)]
pub struct Selection {
    /// Provider ID, @launcher or #profile from ace catalog
    #[arg(long)]
    provider: Option<String>,
    /// Model ID or "cli" to restore the CLI default
    #[arg(long)]
    model: Option<String>,
    /// Provider mode ID or "cli"
    #[arg(long)]
    mode: Option<String>,
    /// Thinking level or "cli"
    #[arg(long, visible_alias = "effort")]
    thinking: Option<String>,
    /// Request provider-managed parallel subagents
    #[arg(long,value_parser=["on","off"])]
    swarm: Option<String>,
}

#[derive(Subcommand)]
pub enum Thread {
    /// List up to 50 contexts, optionally within one workspace
    List {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long, default_value_t = 0)]
        offset: u32,
        /// List archived contexts instead of active ones
        #[arg(long, conflicts_with = "all")]
        archived: bool,
        /// Include both active and archived contexts
        #[arg(long)]
        all: bool,
    },
    /// Create an empty context without starting an agent
    Create {
        /// Workspace ID, scratch or default (the daemon folder)
        #[arg(long, default_value = "default")]
        workspace: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        no_auto_check: bool,
        #[command(flatten)]
        selection: Selection,
    },
    /// Inspect the current provider, workspace and active message
    Show { id: Uuid },
    /// Rename a context without interrupting running tasks
    Rename {
        id: Uuid,
        title: String,
        /// Only save if the current title still matches
        #[arg(long)]
        if_title: Option<String>,
    },
    /// Archive an idle context, keeping its transcript and files
    Archive { id: Uuid },
    /// Restore an archived context back into its workspace
    #[command(visible_alias = "unarchive")]
    Restore { id: Uuid },
    /// Change the next turn without interrupting the active agent
    Set {
        id: Uuid,
        #[command(flatten)]
        selection: Selection,
        /// Apply these settings to delegated subagents instead of the orchestrator
        #[arg(long)]
        subagent: bool,
        /// Reset delegated subagents to inherit the orchestrator model
        #[arg(
            long,
            conflicts_with_all = ["provider", "model", "mode", "thinking", "swarm"]
        )]
        same_as_orchestrator: bool,
    },
    /// Enable or disable the follow-up on this context
    AutoCheck {
        id: Uuid,
        #[arg(value_parser=["on","off"])]
        state: String,
    },
    /// List this context's delegated goals, latest passes and outstanding decisions
    Tasks {
        id: Uuid,
        /// Continue from the before cursor returned by the previous page
        #[arg(long)]
        before: Option<i64>,
    },
    /// Read the latest 30 messages or a page ending before an earlier ID
    Messages {
        id: Uuid,
        #[arg(long)]
        before: Option<i64>,
        /// Limit the transcript to a task in this context
        #[arg(long)]
        task: Option<Uuid>,
    },
    /// Send one message, using stdin when text is omitted
    Send {
        id: Uuid,
        text: Option<String>,
        /// Reuse this UUID when retrying the same submission
        #[arg(long)]
        request_id: Option<Uuid>,
        /// Follow up with an existing ACE task in this same context
        #[arg(long)]
        task: Option<Uuid>,
        /// Start independent work even if the text looks like an adjustment
        #[arg(long,conflicts_with_all=["task","replace_message_id"])]
        new_task: bool,
        /// Confirm restarting a one-shot provider at this exact active pass
        #[arg(long, requires = "task")]
        replace_message_id: Option<i64>,
        /// Queue a follow-up after this exact pass without interrupting it
        #[arg(long, requires = "task", conflicts_with = "replace_message_id")]
        queue_after_message_id: Option<i64>,
        /// Tell the agent that the message includes speech-to-text
        #[arg(long)]
        dictated: bool,
        /// Wait for the response and its optional completion check
        #[arg(long)]
        wait: bool,
        /// Stop waiting after this many seconds, leaving the turn running
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Stop just the current turn (optionally require a specific message ID)
    Stop {
        id: Uuid,
        #[arg(long)]
        message_id: Option<i64>,
        /// Fail if the selected pass has already finished
        #[arg(long)]
        active_only: bool,
        /// Withdraw a queued update only if it has not started
        #[arg(long, requires = "message_id", conflicts_with = "active_only")]
        queued_only: bool,
    },
}

struct Host<'a> {
    url: &'a str,
    client: Client,
}

fn target(v: &Value) -> Value {
    json!({
        "provider": v["provider"], "launcher": v["launcher"], "model": v["model"],
        "mode": v["mode"], "effort": v["effort"], "swarm": v["swarm"]==true
    })
}

impl Host<'_> {
    async fn schedule(&self, action: Schedule) -> Result<Value> {
        match action {
            Schedule::List => self.get("schedules").await,
            Schedule::Show { id } => self.get(&format!("schedules/{id}")).await,
            Schedule::Logs { id } => self.get(&format!("schedules/{id}/runs")).await,
            Schedule::RunOnce { id } => {
                let revision = self.get(&format!("schedules/{id}")).await?["revision"].clone();
                self.request(
                    Method::POST,
                    &format!("schedules/{id}/runs?revision={revision}"),
                    Value::Null,
                )
                .await
            }
            Schedule::Create {
                context,
                plan,
                workspace,
                fresh,
                heartbeat,
                run_now,
                isolate,
                no_archive_on_finish,
                selection,
            } => {
                let mut body = plan.body()?;
                body["run_now"] = json!(run_now);
                if fresh || workspace.is_some() {
                    let chat = match context {
                        Some(id) => Some(self.get(&format!("chats/{id}")).await?),
                        None => None,
                    };
                    let space = if let Some(key) = workspace {
                        self.space(&key).await?
                    } else {
                        let c = chat
                            .as_ref()
                            .context("Choose a --workspace or --context for fresh runs")?;
                        let path = c["worktree_path"]
                            .as_str()
                            .unwrap_or_else(|| c["workspace_path"].as_str().unwrap_or_default());
                        self.get("workspaces").await?["items"]
                            .as_array()
                            .context("Missing workspaces")?
                            .iter()
                            .find(|w| w["path"] == path)
                            .cloned()
                            .context("Workspace unavailable")?
                    };
                    body["kind"] = json!("fresh");
                    body["workspace_id"] = space["id"].clone();
                    // An explicitly named provider on an independent job starts
                    // with its own defaults. Only inherit current settings when
                    // the caller asks for the context's selection.
                    let inherit = chat.as_ref().filter(|_| selection.provider.is_none());
                    body["target"] = self.selection(*selection, inherit).await?;
                    body["archive_on_finish"] = json!(!no_archive_on_finish);
                    body["isolate"] = json!(isolate);
                } else {
                    ensure!(
                        !isolate
                            && !no_archive_on_finish
                            && selection.provider.is_none()
                            && selection.model.is_none()
                            && selection.mode.is_none()
                            && selection.thinking.is_none()
                            && selection.swarm.is_none(),
                        "Use --fresh or --workspace to select independent settings"
                    );
                    body["chat_id"] = json!(context.context("Choose --context or --workspace")?);
                    if heartbeat {
                        body["kind"] = json!("heartbeat");
                    }
                }
                self.request(Method::POST, "schedules", body).await
            }
            Schedule::Edit { id, revision, plan } => {
                self.request(
                    Method::PUT,
                    &format!("schedules/{id}?revision={revision}"),
                    plan.body()?,
                )
                .await
            }
            Schedule::Pause { id } | Schedule::Resume { id } | Schedule::Delete { id } => {
                let path = format!("schedules/{id}");
                let current = self.get(&path).await?;
                let path = format!("{path}?revision={}", current["revision"]);
                if matches!(action, Schedule::Delete { .. }) {
                    self.request(Method::DELETE, &path, Value::Null).await?;
                    return Ok(json!({"deleted":id}));
                }
                self.request(
                    Method::PATCH,
                    &path,
                    json!({"paused":matches!(action, Schedule::Pause{..})}),
                )
                .await
            }
        }
    }

    async fn request(&self, method: Method, path: &str, data: Value) -> Result<Value> {
        self.request_with_timeout(method, path, data, Duration::from_secs(30))
            .await
    }

    async fn request_with_timeout(
        &self,
        method: Method,
        path: &str,
        data: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let mut req = self
            .client
            .request(
                method,
                format!("{}/api/{path}", self.url.trim_end_matches('/')),
            )
            .timeout(timeout);
        if !data.is_null() {
            req = req.json(&data);
        }
        let resp = req.send().await.context("Cannot reach the ACE daemon")?;
        let status = resp.status();
        if status.as_u16() == 204 {
            return Ok(Value::Null);
        }
        let body: Value = resp.json().await.context("Invalid ACE response")?;
        if !status.is_success()
            && let (Some(task), Some(msg)) = (
                body["task_id"].as_str(),
                body["replace_message_id"].as_i64(),
            )
        {
            let queue = if body["can_queue"] == true {
                format!("Queue a follow-up with --task {task} --queue-after-message-id {msg}. ")
            } else {
                String::new()
            };
            bail!(
                "This task cannot take a live update. {queue}Restart with --task {task} --replace-message-id {msg} or use --new-task for independent work."
            );
        }
        ensure!(
            status.is_success(),
            "ACE {status}: {}",
            body["error"].as_str().unwrap_or("request failed")
        );
        Ok(body)
    }
    async fn get(&self, path: &str) -> Result<Value> {
        self.request(Method::GET, path, Value::Null).await
    }
    async fn space(&self, key: &str) -> Result<Value> {
        let data = self.get("workspaces").await?;
        let items = data["items"].as_array().context("Missing workspaces")?;
        let space = items.iter().find(|w| match key {
            "scratch" => w["id"] == data["scratch_id"],
            "default" => w["path"] == data["default"],
            _ => w["id"].as_i64().is_some_and(|id| id.to_string() == key),
        });
        space
            .cloned()
            .context("Use a workspace ID from ace workspace list, scratch or default")
    }
    async fn selection(&self, choice: Selection, current: Option<&Value>) -> Result<Value> {
        let mut picked = if let (None, Some(existing)) = (&choice.provider, current) {
            target(existing)
        } else {
            let data = self.get("catalog").await?;
            let agents = data["agents"].as_array().context("Missing agents")?;
            let profiles = data["profiles"].as_array().context("Missing profiles")?;
            let installed = |a: &&Value| a["enabled"] == true && a["installed"] == true;
            let requested = choice.provider.as_deref();
            let profile = profiles.iter().find(|p| match requested {
                None => {
                    p["is_default"] == true
                        && agents.iter().filter(installed).any(|a| {
                            a["provider"] == p["provider"] && a["launcher"] == p["launcher"]
                        })
                }
                Some(k) => k.strip_prefix('#').is_some_and(|name| p["name"] == name),
            });
            if let Some(p) = profile {
                target(p)
            } else {
                let agent = if let Some(k) = requested {
                    let k = if k == "chatgpt" { "codex" } else { k };
                    agents
                        .iter()
                        .filter(installed)
                        .find(|a| match k.strip_prefix('@') {
                            Some(id) => a["launcher"] == id,
                            None => {
                                a["launcher"].is_null() && (a["provider"] == k || a["binary"] == k)
                            }
                        })
                } else {
                    agents
                        .iter()
                        .filter(installed)
                        .find(|a| a["provider"] == "codex")
                        .or_else(|| agents.iter().find(installed))
                }
                .context("Choose an enabled provider or a saved profile from ace catalog")?;
                if let Some(existing) = current.filter(|c| {
                    c["provider"] == agent["provider"] && c["launcher"] == agent["launcher"]
                }) {
                    target(existing)
                } else {
                    let mut t = target(agent);
                    t["mode"] = agent["suggested_mode"].clone();
                    t
                }
            }
        };
        for (key, value) in [
            ("model", choice.model),
            ("mode", choice.mode),
            ("effort", choice.thinking),
        ] {
            if let Some(v) = value {
                picked[key] = if v == "cli" {
                    Value::Null
                } else {
                    Value::String(v)
                };
            }
        }
        if let Some(state) = choice.swarm {
            picked["swarm"] = json!(state == "on");
        }
        Ok(picked)
    }
    async fn thread(&self, action: Thread) -> Result<Value> {
        match action {
            Thread::List {
                workspace,
                offset,
                archived,
                all,
            } => {
                let mut path = format!("chats?offset={offset}");
                if let Some(key) = workspace {
                    path.push_str(&format!("&workspace_id={}", self.space(&key).await?["id"]));
                }
                if archived {
                    path.push_str("&archived=true");
                } else if all {
                    path.push_str("&archived=all");
                }
                self.get(&path).await
            }
            Thread::Show { id } => self.get(&format!("chats/{id}")).await,
            Thread::Rename {
                id,
                title,
                if_title,
            } => {
                self.request(
                    Method::PATCH,
                    &format!("chats/{id}/title"),
                    json!({"title": title, "expected_title": if_title}),
                )
                .await
            }
            Thread::Archive { id } => {
                self.request(
                    Method::PATCH,
                    &format!("chats/{id}/archive"),
                    json!({"archived": true}),
                )
                .await
            }
            Thread::Restore { id } => {
                self.request(
                    Method::PATCH,
                    &format!("chats/{id}/archive"),
                    json!({"archived": false}),
                )
                .await
            }
            Thread::Create {
                workspace,
                title,
                no_auto_check,
                selection,
            } => {
                let mut t = self.selection(selection, None).await?;
                t["workspace_id"] = self.space(&workspace).await?["id"].clone();
                t["completion_check"] = json!(!no_auto_check);
                if let Some(title) = title {
                    t["title"] = json!(title);
                }
                self.request(Method::POST, "chats", t).await
            }
            Thread::Set {
                id,
                selection,
                subagent,
                same_as_orchestrator,
            } => {
                let path = format!("chats/{id}");
                if same_as_orchestrator {
                    self.request(
                        Method::PATCH,
                        &format!("{path}/subagent-target"),
                        json!({"target": Value::Null}),
                    )
                    .await
                } else if subagent {
                    let chat = self.get(&path).await?;
                    let base = chat
                        .get("subagent_target")
                        .filter(|v| v.is_object())
                        .unwrap_or(&chat);
                    let t = self.selection(selection, Some(base)).await?;
                    self.request(
                        Method::PATCH,
                        &format!("{path}/subagent-target"),
                        json!({"target": t}),
                    )
                    .await
                } else {
                    let t = self
                        .selection(selection, Some(&self.get(&path).await?))
                        .await?;
                    self.request(Method::PATCH, &path, t).await
                }
            }
            Thread::AutoCheck { id, state } => {
                self.request(
                    Method::PATCH,
                    &format!("chats/{id}/completion-check"),
                    json!({"enabled":state=="on"}),
                )
                .await
            }
            Thread::Tasks { id, before } => {
                let query = before.map(|id| format!("?before={id}")).unwrap_or_default();
                self.get(&format!("chats/{id}/tasks{query}")).await
            }
            Thread::Messages { id, before, task } => {
                let mut query = before.map(|id| format!("?before={id}")).unwrap_or_default();
                if let Some(task) = task {
                    query.push(if query.is_empty() { '?' } else { '&' });
                    query.push_str(&format!("task_id={task}"));
                }
                self.get(&format!("chats/{id}/messages{query}")).await
            }
            Thread::Stop {
                id,
                message_id,
                active_only,
                queued_only,
            } => {
                if queued_only {
                    let queued = message_id.context("Select a queued update with --message-id")?;
                    self.request(
                        Method::POST,
                        &format!("chats/{id}/stop"),
                        json!({"message_id":queued, "queued_only":true}),
                    )
                    .await?;
                    return Ok(json!({"cancelled_update":queued}));
                }
                let chat = self.get(&format!("chats/{id}")).await?;
                let Some(first) = chat["active_message"].as_i64() else {
                    return Ok(json!({"active_message":null}));
                };
                let ids = chat["active_messages"].as_array();
                ensure!(
                    message_id.is_some() || ids.is_none_or(|list| list.len() <= 1),
                    "Multiple tasks are running. Choose --message-id from active_messages"
                );
                let active = message_id.unwrap_or(first);
                ensure!(
                    active == first || ids.is_some_and(|list| list.contains(&json!(active))),
                    "The active message changed"
                );
                self.request(
                    Method::POST,
                    &format!("chats/{id}/stop"),
                    json!({"message_id":active, "active_only":active_only}),
                )
                .await?;
                Ok(json!({"stop_requested":active}))
            }
            Thread::Send {
                id,
                text,
                request_id,
                task,
                new_task,
                replace_message_id,
                queue_after_message_id,
                dictated,
                wait,
                timeout,
            } => {
                let text = match text {
                    Some(t) => t,
                    None => {
                        let mut t = String::new();
                        std::io::stdin().take(65537).read_to_string(&mut t)?;
                        t
                    }
                };
                let path = format!("chats/{id}");
                let mut body = target(&self.get(&path).await?);
                let request_id = request_id.unwrap_or_else(Uuid::new_v4);
                body["request_id"] = json!(request_id);
                body["text"] = json!(text);
                if let Some(task) = task {
                    body["task_id"] = json!(task);
                }
                if new_task {
                    body["new_task"] = json!(true);
                }
                if let Some(message) = replace_message_id {
                    body["replace_message_id"] = json!(message);
                }
                if let Some(message) = queue_after_message_id {
                    body["queue_after_message_id"] = json!(message);
                }
                if dictated {
                    body["dictated"] = json!(true);
                }
                let mut response = self
                    .request(Method::POST, &format!("{path}/messages"), body)
                    .await
                    .with_context(|| format!("Submission {request_id}"))?;
                response["request_id"] = json!(request_id);
                if wait {
                    let start = std::time::Instant::now();
                    let limit = Duration::from_secs(timeout);
                    loop {
                        let remaining = limit.saturating_sub(start.elapsed());
                        let wait = remaining.min(Duration::from_secs(20));
                        let messages = self
                            .get(&format!(
                                "{path}/messages?request_id={request_id}&wait_ms={}",
                                wait.as_millis()
                            ))
                            .await?;
                        // A bounded wait expired. Renew without downloading
                        // partial responses or repeating the submission.
                        if messages.is_null() && !wait.is_zero() {
                            continue;
                        }
                        let turn: Vec<_> = messages
                            .as_array()
                            .context("Missing messages")?
                            .iter()
                            .filter(|m| m["request_id"] == response["request_id"])
                            .collect();
                        ensure!(!turn.is_empty(), "Turn {request_id} was not found.");
                        if turn
                            .iter()
                            .all(|m| m["status"] != "running" && m["status"] != "queued")
                        {
                            // A reviewer may send one worker back several times.
                            // Preserve launch order even when split tasks interleave.
                            let mut seen = std::collections::HashSet::new();
                            let tasks: Vec<_> = turn
                                .iter()
                                .filter(|m| m["role"] == "assistant")
                                .filter_map(|m| m["task_id"].as_str())
                                .filter(|task| seen.insert(*task))
                                .collect();
                            if let Some(fields) = response.as_object_mut() {
                                fields.remove("queued");
                                fields.remove("task_id");
                                fields.remove("task_ids");
                            }
                            match tasks.as_slice() {
                                [] => {}
                                [task] => response["task_id"] = json!(task),
                                _ => response["task_ids"] = json!(tasks),
                            }
                            response["messages"] = json!(turn);
                            break;
                        }
                        if start.elapsed() >= limit {
                            bail!(
                                "Stopped waiting for {request_id}. Read the context for progress."
                            );
                        }
                        // Older daemons ignore wait_ms and return a running
                        // snapshot immediately. Avoid a busy loop on upgrade.
                        tokio::time::sleep(
                            limit
                                .saturating_sub(start.elapsed())
                                .min(Duration::from_millis(600)),
                        )
                        .await;
                    }
                }
                Ok(response)
            }
        }
    }
}

pub async fn execute(url: &str, action: Control) -> Result<()> {
    let host = Host {
        url,
        client: Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
    };
    let output = match action {
        Control::Agent(tool) => host.agent_tool(tool).await?,
        Control::Provider(provider) => {
            let explicit = matches!(provider, crate::provider::Provider::Reload);
            let (mut result, reload) = provider.local()?;
            if reload {
                let refreshed = host.request(Method::POST, "catalog", json!({})).await;
                if explicit {
                    refreshed?;
                    result["reloaded"] = json!(true);
                } else {
                    result["reloaded"] = json!(refreshed.is_ok());
                    if refreshed.is_err() {
                        result["notice"] = json!(
                            "Saved locally. Run ace provider reload when the local daemon is available."
                        );
                    }
                }
            }
            result
        }
        Control::Workspace(Workspace::List) => host.get("workspaces").await?,
        Control::Workspace(Workspace::Scratch) => host.space("scratch").await?,
        Control::Workspace(Workspace::Create {
            path,
            name,
            isolate,
        }) => {
            let path = path
                .canonicalize()
                .context("Choose an existing workspace folder")?;
            host.request(
                Method::POST,
                "workspaces",
                json!({
                    "workspace_path": path,
                    "name": name.unwrap_or_default(),
                    "isolate_worktree": isolate
                }),
            )
            .await?
        }
        Control::Workspace(Workspace::Edit {
            id,
            name,
            pinned,
            archived,
        }) => {
            host.request(
                Method::PATCH,
                &format!("workspaces/{id}"),
                json!({"name":name,"pinned":pinned,"archived":archived}),
            )
            .await?
        }
        Control::Context(action) => host.thread(action).await?,
        Control::Schedule(action) => host.schedule(action).await?,
        Control::Catalog { models: None } => host.get("catalog").await?,
        Control::Catalog {
            models: Some(provider),
        } => {
            let t = host
                .selection(
                    Selection {
                        provider: Some(provider),
                        ..Default::default()
                    },
                    None,
                )
                .await?;
            let mut path = format!(
                "providers/{}/models?details=true",
                t["provider"].as_str().context("Missing provider")?
            );
            if let Some(key) = t["launcher"].as_str() {
                path.push_str(&format!("&launcher={key}"));
            }
            host.get(&path).await?
        }
        Control::Skill { install: None } => {
            print!("{SKILL}");
            return Ok(());
        }
        Control::Skill { install: Some(dir) } => {
            let folder = dir.join("ace-controller");
            std::fs::create_dir_all(&folder)?;
            let path = folder.join("SKILL.md");
            if path.exists() {
                ensure!(
                    std::fs::read_to_string(&path)? == SKILL,
                    "A different skill exists at {}. Review it before replacing.",
                    path.display()
                );
            } else {
                use std::io::Write;
                std::fs::File::create_new(&path)?.write_all(SKILL.as_bytes())?;
            }
            json!({"skill":path})
        }
    };
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}
