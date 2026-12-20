mod control;
mod provider;
use ace_agents::providers::discover_providers;
use ace_core::auth::render_terminal_qr;
use ace_core::hardware::probe_hardware;
use ace_daemon::{DaemonOptions, run_daemon};
use ace_protocol::{
    AgentProviderKind, MethodologyPreset, PairingInfo, PerpetualLoopConfig, ResourceTelemetry,
    VoiceCommandRequest, VoiceCommandResponse,
};
use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "ace",
    version,
    about = "ACE Controller — Voice-first, memory-optimized Rust agent control plane"
)]
struct Cli {
    /// Daemon base URL for remote commands
    #[arg(long, env = "ACE_URL", default_value = "http://127.0.0.1:7070")]
    url: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    #[command(flatten)]
    Control(control::Control),
    /// Start the ACE Rust daemon and print a mobile QR pairing code
    Daemon {
        #[arg(long, env = "ACE_HOST", default_value = "127.0.0.1")]
        host: String,
        /// Also listen on this private LAN or VPN address for pairing
        #[arg(long, env = "ACE_MESH_IP")]
        address: Option<std::net::IpAddr>,
        /// Enable direct Android TLS. Use auto for a temporary router mapping or give public DNS:port.
        #[arg(long, env = "ACE_INTERNET", value_name = "auto|HOST:PORT")]
        internet: Option<String>,
        /// Dedicated TLS listener, separate from the local HTTP interface
        #[arg(
            long,
            env = "ACE_INTERNET_BIND",
            value_name = "IP:PORT",
            requires = "internet"
        )]
        internet_bind: Option<std::net::SocketAddr>,
        #[arg(short, long, env = "ACE_PORT", default_value_t = 7070)]
        port: u16,
        #[arg(short, long, env = "ACE_WORKSPACE")]
        workspace: Option<String>,
        #[arg(long)]
        no_qr: bool,
    },
    /// Probe host CPU, RAM, CUDA, Metal, and Vulkan capabilities
    Hardware {
        #[arg(long)]
        json: bool,
    },
    /// Check installed CLI agent providers (Claude Code, Codex, OpenCode, Gemini)
    Providers,
    /// Show live daemon status, RSS memory usage, and active loops
    Status,
    /// Display a fresh mobile/tablet pairing QR code from the running daemon
    Pair {
        /// Make a direct, certificate-pinned Android invitation
        #[arg(long)]
        internet: bool,
    },
    /// Send a spoken/text command directly to the Voice Conductor
    Say {
        /// Utterance for the Voice Conductor
        transcript: Vec<String>,
    },
    /// Launch a perpetual Ralph loop against a workspace
    Loop {
        /// Goal for the perpetual loop
        goal: String,
        #[arg(long, default_value = "claude")]
        provider: String,
        /// Explicit provider mode from ace catalog. Omit to use the CLI default.
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        verify: Option<String>,
        #[arg(long, default_value_t = true)]
        infinite: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Control(action) => control::execute(&cli.url, action).await?,
        Commands::Daemon {
            host,
            address,
            internet,
            internet_bind,
            port,
            workspace,
            no_qr,
        } => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "ace_daemon=info,ace_loops=info,ace_voice=info".into()),
                )
                .init();
            let ws = workspace.unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| ".".into())
            });
            run_daemon(DaemonOptions {
                host,
                address,
                internet,
                internet_bind,
                port,
                workspace: ws,
                print_qr: !no_qr,
            })
            .await?;
        }
        Commands::Hardware { json } => {
            let hw = probe_hardware();
            if json {
                println!("{}", serde_json::to_string_pretty(&hw)?);
            } else {
                println!("ACE Hardware Probe");
                println!("  OS / Arch       : {} / {}", hw.os, hw.arch);
                println!(
                    "  CPU Cores       : {} (SIMD: {:?})",
                    hw.cpu_cores, hw.simd_features
                );
                println!(
                    "  Memory          : {} MB avail / {} MB total",
                    hw.available_ram_mb, hw.total_ram_mb
                );
                println!(
                    "  Selected Backend: {} (available: {:?})",
                    hw.selected_backend, hw.available_backends
                );
                println!("  Memory Tier     : {:?}", hw.memory_tier);
                println!("  Recommended TTS : {}", hw.recommended_tts);
                println!("  Recommended STT : {}", hw.recommended_stt);
                println!("  Idle Eviction   : {}s", hw.idle_evict_secs);
                if hw.gpus.is_empty() {
                    println!("  GPUs            : none detected (using optimized CPU SIMD)");
                } else {
                    println!("  GPUs:");
                    for g in &hw.gpus {
                        println!(
                            "    - {} [{}] VRAM: {}",
                            g.name,
                            g.backend,
                            g.vram_mb
                                .map(|v| format!("{} MB", v))
                                .unwrap_or_else(|| "shared/unknown".into())
                        );
                    }
                }
            }
        }
        Commands::Providers => {
            let providers = discover_providers();
            for p in providers {
                let mark = if p.installed { "OK" } else { "--" };
                println!(
                    "[{}] {:18} {:10} {}",
                    mark,
                    p.display_name,
                    p.binary,
                    p.version.as_deref().unwrap_or("not installed")
                );
            }
        }
        Commands::Status => {
            let client = reqwest::Client::new();
            let tel: ResourceTelemetry = client
                .get(format!("{}/api/metrics", cli.url))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            println!("ACE Daemon Status ({})", cli.url);
            println!("  Daemon RSS     : {:.2} MB", tel.rss_mb);
            println!(
                "  Log Ring       : {} / {} KB",
                tel.ring_bytes_used / 1024,
                tel.ring_bytes_cap / 1024
            );
            println!("  Active Agents  : {}", tel.active_agents);
            println!("  Active Loops   : {}", tel.active_loops);
            println!("  Voice Loaded   : {}", tel.voice_models_loaded);
            println!("  Uptime         : {}s", tel.uptime_secs);
        }
        Commands::Pair { internet } => {
            let client = reqwest::Client::new();
            let route = if internet { "internet/pair" } else { "pair" };
            let response = client
                .get(format!("{}/api/{}", cli.url, route))
                .send()
                .await?;
            if !response.status().is_success() {
                anyhow::bail!("{}", response.text().await?);
            }
            let pair: PairingInfo = response.json().await?;
            println!("Pair URL: {}\n", pair.pair_url);
            println!("{}", render_terminal_qr(&pair.pair_url));
        }
        Commands::Say { transcript } => {
            let text = transcript.join(" ");
            let client = reqwest::Client::new();
            let resp: VoiceCommandResponse = client
                .post(format!("{}/api/voice/command", cli.url))
                .json(&VoiceCommandRequest {
                    transcript: text,
                    workspace_path: std::env::current_dir()
                        .ok()
                        .map(|p| p.to_string_lossy().to_string()),
                })
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            println!("[{}] {}", resp.action_taken, resp.spoken_reply);
        }
        Commands::Loop {
            goal,
            provider,
            mode,
            verify,
            infinite,
        } => {
            let prov = match provider.to_ascii_lowercase().as_str() {
                "codex" | "chatgpt" => AgentProviderKind::Codex,
                "copilot" => AgentProviderKind::Copilot,
                "muse" => AgentProviderKind::Muse,
                "opencode" | "open_code" => AgentProviderKind::OpenCode,
                "gemini" | "gemini_cli" => AgentProviderKind::GeminiCli,
                "aider" => AgentProviderKind::Aider,
                "hermes" => AgentProviderKind::Hermes,
                "pi" => AgentProviderKind::Pi,
                "grok" => AgentProviderKind::Grok,
                "agy" | "antigravity" => AgentProviderKind::Antigravity,
                "shell" => AgentProviderKind::Shell,
                "conductor" => AgentProviderKind::Conductor,
                "claude" | "claude_code" => AgentProviderKind::ClaudeCode,
                _ => anyhow::bail!("Unknown loop provider"),
            };
            let ws = std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".into());
            let cfg = PerpetualLoopConfig {
                name: format!(
                    "ralph-{}",
                    goal.chars()
                        .filter(|c| c.is_alphanumeric())
                        .take(10)
                        .collect::<String>()
                ),
                goal,
                workspace_path: ws,
                target: ace_protocol::ChatTarget::from_mode(prov, mode.filter(|s| s != "cli")),
                methodology: MethodologyPreset::RalphPerpetual,
                verify_command: verify,
                infinite,
                max_iterations: if infinite { None } else { Some(5) },
                breaker_threshold: 3,
                context_hygiene_pct: 65,
                adversarial_review: true,
                cooldown_secs: 5,
                isolate_worktree: true,
            };
            let client = reqwest::Client::new();
            if cfg.target.options.mode.is_some() {
                let catalog: serde_json::Value = client
                    .get(format!("{}/api/catalog", cli.url))
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                anyhow::ensure!(
                    catalog["loop_targets"] == true,
                    "Update the host before selecting a loop mode"
                );
            }
            let res: serde_json::Value = client
                .post(format!("{}/api/loops", cli.url))
                .json(&cfg)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            anyhow::ensure!(
                res["config"]["mode"].as_str() == cfg.target.options.mode.as_deref(),
                "Host did not confirm the selected mode"
            );
            println!(
                "Started perpetual loop: {}",
                serde_json::to_string_pretty(&res)?
            );
        }
    }

    Ok(())
}
