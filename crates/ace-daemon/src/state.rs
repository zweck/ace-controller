use ace_agents::conductor::{ConductorIntent, parse_voice_intent};
use ace_agents::providers::discover_providers_fast;
use ace_agents::runner::{AgentManager, LogCallback, UpdateCallback};
use ace_agents::terminal::TerminalManager;
use ace_core::auth::{build_pairing_info, generate_token, hash_token};
use ace_core::hardware::probe_hardware;
use ace_core::memory::current_rss_bytes;
use ace_core::ring::BoundedRing;
use ace_core::store::AceStore;
use ace_loops::LoopEngine;
use ace_loops::engine::{LoopEventCallback, LoopLogCallback, MemoryCallback};
use ace_protocol::{
    HardwareProfile, LogEntry, MemoryEntry, PairingInfo, PerpetualLoopConfig, PrismState,
    ProviderDiagnostic, ResourceTelemetry, ServerEvent, SpawnAgentRequest, VoiceCommandResponse,
};
use ace_voice::VoiceEngine;
use anyhow::Result;
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

const MODEL_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct ModelCacheInner {
    entries: HashMap<String, (Instant, Arc<ace_agents::chat::ModelCatalog>)>,
    inflight: HashMap<String, watch::Sender<bool>>,
}

/// Bounded in-memory TTL + singleflight cache for provider model discovery so
/// navigating between chats or tabs never repeatedly spawns slow CLI subprocesses.
#[derive(Default)]
pub struct ModelCache {
    inner: Mutex<ModelCacheInner>,
}

struct InflightGuard<'a> {
    cache: &'a ModelCache,
    key: String,
    tx: watch::Sender<bool>,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.cache.inner.lock();
        if inner
            .inflight
            .get(&self.key)
            .is_some_and(|existing| existing.same_channel(&self.tx))
        {
            inner.inflight.remove(&self.key);
        }
        let _ = self.tx.send(true);
    }
}

impl ModelCache {
    pub fn clear(&self) {
        self.inner.lock().entries.clear();
    }

    /// Non-blocking cache lookup for warm, non-expired model catalogs.
    pub fn peek(&self, key: &str) -> Option<Arc<ace_agents::chat::ModelCatalog>> {
        let inner = self.inner.lock();
        inner
            .entries
            .get(key)
            .filter(|(saved_at, _)| saved_at.elapsed() < MODEL_CACHE_TTL)
            .map(|(_, catalog)| Arc::clone(catalog))
    }

    pub async fn get_or_load<F, Fut>(
        &self,
        key: &str,
        load: F,
    ) -> Arc<ace_agents::chat::ModelCatalog>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = ace_agents::chat::ModelCatalog>,
    {
        loop {
            let role = {
                let mut inner = self.inner.lock();
                if let Some((saved_at, catalog)) = inner.entries.get(key) {
                    if saved_at.elapsed() < MODEL_CACHE_TTL {
                        return Arc::clone(catalog);
                    }
                    inner.entries.remove(key);
                }
                if let Some(tx) = inner.inflight.get(key) {
                    Err(tx.subscribe())
                } else {
                    let (tx, _rx) = watch::channel(false);
                    inner.inflight.insert(key.to_owned(), tx.clone());
                    Ok(tx)
                }
            };
            match role {
                Err(mut rx) => {
                    let _ = rx.wait_for(|done| *done).await;
                }
                Ok(tx) => {
                    let guard = InflightGuard {
                        cache: self,
                        key: key.to_owned(),
                        tx,
                    };
                    let catalog = Arc::new(load().await);
                    if !catalog.models.is_empty() {
                        self.inner
                            .lock()
                            .entries
                            .insert(key.to_owned(), (Instant::now(), Arc::clone(&catalog)));
                    }
                    drop(guard);
                    return catalog;
                }
            }
        }
    }
}

pub struct AppState {
    pub hardware: HardwareProfile,
    pub(crate) resources: crate::resources::Monitor,
    pub launchers: Mutex<ace_agents::chat::Launchers>,
    pub providers: Mutex<Vec<ProviderDiagnostic>>,
    pub model_cache: ModelCache,
    pub store: Arc<AceStore>,
    pub voice: Arc<VoiceEngine>,
    pub agents: Arc<AgentManager>,
    pub terminals: Arc<TerminalManager>,
    pub loops: Arc<LoopEngine>,
    pub logs: Mutex<BoundedRing<LogEntry>>,
    pub log_seq: AtomicU64,
    pub events: broadcast::Sender<ServerEvent>,
    pub prism_state: Mutex<PrismState>,
    pub permissions: Arc<ace_agents::chat::permissions::Permissions>,
    pub subagent_approvals: Arc<crate::chats::subagent_approvals::SubagentApprovals>,
    pub handoff: Arc<crate::handoff::HandoffBroker>,
    pub target_limits: Arc<crate::chats::limits::TargetLimits>,
    pub chat_runs: crate::chats::Runs,
    pub device_changes: tokio::sync::watch::Sender<u64>,
    pub started_at: Instant,
    pub(crate) internet_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) internet: Mutex<crate::internet::Status>,
    pub port: u16,
    pub pairing_address: Option<std::net::IpAddr>,
    pub default_workspace: String,
    pub scratch_id: i64,
}

impl AppState {
    pub fn initialize(
        db_path: &Path,
        port: u16,
        default_workspace: String,
        pairing_address: Option<std::net::IpAddr>,
    ) -> Result<Arc<Self>> {
        let store = Arc::new(AceStore::open(db_path)?);
        let hardware = probe_hardware();
        let providers = Mutex::new(discover_providers_fast());
        let voice_path = db_path
            .parent()
            .unwrap_or(Path::new("."))
            .join("voice.json");
        let voice = Arc::new(VoiceEngine::from_hardware_with_path(
            &hardware,
            Some(voice_path),
        ));

        let existing_agents = store.list_agents().unwrap_or_default();
        let existing_loops = store.list_loops().unwrap_or_default();

        let (events, _) = broadcast::channel(1024);
        let permissions = ace_agents::chat::permissions::Permissions::new(events.clone());
        let subagent_approvals =
            Arc::new(crate::chats::subagent_approvals::SubagentApprovals::new());
        let handoff_path = db_path
            .parent()
            .unwrap_or(Path::new("."))
            .join("handoff.json");
        let handoff = Arc::new(crate::handoff::HandoffBroker::new(handoff_path));
        let target_limits = Arc::new(crate::chats::limits::TargetLimits::new());
        let agents = Arc::new(AgentManager::new(existing_agents, permissions.clone()));
        let terminals = Arc::new(TerminalManager::new());
        store.recover_chats()?;
        let default_workspace = std::fs::canonicalize(default_workspace)?
            .display()
            .to_string();
        anyhow::ensure!(
            Path::new(&default_workspace).is_dir(),
            "Workspace must be a directory"
        );
        store.register_workspace(&default_workspace, &default_workspace, "", None)?;

        // Keep casual chats out of the host project. Use the database's
        // directory so isolated daemons never share a Scratch workspace.
        let scratch = db_path.parent().unwrap_or(Path::new(".")).join("scratch");
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.recursive(true).create(&scratch)?;
        anyhow::ensure!(
            scratch.symlink_metadata()?.is_dir(),
            "Scratch must be a directory inside ACE_HOME"
        );
        let path = scratch.canonicalize()?.display().to_string();
        let mut scratch = store.register_workspace(&path, &path, "Scratch", None)?;
        scratch.name = "Scratch".into();
        scratch.archived = false;
        scratch.pinned = true;
        store.update_workspace(&scratch)?;

        // Strict 512 KB hard cap on in-memory log ring buffer
        let logs = Mutex::new(BoundedRing::new(500, 512 * 1024));

        let launchers = Mutex::new(ace_agents::chat::launchers()?);
        let state = Arc::new_cyclic(|weak: &std::sync::Weak<Self>| {
            // Resolve against the same live host catalog on every iteration,
            // including after a restart, without keeping the daemon alive.
            let host = weak.clone();
            let loops = Arc::new(LoopEngine::new(
                Arc::clone(&store),
                existing_loops,
                crate::chats::loop_intent,
                permissions.clone(),
                Box::new(move |target| {
                    let state = host
                        .upgrade()
                        .ok_or_else(|| anyhow::anyhow!("Host unavailable"))?;
                    crate::chats::installed(&state, target).map_err(|(_, err)| {
                        anyhow::anyhow!(
                            "{}",
                            err.0["error"].as_str().unwrap_or("Provider unavailable")
                        )
                    })
                }),
            ));
            Self {
                hardware,
                resources: crate::resources::Monitor::new(db_path),
                providers,
                launchers,
                model_cache: ModelCache::default(),
                store,
                voice,
                agents,
                terminals,
                loops,
                logs,
                log_seq: AtomicU64::new(1),
                events,
                prism_state: Mutex::new(PrismState::Idle),
                permissions,
                subagent_approvals,
                handoff,
                target_limits,
                chat_runs: Default::default(),
                device_changes: tokio::sync::watch::channel(0).0,
                started_at: Instant::now(),
                internet_task: Default::default(),
                internet: Default::default(),
                port,
                pairing_address,
                scratch_id: scratch.id,
                default_workspace,
            }
        });

        state.push_log(
            "daemon",
            "info",
            format!(
                "ACE online — backend: {} ({:?} tier), TTS: {}, STT: {}",
                state.hardware.selected_backend,
                state.hardware.memory_tier,
                state.hardware.recommended_tts,
                state.hardware.recommended_stt
            ),
        );

        Ok(state)
    }

    pub fn push_log(
        &self,
        source: impl Into<String>,
        level: impl Into<String>,
        message: impl Into<String>,
    ) {
        let entry = LogEntry {
            seq: self.log_seq.fetch_add(1, Ordering::Relaxed),
            source: source.into(),
            level: level.into(),
            message: message.into(),
            timestamp: Utc::now(),
        };
        self.logs.lock().push(entry.clone());
        let _ = self.events.send(ServerEvent::Log(entry));
    }

    pub fn recent_logs(&self, limit: usize) -> Vec<LogEntry> {
        self.logs
            .lock()
            .recent(limit)
            .into_iter()
            .cloned()
            .collect()
    }

    pub fn set_prism_state(&self, state: PrismState, spectrum: [f32; 16], rms: f32) {
        *self.prism_state.lock() = state;
        let _ = self.events.send(ServerEvent::Prism {
            state,
            spectrum,
            rms,
        });
    }

    pub fn telemetry(&self) -> ResourceTelemetry {
        let rss_bytes = current_rss_bytes();
        // Chat continuations log while holding chat_runs. Never wait for
        // that lock with the log ring held by a telemetry tick.
        let (ring_bytes_used, ring_bytes_cap) = {
            let ring = self.logs.lock();
            (ring.used_bytes(), ring.max_bytes())
        };
        let active_agents = self.agents.active_count() + self.chat_runs.lock().len();
        ResourceTelemetry {
            workloads: ace_agents::memory::snapshot(),
            rss_bytes,
            rss_mb: (rss_bytes as f64) / (1024.0 * 1024.0),
            ring_bytes_used,
            ring_bytes_cap,
            active_agents,
            active_loops: self.loops.active_count(),
            voice_models_loaded: self.voice.models_loaded(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            timestamp: Utc::now(),
        }
    }

    pub fn pairing_info(&self) -> Result<PairingInfo> {
        let address = self.pairing_address.ok_or_else(|| anyhow::anyhow!(
            "For Android use Internet access above. For a private web link, start ACE with --address and your computer’s LAN or VPN address."
        ))?;
        let pair = build_pairing_info(self.port, generate_token(), address);
        self.store
            .issue_invite(&hash_token(&pair.token), pair.expires_at.timestamp())?;
        Ok(pair)
    }

    pub fn agent_callbacks(
        self: &Arc<Self>,
    ) -> (
        LogCallback,
        UpdateCallback,
        ace_agents::runner::WatchdogCallback,
    ) {
        let s1 = Arc::clone(self);
        let on_log: LogCallback = Arc::new(move |id, level, msg| {
            s1.push_log(format!("agent:{}", &id.to_string()[..6]), level, msg);
        });

        let s2 = Arc::clone(self);
        let on_update: UpdateCallback = Arc::new(move |session| {
            let _ = s2.store.upsert_agent(&session);
            let _ = s2.events.send(ServerEvent::AgentUpdated(session));
        });

        let s3 = Arc::clone(self);
        let on_watchdog: ace_agents::runner::WatchdogCallback =
            Arc::new(move |id, title, spoken| {
                s3.push_log(
                    format!("watchdog:{}", &id.to_string()[..6]),
                    "warn",
                    &spoken,
                );
                s3.set_prism_state(PrismState::NeedsApproval, [0.75; 16], 0.72);
                let _ = s3.events.send(ServerEvent::ProactiveAlert {
                    severity: "warn".into(),
                    title,
                    spoken_message: spoken,
                    agent_id: Some(id),
                    loop_id: None,
                });
            });

        (on_log, on_update, on_watchdog)
    }

    pub fn loop_callbacks(
        self: &Arc<Self>,
    ) -> (LoopEventCallback, LoopLogCallback, MemoryCallback) {
        let s1 = Arc::clone(self);
        let on_update: LoopEventCallback = Arc::new(move |lp| {
            let _ = s1.events.send(ServerEvent::LoopUpdated(lp));
        });

        let s2 = Arc::clone(self);
        let on_log: LoopLogCallback = Arc::new(move |id, level, msg| {
            s2.push_log(format!("loop:{}", &id.to_string()[..6]), level, msg);
        });

        let s3 = Arc::clone(self);
        let on_memory: MemoryCallback = Arc::new(move |entry| {
            let _ = s3.events.send(ServerEvent::MemoryAdded(entry));
        });

        (on_update, on_log, on_memory)
    }

    /// Processes a spoken command through the Voice Conductor, dispatches real
    /// agent/loop/memory actions, and optionally synthesizes Qwen3-TTS audio.
    pub async fn handle_voice_command(
        self: &Arc<Self>,
        transcript: &str,
        workspace_override: Option<String>,
    ) -> VoiceCommandResponse {
        let workspace = workspace_override
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.default_workspace.clone());

        let _ = self.events.send(ServerEvent::VoiceTranscript {
            role: "user".into(),
            text: transcript.to_string(),
            finalized: true,
        });

        self.set_prism_state(PrismState::Thinking, [0.35; 16], 0.35);

        let intent = parse_voice_intent(transcript);
        let mut affected_agent_id = None;
        let mut affected_loop_id = None;

        let (spoken_reply, action_taken, next_prism) = match intent {
            ConductorIntent::StatusBriefing => {
                let tel = self.telemetry();
                let reply = format!(
                    "Control plane is nominal on {} backend at {:.1} megabytes resident memory. You have {} active agents and {} perpetual loops running.",
                    self.hardware.selected_backend, tel.rss_mb, tel.active_agents, tel.active_loops
                );
                (reply, "status_briefing".into(), PrismState::Speaking)
            }
            ConductorIntent::HardwareReport => {
                let tel = self.telemetry();
                let gpu_desc = self
                    .hardware
                    .gpus
                    .first()
                    .map(|g| format!("{} via {}", g.name, g.backend))
                    .unwrap_or_else(|| format!("CPU with {} cores", self.hardware.cpu_cores));
                let reply = format!(
                    "Running on {} in {:?} memory tier. Current daemon footprint is {:.1} megabytes, with {} recommended for speech synthesis.",
                    gpu_desc, self.hardware.memory_tier, tel.rss_mb, self.hardware.recommended_tts
                );
                (reply, "hardware_report".into(), PrismState::Speaking)
            }
            ConductorIntent::StopAll => {
                let (_, on_agent_upd, _) = self.agent_callbacks();
                let (on_loop_upd, _, _) = self.loop_callbacks();
                let mut a = self.agents.stop_all(&on_agent_upd);
                for run in self.chat_runs.lock().values_mut() {
                    if run
                        .cancel
                        .take()
                        .is_some_and(|cancel| cancel.send(()).is_ok())
                    {
                        a += 1;
                    }
                }
                let l = self.loops.stop_all(&on_loop_upd);
                (
                    format!(
                        "Stopped {} agents and {} perpetual loops immediately.",
                        a, l
                    ),
                    "stop_all".into(),
                    PrismState::Idle,
                )
            }
            ConductorIntent::PauseLoops => {
                let (on_loop_upd, _, _) = self.loop_callbacks();
                let n = self.loops.pause_all(&on_loop_upd);
                (
                    format!(
                        "Paused {} running loops. Say resume loops whenever you are ready.",
                        n
                    ),
                    "pause_loops".into(),
                    PrismState::Idle,
                )
            }
            ConductorIntent::ResumeLoops => {
                let (on_upd, on_log, on_mem) = self.loop_callbacks();
                let paused: Vec<Uuid> = self
                    .loops
                    .list()
                    .into_iter()
                    .filter(|l| l.status == ace_protocol::LoopStatus::Paused)
                    .map(|l| l.id)
                    .collect();
                let count = paused.len();
                for id in paused {
                    self.loops.resume(
                        id,
                        Arc::clone(&on_upd),
                        Arc::clone(&on_log),
                        Arc::clone(&on_mem),
                    );
                }
                (
                    format!(
                        "Resumed {} perpetual loops with fresh context hygiene.",
                        count
                    ),
                    "resume_loops".into(),
                    PrismState::Looping,
                )
            }
            ConductorIntent::RememberLesson { title, lesson } => {
                let entry = MemoryEntry {
                    id: Uuid::new_v4(),
                    workspace_path: workspace,
                    category: "voice_principle".into(),
                    title: title.clone(),
                    lesson,
                    source_loop_id: None,
                    created_at: Utc::now(),
                };
                let _ = self.store.add_memory(&entry);
                let _ = self.events.send(ServerEvent::MemoryAdded(entry));
                (
                    format!(
                        "Saved to compounding repository memory: {}. Future loop iterations will honor it.",
                        title
                    ),
                    "memory_saved".into(),
                    PrismState::Speaking,
                )
            }
            ConductorIntent::StartLoop {
                goal,
                provider,
                methodology,
                infinite,
                verify_command,
            } => {
                let (on_upd, on_log, on_mem) = self.loop_callbacks();
                let cfg = PerpetualLoopConfig {
                    name: format!("voice-loop-{}", &Uuid::new_v4().to_string()[..4]),
                    goal: goal.clone(),
                    workspace_path: workspace,
                    target: ace_protocol::ChatTarget::from_mode(provider.clone(), None),
                    methodology,
                    verify_command: verify_command.clone(),
                    infinite,
                    max_iterations: if infinite { None } else { Some(5) },
                    iteration_timeout_minutes: None,
                    breaker_threshold: 3,
                    context_hygiene_pct: 65,
                    adversarial_review: true,
                    cooldown_secs: 6,
                    isolate_worktree: true,
                };
                let lp = self
                    .loops
                    .start_loop(Uuid::new_v4(), cfg, on_upd, on_log, on_mem);
                affected_loop_id = Some(lp.id);
                let mode = if infinite {
                    "perpetual never-stop"
                } else {
                    "bounded"
                };
                let reply = format!(
                    "Launched a {} {:?} loop using {}. Fresh context hygiene and adversarial review are active.",
                    mode, methodology, provider
                );
                (reply, "loop_started".into(), PrismState::Looping)
            }
            ConductorIntent::SpawnAgent { provider, prompt } => {
                let (on_log, on_upd, on_watch) = self.agent_callbacks();
                let session = self.agents.spawn(
                    SpawnAgentRequest {
                        name: None,
                        provider: provider.clone(),
                        mode: None,
                        workspace_path: workspace,
                        prompt,
                        isolate_worktree: true,
                        stall_timeout_secs: 90,
                        auto_recover: true,
                    },
                    None,
                    on_log,
                    on_upd,
                    on_watch,
                );
                affected_agent_id = Some(session.id);
                let reply = format!(
                    "Dispatched {} in an isolated worktree as {}. I will watch the run and narrate completion.",
                    provider, session.name
                );
                (reply, "agent_spawned".into(), PrismState::Speaking)
            }
        };

        let _ = self.events.send(ServerEvent::VoiceTranscript {
            role: "ace".into(),
            text: spoken_reply.clone(),
            finalized: true,
        });

        // Optional local Qwen3-TTS / Kokoro WAV synthesis when endpoint is configured
        let audio_wav_base64 = self
            .voice
            .synthesize_speech(&spoken_reply)
            .await
            .map(|out| encode_base64(&out.wav_bytes));

        self.set_prism_state(next_prism, [0.55; 16], 0.45);

        VoiceCommandResponse {
            spoken_reply,
            action_taken,
            prism_state: next_prism,
            affected_agent_id,
            affected_loop_id,
            audio_wav_base64,
        }
    }

    /// Synthesizes arbitrary chat/reply text through the configured local TTS server
    /// (Qwen3-TTS / Kokoro / OpenAI-compatible `/v1/audio/speech`), returning base64 WAV.
    pub async fn synthesize_speech_base64(&self, text: &str) -> (Option<String>, Option<String>) {
        let trimmed: String = text.trim().chars().take(2400).collect();
        if trimmed.is_empty() {
            return (None, None);
        }
        match self.voice.synthesize_speech(&trimmed).await {
            Some(out) => (Some(encode_base64(&out.wav_bytes)), Some(out.engine_used)),
            None => (None, None),
        }
    }
}

/// Tiny zero-dependency base64 encoder to avoid extra crate bloat.
fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn model_cache_deduplicates_inflight_hits_ttl_and_clears() {
        let cache = ModelCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());

        let c1 = Arc::clone(&calls);
        let s1 = Arc::clone(&started);
        let g1 = Arc::clone(&gate);
        let fut1 = cache.get_or_load("antigravity", || async move {
            c1.fetch_add(1, Ordering::SeqCst);
            s1.notify_one();
            g1.notified().await;
            ace_agents::chat::ModelCatalog {
                models: vec!["gemini-pro".into()],
                ..Default::default()
            }
        });

        let c2 = Arc::clone(&calls);
        let s2 = Arc::clone(&started);
        let g2 = Arc::clone(&gate);
        let fut2 = async {
            s2.notified().await;
            let waiter = cache.get_or_load("antigravity", || async move {
                c2.fetch_add(1, Ordering::SeqCst);
                ace_agents::chat::ModelCatalog {
                    models: vec!["should-not-run".into()],
                    ..Default::default()
                }
            });
            tokio::pin!(waiter);
            // Poll waiter once so it subscribes to inflight before releasing fut1.
            let _ = tokio::time::timeout(Duration::from_millis(10), &mut waiter).await;
            g2.notify_one();
            waiter.await
        };

        let (r1, r2) = tokio::join!(fut1, fut2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(r1.models, vec!["gemini-pro"]);
        assert_eq!(r2.models, vec!["gemini-pro"]);

        // Subsequent call hits warm cache without calling loader.
        let r3 = cache
            .get_or_load("antigravity", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                ace_agents::chat::ModelCatalog::default()
            })
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(r3.models, vec!["gemini-pro"]);

        // Clear invalidates cache cleanly.
        cache.clear();
        let r4 = cache
            .get_or_load("antigravity", || async {
                calls.fetch_add(1, Ordering::SeqCst);
                ace_agents::chat::ModelCatalog {
                    models: vec!["gemini-next".into()],
                    ..Default::default()
                }
            })
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(r4.models, vec!["gemini-next"]);
    }
}
