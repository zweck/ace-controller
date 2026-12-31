use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Hardware compute accelerator detected on the daemon host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeBackend {
    Cuda,
    Metal,
    Vulkan,
    Cpu,
}

impl std::fmt::Display for ComputeBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ComputeBackend::Cuda => write!(f, "CUDA"),
            ComputeBackend::Metal => write!(f, "Metal"),
            ComputeBackend::Vulkan => write!(f, "Vulkan"),
            ComputeBackend::Cpu => write!(f, "CPU"),
        }
    }
}

/// Adaptive memory policy selected based on available RAM/VRAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryTier {
    /// Strict budget (< 600 MB peak with models loaded, CPU quantized models).
    Eco,
    /// Mid-range GPU/Unified memory (4–12 GB VRAM/RAM, 0.6B models + idle unload).
    Balanced,
    /// High-VRAM GPU or 32GB+ Unified Memory (1.7B Qwen3-TTS + turbo STT + fast KV cache).
    Performance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuDevice {
    pub name: String,
    pub backend: ComputeBackend,
    pub vram_mb: Option<u64>,
    pub driver: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub os: String,
    pub arch: String,
    pub cpu_cores: usize,
    pub simd_features: Vec<String>,
    pub total_ram_mb: u64,
    pub available_ram_mb: u64,
    pub gpus: Vec<GpuDevice>,
    pub selected_backend: ComputeBackend,
    pub available_backends: Vec<ComputeBackend>,
    pub memory_tier: MemoryTier,
    pub recommended_tts: String,
    pub recommended_stt: String,
    pub idle_evict_secs: u64,
}

/// One live provider or verification command. Never include command lines or titles.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Workload {
    Chat {
        chat_id: Uuid,
        message_id: i64,
        task_id: Option<Uuid>,
    },
    Loop {
        loop_id: Uuid,
    },
    Agent {
        agent_id: Uuid,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkloadMemory {
    #[serde(flatten)]
    pub workload: Workload,
    pub waiting: bool,
    pub current_bytes: Option<u64>,
    pub swap_bytes: Option<u64>,
    pub limit_bytes: Option<u64>,
}

/// Real-time daemon memory and resource telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceTelemetry {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<WorkloadMemory>,
    pub rss_bytes: u64,
    pub rss_mb: f64,
    pub ring_bytes_used: usize,
    pub ring_bytes_cap: usize,
    pub active_agents: usize,
    pub active_loops: usize,
    pub voice_models_loaded: bool,
    pub uptime_secs: u64,
    pub timestamp: DateTime<Utc>,
}

/// Visual + acoustic state of the signature Prism UI totem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrismState {
    Idle,
    Listening,
    Thinking,
    Speaking,
    Looping,
    NeedsApproval,
    Error,
}

/// Supported external & internal agent provider kinds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentProviderKind {
    ClaudeCode,
    Codex,
    OpenCode,
    GeminiCli,
    Aider,
    Hermes,
    Pi,
    Grok,
    Antigravity,
    Copilot,
    Muse,
    Custom,
    Conductor,
    Shell,
}

impl std::fmt::Display for AgentProviderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentProviderKind::ClaudeCode => write!(f, "claude"),
            AgentProviderKind::Codex => write!(f, "codex"),
            AgentProviderKind::OpenCode => write!(f, "opencode"),
            AgentProviderKind::GeminiCli => write!(f, "gemini"),
            AgentProviderKind::Aider => write!(f, "aider"),
            AgentProviderKind::Hermes => write!(f, "hermes"),
            AgentProviderKind::Pi => write!(f, "pi"),
            AgentProviderKind::Grok => write!(f, "grok"),
            AgentProviderKind::Antigravity => write!(f, "agy"),
            AgentProviderKind::Copilot => write!(f, "copilot"),
            AgentProviderKind::Custom => write!(f, "custom"),
            AgentProviderKind::Muse => write!(f, "muse"),
            AgentProviderKind::Conductor => write!(f, "conductor"),
            AgentProviderKind::Shell => write!(f, "shell"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDiagnostic {
    pub kind: AgentProviderKind,
    pub display_name: String,
    pub binary: String,
    pub installed: bool,
    pub resolved_path: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Queued,
    Running,
    Stalled,
    WaitingApproval,
    Paused,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: Uuid,
    pub name: String,
    pub provider: AgentProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub status: AgentStatus,
    pub workspace_path: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub prompt: String,
    pub loop_id: Option<Uuid>,
    pub context_pressure_pct: u8,
    pub stall_timeout_secs: u64,
    pub auto_recover: bool,
    pub last_activity_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnAgentRequest {
    pub name: Option<String>,
    pub provider: AgentProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub workspace_path: String,
    pub prompt: String,
    pub isolate_worktree: bool,
    /// Seconds of zero stdout/stderr before ACE flags the agent as stalled & intervenes.
    #[serde(default = "default_stall_timeout_secs")]
    pub stall_timeout_secs: u64,
    /// Automatically kill & escalate stalled processes instead of letting them hang forever.
    #[serde(default = "default_true")]
    pub auto_recover: bool,
}

fn default_stall_timeout_secs() -> u64 {
    90
}

fn default_true() -> bool {
    true
}

/// First-class opinionated agent methodologies baked into ACE.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MethodologyPreset {
    /// Fresh context each iteration + deterministic verify gate until goal passes.
    RalphPerpetual,
    /// Structured Plan -> Execute -> Verify -> Adversarial Review pipeline.
    PlanExecuteReview,
    /// Parallel isolated worktrees + Critic/Advisor synthesis.
    CouncilSwarm,
    /// Continuous overnight bug-hunt / test-coverage / refactor loop.
    OvernightCaretaker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopStatus {
    Running,
    Paused,
    WaitingApproval,
    Completed,
    TrippedBreaker,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopStage {
    Plan,
    Execute,
    Verify,
    AdversarialReview,
    ContextHandoff,
    DistillMemory,
}

pub const MAX_ITERATION_TIMEOUT_MINUTES: u16 = 120;

// Validate both chat and standalone configuration at the wire boundary, including
// direct launches which do not go through the saved configuration editor.
fn iteration_timeout_minutes<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u16>, D::Error> {
    let value = Option::<u16>::deserialize(deserializer)?;
    if value.is_some_and(|n| !(1..=MAX_ITERATION_TIMEOUT_MINUTES).contains(&n)) {
        return Err(serde::de::Error::custom(format!(
            "Iteration timeout must be between 1 and {MAX_ITERATION_TIMEOUT_MINUTES} minutes"
        )));
    }
    Ok(value)
}

/// A paused run can change its deadline without replacing its launch settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetLoopTimeoutRequest {
    #[serde(deserialize_with = "iteration_timeout_minutes")]
    pub iteration_timeout_minutes: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerpetualLoopConfig {
    pub name: String,
    pub goal: String,
    pub workspace_path: String,
    #[serde(flatten)]
    pub target: ChatTarget,
    pub methodology: MethodologyPreset,
    /// Shell command used as deterministic exit oracle (e.g. `cargo test`).
    pub verify_command: Option<String>,
    /// Never stop on its own unless circuit breaker trips or user stops it.
    pub infinite: bool,
    /// Optional cap on iterations when `infinite == false`.
    pub max_iterations: Option<u32>,
    /// Execution time per iteration. Omit to keep the provider default.
    #[serde(
        default,
        deserialize_with = "iteration_timeout_minutes",
        skip_serializing_if = "Option::is_none"
    )]
    pub iteration_timeout_minutes: Option<u16>,
    /// Consecutive identical failures before tripping circuit breaker.
    pub breaker_threshold: u32,
    /// Context pressure percentage at which fresh-session handoff triggers.
    pub context_hygiene_pct: u8,
    /// Require adversarial review pass before completing.
    pub adversarial_review: bool,
    /// Pause between iterations in seconds.
    pub cooldown_secs: u64,
    /// Isolate work inside a dedicated git worktree.
    pub isolate_worktree: bool,
}

/// A reusable configuration, independent of any runs made from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedLoopConfig {
    pub id: Uuid,
    pub revision: u32,
    pub config: PerpetualLoopConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerpetualLoop {
    pub id: Uuid,
    pub config: PerpetualLoopConfig,
    pub status: LoopStatus,
    pub stage: LoopStage,
    pub iteration: u32,
    pub consecutive_failures: u32,
    pub last_summary: Option<String>,
    pub handoff_digest: Option<String>,
    pub active_agent_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopIterationRecord {
    pub id: i64,
    pub loop_id: Uuid,
    pub iteration: u32,
    pub stage: LoopStage,
    pub passed: bool,
    pub summary: String,
    pub duration_ms: u64,
    pub created_at: DateTime<Utc>,
}

/// Compounding memory entry distilled from loop runs & reviews.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: Uuid,
    pub workspace_path: String,
    pub category: String,
    pub title: String,
    pub lesson: String,
    pub source_loop_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

fn default_tts_speed() -> f32 {
    1.04
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceConfig {
    pub stt_engine: String,
    pub tts_engine: String,
    pub tts_voice: String,
    pub tts_endpoint: Option<String>,
    #[serde(default = "default_tts_speed")]
    pub tts_speed: f32,
    pub backend: ComputeBackend,
    pub vad_sensitivity: f32,
    pub barge_in_enabled: bool,
    pub idle_evict_secs: u64,
    pub hands_free_mode: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceCommandRequest {
    pub transcript: String,
    pub workspace_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceCommandResponse {
    pub spoken_reply: String,
    pub action_taken: String,
    pub prism_state: PrismState,
    pub affected_agent_id: Option<Uuid>,
    pub affected_loop_id: Option<Uuid>,
    pub audio_wav_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingInfo {
    pub pair_url: String,
    pub token: String,
    pub lan_urls: Vec<String>,
    pub tailscale_url: Option<String>,
    pub qr_svg: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub source: String,
    pub level: String,
    pub message: String,
    pub timestamp: DateTime<Utc>,
}

/// Real-time events fanned out over `/ws` to all connected phones, tablets & desktops.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Hello {
        version: String,
        hardware: HardwareProfile,
        voice: VoiceConfig,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        transport_controls: bool,
    },
    Prism {
        state: PrismState,
        /// 16-band normalized acoustic spectrum (0.0..=1.0) driving the vertical louvers.
        spectrum: [f32; 16],
        rms: f32,
    },
    Telemetry(ResourceTelemetry),
    AgentUpdated(AgentSession),
    ChatCatalogChanged,
    ChatWorkspaceUnread {
        workspace_id: i64,
        unread_chats: u32,
    },
    ChatSchedulesChanged,
    ChatPermissionsChanged {
        requested: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        chat_id: Option<Uuid>,
    },
    VoiceConfigUpdated {
        voice: VoiceConfig,
    },
    ChatUpdated(Chat),
    /// Transient speech for the client that initiated a hands-free task.
    ChatVoicePlan {
        chat_id: Uuid,
        request_id: Uuid,
        message_id: i64,
        text: String,
    },
    ChatDelta {
        chat_id: Uuid,
        message_id: i64,
        offset: usize,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<TaskProgress>,
    },
    ChatActivity {
        chat_id: Uuid,
        message_id: i64,
        activity: TaskActivity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<TaskProgress>,
    },
    ChatSummary {
        chat_id: Uuid,
        message_id: i64,
        summary: String,
    },
    ChatAdjustment {
        chat_id: Uuid,
        message_id: i64,
        adjustment: AdjustmentStatus,
    },
    ChatFinished {
        chat_id: Uuid,
        message_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<Uuid>,
        status: ReplyStatus,
        #[serde(default)]
        is_check: bool,
        #[serde(default)]
        turn_done: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        needs_input: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        requires_approval: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure_verdict: Option<FailureVerdict>,
    },
    /// Heads-up push notification fired ~5 minutes before Assumed Intent auto-proceeds.
    ChatAssumedIntentReminder {
        chat_id: Uuid,
        message_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        summary: String,
        minutes_left: u16,
        proceed_at: DateTime<Utc>,
    },
    /// A running subagent requested approval that the orchestrator escalated to the user.
    ChatSubagentApprovalRequested {
        id: Uuid,
        chat_id: Uuid,
        task_id: Uuid,
        message_id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_title: Option<String>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// Host-visible status update whenever a HITL handoff becomes active or ends.
    /// Never carries session tokens, keystrokes, or screen pixels.
    HandoffStateChanged {
        active: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<HandoffKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        claimed_by: Option<String>,
    },

    LoopConfigsChanged,
    LoopUpdated(PerpetualLoop),
    MemoryAdded(MemoryEntry),
    Log(LogEntry),
    VoiceTranscript {
        role: String,
        text: String,
        finalized: bool,
    },
    ApprovalRequested {
        id: Uuid,
        title: String,
        detail: String,
        agent_id: Option<Uuid>,
        loop_id: Option<Uuid>,
    },
    /// Proactive spoken alert emitted by ACE's Active Watchdog (stalls, recoveries, completions).
    ProactiveAlert {
        severity: String,
        title: String,
        spoken_message: String,
        agent_id: Option<Uuid>,
        loop_id: Option<Uuid>,
    },
    TerminalUpdated(TerminalSession),
    TerminalOutput {
        id: Uuid,
        seq: u64,
        data: String,
    },
    TerminalClosed {
        id: Uuid,
        exit_code: Option<i32>,
    },
    TerminalRemoved {
        id: Uuid,
    },
}

/// Messages sent from phone/tablet/desktop clients over `/ws`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientEvent {
    Ping,
    VoiceTranscript {
        text: String,
        workspace_path: Option<String>,
    },
    VoiceBargeIn,
    SetPrismState {
        state: PrismState,
    },
    ApproveAction {
        id: Uuid,
        approved: bool,
    },
}

/// The target for the next turn. Each saved message snapshots its own target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTarget {
    pub provider: AgentProviderKind,
    pub model: Option<String>,
    #[serde(flatten)]
    pub options: ChatOptions,
}

impl ChatTarget {
    pub fn from_mode(provider: AgentProviderKind, mode: Option<String>) -> Self {
        Self {
            provider,
            model: None,
            options: ChatOptions {
                mode,
                ..Default::default()
            },
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub swarm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    pub id: i64,
    pub path: String,
    pub root: String,
    pub name: String,
    pub branch: Option<String>,
    pub pinned: bool,
    pub archived: bool,
    pub chats: u32,
    /// Active contexts with unread results or a manual reminder, counted once each.
    #[serde(default)]
    pub unread_chats: u32,
    /// Manually archived contexts in this workspace (excluding auto-archived schedule runs).
    #[serde(default)]
    pub archived_chats: u32,
    /// An unpinned worktree created for an archived run need not occupy a sidebar row.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived_runs_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProfile {
    pub name: String,
    #[serde(flatten)]
    pub target: ChatTarget,
    #[serde(default)]
    pub is_default: bool,
}

fn default_breaker_threshold() -> u32 {
    3
}

fn default_cooldown_secs() -> u64 {
    3
}

/// Optional per-context loop configuration stored alongside each chat context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatLoopConfig {
    pub methodology: MethodologyPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_command: Option<String>,
    #[serde(default)]
    pub infinite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,
    #[serde(
        default,
        deserialize_with = "iteration_timeout_minutes",
        skip_serializing_if = "Option::is_none"
    )]
    pub iteration_timeout_minutes: Option<u16>,
    #[serde(default = "default_breaker_threshold")]
    pub breaker_threshold: u32,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default = "default_true")]
    pub adversarial_review: bool,
    #[serde(default)]
    pub isolate_worktree: bool,
    /// When true, the agent reviews the goal and asks any clarifying questions
    /// (using interactive GenUI) before the loop is launched.
    #[serde(default = "default_true")]
    pub clarify_before_run: bool,
    /// ID of the active or most-recent PerpetualLoop launched from this context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_loop_id: Option<Uuid>,
}

fn default_assumed_timeout_minutes() -> u16 {
    30
}

/// Per-context Assumed Intent setting: if the agent asks a clarifying question
/// and the user does not respond within `timeout_minutes`, ACE automatically
/// continues with the agent's recommended option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssumedIntentConfig {
    pub enabled: bool,
    #[serde(default = "default_assumed_timeout_minutes")]
    pub timeout_minutes: u16,
}

impl Default for AssumedIntentConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_minutes: default_assumed_timeout_minutes(),
        }
    }
}

/// A routine recommendation or an action explicitly approved for one delayed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingClarification {
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approved: bool,
    pub recommended_answer: String,
    pub summary: String,
    pub proceed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatAttention {
    NeedsInput,
    Error,
    Unread,
}

/// Summary of a message currently waiting for user input in a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInput {
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_approval: bool,
    /// True when newer user turns exist after this prompt, so it may be superseded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
}

/// Interactive human-in-the-loop handoff backend kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffKind {
    Screen,
    Browser,
}

/// A live approval request from a currently running subagent that the
/// orchestrator could not safely answer on its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentApproval {
    pub id: Uuid,
    /// Only an authenticated viewer can return this task's isolated demo tab.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browser_handoff: bool,
    /// Built-in cross-platform HITL handoff kind (`screen` or `browser`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_kind: Option<HandoffKind>,
    pub chat_id: Uuid,
    pub task_id: Uuid,
    pub message_id: i64,
    pub title: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

impl SubagentApproval {
    /// True when this pending card is an interactive HITL handoff that cannot
    /// be auto-approved or decided via ordinary approve/deny RPC.
    pub fn is_handoff(&self) -> bool {
        self.browser_handoff || self.handoff_kind.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chat {
    pub id: Uuid,
    pub title: String,
    #[serde(flatten)]
    pub target: ChatTarget,
    /// Optional model/provider target used for delegated subagents in this chat.
    /// When `None`, subagents inherit `self.target` (the orchestrator model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_target: Option<ChatTarget>,
    pub workspace_path: String,
    pub worktree_path: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// Oldest active pass for clients that only know about one reply.
    pub active_message: Option<i64>,
    #[serde(default)]
    pub active_messages: Vec<i64>,
    /// Running delegated tasks, including completion checks, excluding main replies.
    #[serde(default)]
    pub active_subagents: usize,
    #[serde(default)]
    pub active_from: Option<i64>,
    pub completion_check: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_config: Option<ChatLoopConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumed_intent: Option<AssumedIntentConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_clarification: Option<PendingClarification>,
    /// Open messages in this chat that still have a `needs_input` attention marker.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_inputs: Vec<PendingInput>,
    /// Live approval requests from currently running subagents in this chat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_approvals: Vec<SubagentApproval>,
    /// Highest priority outstanding reply, shared by clients of this host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<ChatAttention>,
    /// Includes unread results hidden behind a higher-priority notification.
    #[serde(default)]
    pub unread: bool,
    /// Only an explicit visit that saw this marker may acknowledge it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_marker: Option<Uuid>,
    /// Hidden from the active workspace context list while keeping full transcript and files.
    #[serde(default)]
    pub archived: bool,
    /// Latest message ID in this context for zero-cost local cache validation.
    #[serde(default)]
    pub last_message_id: Option<i64>,
}

impl Chat {
    /// Effective target for delegated subagents (inherits orchestrator `target` when unset).
    pub fn effective_subagent_target(&self) -> &ChatTarget {
        self.subagent_target.as_ref().unwrap_or(&self.target)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplyStatus {
    Adjusted,
    /// A follow-up waiting for the currently running task to finish.
    Queued,
    /// A queued follow-up that never ran. Do not include it in agent history.
    Skipped,
    Running,
    Completed,
    Stopped,
    Failed,
    Interrupted,
}

/// Outcome of an ACE post-failure verification pass (`role = "check"`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureVerdict {
    /// ACE is inspecting whether the reported failure was genuine or a false negative.
    Checking,
    /// The reported failure was a false negative; the requested work already succeeded.
    FalseNegative,
    /// The failure looked transient or partial; ACE prompted the agent to continue or retry.
    Retrying,
    /// ACE confirmed a legitimate failure (or exhausted bounded retries); user action needed.
    ConfirmedFailure,
}

/// Delivery of an adjustment, independent of whether the work succeeded.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdjustmentStatus {
    Queued,
    Accepted,
    Restarting,
}

/// Live status is category-only. Never include arguments, paths or tool output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskAction {
    ConsultParent,
    WaitApproval,
    ReadFiles,
    SearchFiles,
    Command,
    EditFiles,
    SearchWeb,
    GenerateImage,
    ViewImage,
    Thinking,
    Tool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TaskActivity {
    pub action: TaskAction,
    pub finished: bool,
    pub at: DateTime<Utc>,
}

/// A public step in a single subagent reply. Tool result text is fetched
/// separately when expanded. Provider item IDs stay on the host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStep {
    /// Browser string offsets place this step between public response fragments.
    #[serde(default)]
    pub text_offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_range: Option<[usize; 2]>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_output: bool,
    #[serde(flatten)]
    pub activity: TaskActivity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub failed: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct TaskProgress {
    pub revision: u64,
    pub omitted: usize,
    pub steps: Vec<TaskStep>,
    /// Boundaries between consecutive complete provider messages, in UTF-16 units.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub responses: Vec<usize>,
}

/// One row per delegated goal. The latest pass can be a review or a continuation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextTask {
    pub chat_id: Uuid,
    pub task_id: Uuid,
    pub goal: String,
    pub goal_message_id: i64,
    pub id: i64,
    pub role: String,
    pub status: ReplyStatus,
    pub created_at: DateTime<Utc>,
    #[serde(flatten)]
    pub target: ChatTarget,
    pub needs_input: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_verdict: Option<FailureVerdict>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: i64,
    pub chat_id: Uuid,
    pub role: String,
    #[serde(flatten)]
    pub target: ChatTarget,
    pub text: String,
    pub status: ReplyStatus,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    /// The host is still waiting for an answer to this specific message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_input: bool,
    /// This card has already been used for a one-time countdown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_approval: bool,
    /// Last tool event for a live reply, supplied on reconnect and never persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<TaskActivity>,
    /// Live receipt for this reply only. Restored from the run on reconnect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjustment: Option<AdjustmentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TaskProgress>,
    /// Public provider summary, kept separate from the answer and future prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_summary: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub request_id: Uuid,
    /// The exact part of a multi-task request assigned to this worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_scope: Option<String>,
    /// Stable across the task's answer, completion check and explicit follow-ups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dictated: bool,
    /// Outcome recorded when ACE checked a reported agent failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_verdict: Option<FailureVerdict>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalKind {
    Shell,
    Reauth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatus {
    Running,
    Exited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalSession {
    pub id: Uuid,
    pub title: String,
    pub workspace_id: Option<i64>,
    pub workspace_path: String,
    pub kind: TerminalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<AgentProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<String>,
    pub status: TerminalStatus,
    pub exit_code: Option<i32>,
    pub cols: u16,
    pub rows: u16,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairedDevice {
    pub id: Uuid,
    pub label: String,
    pub created_at: String,
}
