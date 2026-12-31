//! JSON tools available to an agent through ACE_CLI and the session's ACE_URL.
use super::{Duration, Host, Method, Read, Result, Uuid, Value, ensure, json};
use anyhow::Context;
use clap::{CommandFactory, Subcommand};

#[derive(Subcommand)]
pub enum AgentTool {
    /// Discover agent commands, usage and which ones change state (works offline)
    Tools,
    /// Show host health, resource use and the caller's context and task IDs
    Inspect,
    /// List active main-chat replies and subagents across contexts, without their prompts
    Activity,
    /// Inspect loop configurations, history and manage runs
    #[command(subcommand)]
    Loops(Loops),
    /// Read or add memory in this context's workspace or an explicit workspace
    #[command(subcommand)]
    Memory(Memory),
    /// Inspect or adjust the host's speech output
    #[command(subcommand)]
    Voice(Voice),
    /// Consult the parent chat orchestrator read-only from a running subagent
    #[command(subcommand)]
    Orchestrator(Orchestrator),
    /// Coordinate with active ACE workers in this chat
    #[command(subcommand)]
    Team(Team),
    /// Request human control of an isolated browser demo from a running task
    #[command(subcommand)]
    Browser(Browser),
    /// Request or manage interactive human-in-the-loop screen handoff on this host
    #[command(subcommand)]
    Handoff(Handoff),
}

#[derive(Subcommand)]
pub enum Handoff {
    /// Inspect host handoff toggle, display preflight status, and any active session
    Status,
    /// Pause this agent and let the user interact with the host screen, then resume on handback
    Screen {
        /// Short public reason shown in chat (never include secrets)
        #[arg(long)]
        reason: String,
        /// Optional extra context shown on the handoff card
        #[arg(long)]
        detail: Option<String>,
        /// Optional display ID from `ace handoff status`
        #[arg(long)]
        display: Option<String>,
        /// Maximum seconds to wait for user handback (15–900, default 600)
        #[arg(long, default_value_t = 600)]
        timeout: u64,
        /// Context ID (defaults to ACE_CONTEXT_ID)
        #[arg(long, env = "ACE_CONTEXT_ID")]
        context: Option<Uuid>,
        /// Running subagent task ID (defaults to ACE_TASK_ID when inside a subagent)
        #[arg(long, env = "ACE_TASK_ID")]
        task: Option<Uuid>,
    },
    /// Immediately cancel any pending or active handoff session on this host
    Cancel,
}

#[derive(Subcommand)]
pub enum Browser {
    /// Pause for an explicit handback from the designated local practice viewer
    Handoff {
        /// Public label for the request. Do not include secrets.
        #[arg(long, default_value = "Complete the simulated sign-in")]
        reason: String,
        #[arg(long, default_value = "chromium", value_parser = ["brave", "chromium"])]
        browser: String,
    },
    /// Complete the practice task in the returned tab once, then close it
    FinishDemo,
}

#[cfg(unix)]
async fn browser_command(command: Browser) -> Result<Value> {
    use std::os::{fd::AsFd, unix::net::UnixStream};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    ensure!(
        std::env::var("ACE_BROWSER_CHANNEL").as_deref() == Ok("stdin"),
        "Browser Handoff requires a sandboxed practice task"
    );
    let socket = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    ensure!(
        socket.peer_addr()?.is_unnamed(),
        "Expected a private task channel"
    );
    socket.set_nonblocking(true)?;
    let mut stream = tokio::net::UnixStream::from_std(socket)?;
    let request = match command {
        Browser::Handoff { reason, browser } => {
            json!({"action":"handoff", "reason":reason, "browser":browser})
        }
        Browser::FinishDemo => json!({"action":"finish"}),
    }
    .to_string();
    ensure!(request.len() <= 1024, "Handoff request too large");
    tokio::time::timeout(Duration::from_secs(320), async {
        stream.write_u16(request.len() as u16).await?;
        stream.write_all(request.as_bytes()).await?;
        let size = stream.read_u16().await?;
        ensure!(size <= 256, "Invalid handoff reply");
        let mut reply = vec![0; usize::from(size)];
        stream.read_exact(&mut reply).await?;
        Ok(serde_json::from_slice(&reply)?)
    })
    .await
    .context("Browser Handoff timed out")?
}

#[derive(Subcommand)]
pub enum Team {
    /// Show active peers in this chat and notes addressed to this worker
    Status,
    /// Send a brief factual note to one running peer without assigning work
    Update {
        /// Recipient task ID from team status
        to: Uuid,
        /// Up to 2 KiB of non-sensitive information (stdin when omitted)
        text: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum Orchestrator {
    /// Ask the parent chat orchestrator a question (escalates to live user approval if needed)
    Ask {
        /// Question for the orchestrator (reads stdin when omitted)
        question: Option<String>,
        /// Short title displayed if escalated to the user for live approval
        #[arg(long)]
        title: Option<String>,
        /// Extra scope or impact summary displayed if escalated to the user
        #[arg(long)]
        detail: Option<String>,
        /// Explicitly mark this query as requesting user approval mid-run
        #[arg(long)]
        approval: bool,
        /// Return immediately with action=escalate instead of waiting for live user approval
        #[arg(long)]
        no_wait_user: bool,
        /// Seconds to wait for live user approval when escalated (default 900)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
        /// Context ID (defaults to ACE_CONTEXT_ID)
        #[arg(long, env = "ACE_CONTEXT_ID")]
        context: Option<Uuid>,
        /// Running subagent task ID (defaults to ACE_TASK_ID)
        #[arg(long, env = "ACE_TASK_ID")]
        task: Option<Uuid>,
    },
}

#[derive(Subcommand)]
pub enum Loops {
    /// List saved loop configurations and their revisions
    Configs,
    /// List active and historical loop runs
    List,
    /// Show iterations for a run
    Iterations { id: Uuid },
    /// Start a reviewed configuration with a goal for this run only
    Run {
        id: Uuid,
        #[arg(long)]
        revision: u32,
        #[arg(long)]
        goal: String,
    },
    /// Pause an active loop
    Pause { id: Uuid },
    /// Resume a paused loop
    Resume { id: Uuid },
    /// Stop a loop run
    Stop { id: Uuid },
}

#[derive(Subcommand)]
pub enum Memory {
    /// Read recent entries in the selected workspace
    List {
        /// Workspace ID, scratch or default. Uses the calling context when omitted.
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Record a reusable lesson in the selected workspace
    Add {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        title: String,
        #[arg(long, value_parser=["verified_pattern", "pitfall", "architecture", "voice_principle"])]
        category: String,
        /// Read from stdin when omitted
        lesson: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum Voice {
    /// Inspect the engine, speaker, speed and whether speech runs on the device
    Show,
    /// List speaker IDs for the configured engine
    List,
    /// Set the host speaker or playback speed (0.5 to 2.0)
    Set {
        #[arg(long, required_unless_present = "speed")]
        speaker: Option<String>,
        #[arg(long)]
        speed: Option<f32>,
    },
}

// Generate usage from the same argument parser that executes each tool. Only
// advertise selected operations. A new administrative command stays private by default.
fn manifest() -> Value {
    const READ: &[&str] = &[
        "inspect",
        "activity",
        "catalog",
        "workspace list",
        "workspace scratch",
        "context list",
        "context show",
        "context tasks",
        "context messages",
        "schedule list",
        "schedule show",
        "schedule logs",
        "memory list",
        "loops list",
        "loops configs",
        "loops iterations",
        "voice list",
        "voice show",
        "orchestrator ask",
        "team status",
        "handoff status",
    ];
    const WRITE: &[&str] = &[
        "team update",
        "browser handoff",
        "browser finish-demo",
        "handoff screen",
        "handoff cancel",
        "workspace create",
        "workspace edit",
        "context create",
        "context rename",
        "context archive",
        "context restore",
        "context set",
        "context auto-check",
        "context send",
        "context stop",
        "schedule create",
        "schedule run-once",
        "schedule edit",
        "schedule pause",
        "schedule resume",
        "schedule delete",
        "memory add",
        "loops run",
        "loops pause",
        "loops resume",
        "loops stop",
        "voice set",
    ];
    let mut root = crate::Cli::command();
    root.build();
    let tools = READ
        .iter()
        .chain(WRITE)
        .map(|name| {
            let cmd = name.split_whitespace().fold(&root, |parent, part| {
                parent
                    .find_subcommand(part)
                    .expect("registered ACE command")
            });
            json!({
                "command": name, "read_only": READ.contains(name),
                "description": cmd.get_about().map(|s| s.to_string()).unwrap_or_default(),
                "usage": cmd.clone().render_usage().to_string().trim_start_matches("Usage: ")
            })
        })
        .collect::<Vec<_>>();
    json!({"version": 1, "tools": tools, "help": "Use $ACE_CLI <command> --help for flags. Respect ACE_URL. Changes require user authorization."})
}

fn voice_summary(cfg: &Value) -> Value {
    json!({"engine": cfg["tts_engine"], "speaker": cfg["tts_voice"],
        "speed": cfg["tts_speed"], "on_device": cfg["tts_endpoint"].is_null()})
}

impl Host<'_> {
    async fn agent_workspace(&self, key: Option<String>) -> Result<String> {
        let path = if let Some(key) = key {
            self.space(&key).await?["path"].clone()
        } else if let Some(id) = std::env::var_os("ACE_CONTEXT_ID") {
            let context = id.to_string_lossy().parse::<Uuid>()?;
            let chat = self.get(&format!("chats/{context}")).await?;
            chat["worktree_path"]
                .as_str()
                .map(Value::from)
                .unwrap_or_else(|| chat["workspace_path"].clone())
        } else {
            self.get("workspaces").await?["default"].clone()
        };
        Ok(path
            .as_str()
            .filter(|p| !p.is_empty())
            .context("Missing workspace")?
            .to_owned())
    }

    pub(super) async fn agent_tool(&self, action: AgentTool) -> Result<Value> {
        match action {
            AgentTool::Tools => Ok(manifest()),
            AgentTool::Inspect => Ok(json!({
                "health": self.get("health").await?, "metrics": self.get("metrics").await?,
                "context_id": std::env::var("ACE_CONTEXT_ID").ok(),
                "task_id": std::env::var("ACE_TASK_ID").ok(),
            })),
            AgentTool::Activity => self.get("activity").await,
            AgentTool::Team(command) => {
                let worker_id = |key: &str| {
                    std::env::var(key)
                        .ok()
                        .and_then(|v| v.parse::<Uuid>().ok())
                        .context("Team commands require a running ACE task")
                };
                let chat = worker_id("ACE_CONTEXT_ID")?;
                let task = worker_id("ACE_TASK_ID")?;
                let session = worker_id("ACE_TEAM_SESSION")?;
                let payload = match command {
                    Team::Status => json!({"action":"status", "session": session}),
                    Team::Update { to, text } => {
                        let text = match text {
                            Some(text) => text,
                            None => {
                                let mut buf = String::new();
                                std::io::stdin().take(2049).read_to_string(&mut buf)?;
                                buf
                            }
                        };
                        ensure!(text.len() <= 2048, "Peer updates are limited to 2 KiB");
                        json!({"action":"update", "session":session, "to":to, "text":text})
                    }
                };
                self.request(
                    Method::POST,
                    &format!("chats/{chat}/tasks/{task}/team"),
                    payload,
                )
                .await
            }
            AgentTool::Loops(cmd) => match cmd {
                Loops::List => self.get("loops").await,
                Loops::Configs => self.get("loop-configs").await,
                Loops::Iterations { id } => self.get(&format!("loops/{id}/iterations")).await,
                Loops::Run { id, revision, goal } => {
                    self.request(
                        Method::POST,
                        &format!("loop-configs/{id}/run?revision={revision}"),
                        json!({"goal": goal}),
                    )
                    .await
                }
                Loops::Pause { id } => {
                    self.request(Method::POST, &format!("loops/{id}/pause"), json!({}))
                        .await
                }
                Loops::Resume { id } => {
                    self.request(Method::POST, &format!("loops/{id}/resume"), json!({}))
                        .await
                }
                Loops::Stop { id } => {
                    self.request(Method::POST, &format!("loops/{id}/stop"), json!({}))
                        .await
                }
            },
            AgentTool::Memory(Memory::List { workspace }) => {
                let path = self.agent_workspace(workspace).await?;
                let mut url = reqwest::Url::parse(self.url)?;
                url.query_pairs_mut()
                    .clear()
                    .append_pair("workspace", &path);
                self.get(&format!("memory?{}", url.query().unwrap_or_default()))
                    .await
            }
            AgentTool::Memory(Memory::Add {
                workspace,
                title,
                category,
                lesson,
            }) => {
                let mut body = String::new();
                if let Some(text) = lesson {
                    body = text;
                } else {
                    std::io::stdin().read_to_string(&mut body)?;
                }
                ensure!(
                    !body.trim().is_empty() && !title.trim().is_empty(),
                    "Provide a title and lesson"
                );
                let path = self.agent_workspace(workspace).await?;
                self.request(Method::POST, "memory", json!({
                    "workspace_path": path, "category": category, "title": title.trim(), "lesson": body.trim()
                })).await
            }
            AgentTool::Voice(Voice::Show) => Ok(voice_summary(&self.get("voice/config").await?)),
            AgentTool::Voice(Voice::List) => self.get("voice/voices").await,
            AgentTool::Voice(Voice::Set { speaker, speed }) => {
                let mut config = self.get("voice/config").await?;
                if let Some(speed) = speed {
                    ensure!(
                        (0.5..=2.0).contains(&speed),
                        "Speed must be between 0.5 and 2.0"
                    );
                    config["tts_speed"] = json!(speed);
                }
                if let Some(id) = speaker {
                    ensure!(
                        config["tts_endpoint"].is_string(),
                        "On-device speech uses the device's installed voices"
                    );
                    let choices = self.get("voice/voices").await?;
                    ensure!(
                        choices["voices"]
                            .as_array()
                            .is_some_and(|voices| voices.iter().any(|v| v == &id)),
                        "Choose a speaker ID from ace voice list"
                    );
                    config["tts_voice"] = json!(id);
                }
                Ok(voice_summary(
                    &self.request(Method::PUT, "voice/config", config).await?,
                ))
            }
            #[cfg(unix)]
            AgentTool::Browser(command) => browser_command(command).await,
            #[cfg(not(unix))]
            AgentTool::Browser(_) => anyhow::bail!("Browser Handoff requires Linux"),
            AgentTool::Handoff(cmd) => match cmd {
                Handoff::Status => match self.get("handoff/config").await {
                    Ok(cfg) => Ok(cfg),
                    Err(_) => self.get("handoff/status").await,
                },
                Handoff::Cancel => {
                    self.request(Method::POST, "handoff/cancel", json!({}))
                        .await
                }
                Handoff::Screen {
                    reason,
                    detail,
                    display,
                    timeout,
                    context,
                    task,
                } => {
                    let clean_reason = reason.trim();
                    ensure!(
                        !clean_reason.is_empty(),
                        "Provide --reason describing what the user should complete on screen"
                    );
                    let chat_id = context.context(
                        "Specify --context or run inside an ACE context (ACE_CONTEXT_ID)",
                    )?;
                    let timeout_secs = timeout.clamp(15, 900);
                    let mut payload = json!({
                        "kind": "screen",
                        "reason": clean_reason,
                        "timeout_secs": timeout_secs,
                    });
                    if let Some(tid) = task {
                        payload["task_id"] = json!(tid);
                    }
                    if let Some(d) = detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        payload["detail"] = json!(d);
                    }
                    if let Some(disp) = display.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    {
                        payload["display"] = json!(disp);
                    }
                    let initial = self
                        .request_with_timeout(
                            Method::POST,
                            &format!("chats/{chat_id}/handoff/request"),
                            payload,
                            Duration::from_secs(30),
                        )
                        .await?;
                    let handoff_id = initial["handoff_id"]
                        .as_str()
                        .context("Missing handoff_id in handoff request response")?;
                    let deadline =
                        std::time::Instant::now() + Duration::from_secs(timeout_secs + 15);
                    loop {
                        let remaining =
                            deadline.saturating_duration_since(std::time::Instant::now());
                        if remaining.is_zero() {
                            return Ok(json!({
                                "action": "expired",
                                "handoff_id": handoff_id,
                                "reason": "Timed out waiting for screen handoff return.",
                            }));
                        }
                        let wait_ms = (remaining.as_millis() as u64).clamp(100, 20_000);
                        let mut query = format!("wait_ms={wait_ms}");
                        if let Some(tid) = task {
                            query.push_str(&format!("&task_id={tid}"));
                        }
                        let res = self
                            .request_with_timeout(
                                Method::GET,
                                &format!("chats/{chat_id}/handoff/{handoff_id}/wait?{query}"),
                                Value::Null,
                                Duration::from_secs(30),
                            )
                            .await?;
                        if !res.is_null() {
                            return Ok(res);
                        }
                    }
                }
            },
            AgentTool::Orchestrator(Orchestrator::Ask {
                question,
                title,
                detail,
                approval,
                no_wait_user,
                timeout,
                context,
                task,
            }) => {
                let q = match question {
                    Some(text) => text,
                    None => {
                        let mut buf = String::new();
                        std::io::stdin().take(16_385).read_to_string(&mut buf)?;
                        buf
                    }
                };
                ensure!(
                    !q.trim().is_empty(),
                    "Provide a question for the orchestrator"
                );
                let chat_id = context
                    .context("Specify --context or run inside an ACE context (ACE_CONTEXT_ID)")?;
                let task_id = task
                    .context("Specify --task or run inside a delegated subagent (ACE_TASK_ID)")?;
                let mut payload = json!({
                    "question": q.trim(),
                    "task_id": task_id,
                    "escalate_to_user": !no_wait_user,
                });
                if approval {
                    payload["approval"] = json!(true);
                }
                if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    payload["title"] = json!(t);
                }
                if let Some(d) = detail.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    payload["detail"] = json!(d);
                }
                let initial = self
                    .request_with_timeout(
                        Method::POST,
                        &format!("chats/{chat_id}/orchestrator/query"),
                        payload,
                        Duration::from_secs(180),
                    )
                    .await?;
                if initial["action"] != "pending_user" {
                    return Ok(initial);
                }
                let approval_id = initial["approval_id"]
                    .as_str()
                    .context("Missing approval_id in pending_user response")?;
                let deadline =
                    std::time::Instant::now() + Duration::from_secs(timeout.clamp(1, 3600));
                loop {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return Ok(json!({
                            "action": "expired",
                            "approved": false,
                            "answer": "Timed out waiting for user approval.",
                            "approval_id": approval_id,
                            "orchestrator_target": initial["orchestrator_target"],
                            "queries_remaining": initial["queries_remaining"],
                        }));
                    }
                    let wait_ms = (remaining.as_millis() as u64).clamp(100, 20_000);
                    let mut res = self
                        .request_with_timeout(
                            Method::GET,
                            &format!(
                                "chats/{chat_id}/subagent-approvals/{approval_id}?task_id={task_id}&wait_ms={wait_ms}"
                            ),
                            Value::Null,
                            Duration::from_secs(30),
                        )
                        .await?;
                    if !res.is_null() {
                        if let Some(obj) = res.as_object_mut() {
                            obj.entry("orchestrator_target".to_string())
                                .or_insert_with(|| initial["orchestrator_target"].clone());
                            obj.entry("queries_remaining".to_string())
                                .or_insert_with(|| initial["queries_remaining"].clone());
                        }
                        return Ok(res);
                    }
                }
            }
        }
    }
}
