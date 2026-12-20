//! JSON tools available to an agent through ACE_CLI and the session's ACE_URL.
use super::{Host, Method, Read, Result, Uuid, Value, ensure, json};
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
    /// Recheck saved consent for this request's ACE update. Never grants access.
    UpdatePermission {
        #[arg(value_parser=["android", "computer"])]
        target: String,
        /// UUID read from the ACE app's ace-update-id file on the Android target
        #[arg(long)]
        installation_id: Option<Uuid>,
    },
    /// Inspect loop configurations, history and manage runs
    #[command(subcommand)]
    Loops(Loops),
    /// Read or add memory in this context's workspace or an explicit workspace
    #[command(subcommand)]
    Memory(Memory),
    /// Inspect or adjust the host's speech output
    #[command(subcommand)]
    Voice(Voice),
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
        "update-permission",
        "catalog",
        "workspace list",
        "workspace scratch",
        "context list",
        "context show",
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
    ];
    const WRITE: &[&str] = &[
        "workspace create",
        "workspace edit",
        "context create",
        "context rename",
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
            AgentTool::UpdatePermission {
                target,
                installation_id,
            } => {
                ensure!(
                    (target == "android") == installation_id.is_some(),
                    "Supply --installation-id for Android only"
                );
                let (Ok(chat), Ok(ticket)) = (
                    std::env::var("ACE_CONTEXT_ID")
                        .unwrap_or_default()
                        .parse::<Uuid>(),
                    std::env::var("ACE_UPDATE_TICKET")
                        .unwrap_or_default()
                        .parse::<Uuid>(),
                ) else {
                    return Ok(json!({"allowed":false}));
                };
                self.request(
                    Method::POST,
                    &format!("chats/{chat}/update-permissions/check"),
                    json!({ "target":target, "installation_id":installation_id, "ticket":ticket }),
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
        }
    }
}
