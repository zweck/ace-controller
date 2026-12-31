use crate::dsp::{AudioFrameMetrics, VoiceActivityDetector};
use crate::lifecycle::ModelLifecycle;
use crate::tts::{OpenAiCompatTts, SynthesisOutput, TtsBackend, TtsRequest};
use ace_protocol::{HardwareProfile, VoiceConfig};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

const DEFAULT_VOICE: &str = "bf_emma";
// Qwen CustomVoice has no native English female speaker. Only select it explicitly.
const QWEN_VOICE: &str = "Serena";
const QWEN_SPEAKERS: &[&str] = &[
    QWEN_VOICE, "Vivian", "Ryan", "Aiden", "Sohee", "Ono_Anna", "Dylan", "Eric", "Uncle_Fu",
];

fn default_voice(config: &VoiceConfig) -> &'static str {
    if config.tts_endpoint.is_some() && config.tts_engine.to_ascii_lowercase().contains("qwen") {
        QWEN_VOICE
    } else {
        DEFAULT_VOICE
    }
}

/// A locally discovered OpenAI-compatible TTS server (`/v1/audio/speech`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredTts {
    pub endpoint: String,
    pub label: String,
    pub model: String,
    pub default_voice: String,
    pub kind: String,
}

/// Do not silently switch to a different language or send an incompatible
/// speaker ID if only the other engine is installed.
pub fn preferred_tts<'a>(servers: &'a [DiscoveredTts], voice: &str) -> Option<&'a DiscoveredTts> {
    let kind = if QWEN_SPEAKERS
        .iter()
        .any(|id| id.eq_ignore_ascii_case(voice))
    {
        "qwen3-tts"
    } else {
        "kokoro"
    };
    servers.iter().find(|tts| tts.kind == kind)
}

/// Cross-platform voice-to-voice runtime managing VAD, STT/TTS backends,
/// barge-in interrupts, idle weight eviction, persistence, and local TTS discovery.
pub struct VoiceEngine {
    pub stt: crate::stt::HostStt,
    config: Mutex<VoiceConfig>,
    vad: Mutex<VoiceActivityDetector>,
    lifecycle: Arc<ModelLifecycle>,
    tts_backend: Mutex<Option<Arc<dyn TtsBackend>>>,
    config_path: Option<PathBuf>,
    user_configured: Mutex<bool>,
}

fn clamp_tts_speed(speed: f32) -> f32 {
    if !speed.is_finite() || speed <= 0.0 {
        1.04
    } else {
        speed.clamp(0.5, 2.0)
    }
}

fn normalize_endpoint(ep: Option<String>) -> Option<String> {
    ep.map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

fn build_tts_backend(cfg: &VoiceConfig) -> Option<Arc<dyn TtsBackend>> {
    let ep = normalize_endpoint(cfg.tts_endpoint.clone())?;
    let key = std::env::var("ACE_TTS_API_KEY")
        .or_else(|_| std::env::var("OPENAI_API_KEY"))
        .ok();
    Some(Arc::new(OpenAiCompatTts::new(
        ep,
        cfg.tts_engine.clone(),
        key,
        cfg.backend,
    )) as Arc<dyn TtsBackend>)
}

fn save_voice_config(path: &Path, cfg: &VoiceConfig) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(bytes) = serde_json::to_vec_pretty(cfg) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if let Err(err) = std::fs::write(&tmp, &bytes) {
        warn!("Failed to write voice config {}: {err}", tmp.display());
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        warn!("Failed to commit voice config {}: {err}", path.display());
        let _ = std::fs::remove_file(&tmp);
    }
}

impl VoiceEngine {
    pub fn from_hardware(hw: &HardwareProfile) -> Self {
        Self::from_hardware_with_path(hw, None)
    }

    pub fn from_hardware_with_path(hw: &HardwareProfile, config_path: Option<PathBuf>) -> Self {
        let mut user_configured = false;
        let mut config = VoiceConfig {
            stt_engine: hw.recommended_stt.clone(),
            tts_engine: "kokoro".into(),
            tts_voice: String::new(),
            tts_endpoint: None,
            tts_speed: 1.04,
            backend: hw.selected_backend,
            vad_sensitivity: 0.72,
            barge_in_enabled: true,
            idle_evict_secs: hw.idle_evict_secs,
            hands_free_mode: true,
        };

        if let Some(ref path) = config_path
            && let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(mut saved) = serde_json::from_str::<VoiceConfig>(&raw)
        {
            saved.tts_endpoint = normalize_endpoint(saved.tts_endpoint);
            saved.tts_speed = clamp_tts_speed(saved.tts_speed);
            saved.backend = hw.selected_backend;
            config = saved;
            user_configured = true;
        }

        if let Ok(ep) = std::env::var("ACE_TTS_ENDPOINT")
            && let Some(clean) = normalize_endpoint(Some(ep))
        {
            config.tts_endpoint = Some(clean);
            user_configured = true;
        }
        if let Ok(model) = std::env::var("ACE_TTS_MODEL")
            && !model.trim().is_empty()
        {
            config.tts_engine = model.trim().to_string();
        }
        if let Ok(voice) = std::env::var("ACE_TTS_VOICE")
            && !voice.trim().is_empty()
        {
            config.tts_voice = voice.trim().to_string();
        }
        if config.tts_voice.trim().is_empty() {
            config.tts_voice = default_voice(&config).into();
        }

        let tts_backend = build_tts_backend(&config);
        let vad_sens = config.vad_sensitivity;
        let evict_secs = config.idle_evict_secs;

        Self {
            stt: crate::stt::HostStt::new(evict_secs),
            config: Mutex::new(config),
            vad: Mutex::new(VoiceActivityDetector::new(16_000, vad_sens)),
            lifecycle: Arc::new(ModelLifecycle::new(evict_secs)),
            tts_backend: Mutex::new(tts_backend),
            config_path,
            user_configured: Mutex::new(user_configured),
        }
    }

    pub fn config(&self) -> VoiceConfig {
        self.config.lock().clone()
    }

    pub fn update_config(&self, mut next: VoiceConfig) {
        next.tts_endpoint = normalize_endpoint(next.tts_endpoint);
        if next.tts_voice.trim().is_empty() {
            next.tts_voice = default_voice(&next).into();
        }
        next.tts_speed = clamp_tts_speed(next.tts_speed);
        self.vad.lock().set_sensitivity(next.vad_sensitivity);
        let new_backend = build_tts_backend(&next);
        *self.tts_backend.lock() = new_backend;
        *self.config.lock() = next.clone();
        *self.user_configured.lock() = true;
        if let Some(ref path) = self.config_path {
            save_voice_config(path, &next);
        }
    }

    /// Prefer Emma on Kokoro, otherwise leave playback to the device.
    /// Other discovered engines remain available from Settings.
    pub async fn auto_discover_if_unset(&self) -> Option<DiscoveredTts> {
        if std::env::var_os("ACE_NO_VOICE_DISCOVERY").is_some() {
            return None;
        }
        {
            if *self.user_configured.lock() || self.config.lock().tts_endpoint.is_some() {
                return None;
            }
        }
        let servers = discover_local_tts().await;
        let mut cfg = self.config.lock();
        if *self.user_configured.lock() || cfg.tts_endpoint.is_some() {
            return None;
        }
        let mut found = preferred_tts(&servers, &cfg.tts_voice)?.clone();
        cfg.tts_endpoint = Some(found.endpoint.clone());
        cfg.tts_engine = found.model.clone();
        found.default_voice = cfg.tts_voice.clone();
        let backend = build_tts_backend(&cfg);
        drop(cfg);
        *self.tts_backend.lock() = backend;
        info!(
            "Auto-discovered local TTS server: {} ({}, voice {})",
            found.label, found.endpoint, found.default_voice
        );
        Some(found)
    }

    /// Applies a discovered server and persists it to `voice.json`.
    pub fn apply_discovered(&self, found: &DiscoveredTts) -> VoiceConfig {
        let mut next = self.config();
        next.tts_endpoint = Some(found.endpoint.clone());
        next.tts_engine = found.model.clone();
        next.tts_voice = found.default_voice.clone();
        self.update_config(next.clone());
        next
    }

    pub fn models_loaded(&self) -> bool {
        self.lifecycle.is_loaded() || self.stt.loaded()
    }

    pub fn evict_if_idle(&self) -> bool {
        let evicted = self.lifecycle.evict_if_idle() | self.stt.evict_if_idle();
        if evicted {
            info!("Evicted idle voice weights to reclaim RAM/VRAM");
        }
        evicted
    }

    pub fn analyze_uplink_pcm16(&self, pcm_bytes: &[u8]) -> AudioFrameMetrics {
        self.lifecycle.touch();
        self.vad.lock().analyze_pcm16_le(pcm_bytes)
    }

    /// Attempts local/configured Qwen3-TTS or Kokoro synthesis.
    /// Returns `None` if no daemon-side endpoint is configured yet so the client
    /// can smoothly fall back to on-device neural speech without delaying voice-to-voice.
    pub async fn synthesize_speech(&self, text: &str) -> Option<SynthesisOutput> {
        let backend = self.tts_backend.lock().clone()?;
        let (voice, speed) = {
            let cfg = self.config.lock();
            (cfg.tts_voice.clone(), clamp_tts_speed(cfg.tts_speed))
        };
        self.lifecycle.mark_loaded(backend.name().to_string());

        match backend
            .synthesize(&TtsRequest {
                text: text.to_string(),
                voice,
                speed,
            })
            .await
        {
            Ok(out) => Some(out),
            Err(err) => {
                warn!(
                    "TTS backend synthesis failed ({}), falling back to client speech",
                    err
                );
                None
            }
        }
    }

    /// Returns selectable speaker names for the active TTS engine (querying `/v1/audio/voices`
    /// when supported, or returning built-in Qwen3-TTS CustomVoice speakers).
    pub async fn available_voices(&self) -> Vec<String> {
        let cfg = self.config();
        let mut out: Vec<String> = Vec::new();
        if let Some(ep) = normalize_endpoint(cfg.tts_endpoint.clone())
            && let Ok(client) = reqwest::Client::builder()
                .timeout(Duration::from_millis(450))
                .no_proxy()
                .build()
            && let Ok(resp) = client.get(format!("{ep}/v1/audio/voices")).send().await
            && resp.status().is_success()
            && let Ok(val) = resp.json::<serde_json::Value>().await
            && let Some(arr) = val.get("voices").and_then(|v| v.as_array())
        {
            for item in arr {
                let id = item
                    .as_str()
                    .or_else(|| item.get("id").and_then(|v| v.as_str()))
                    .or_else(|| item.get("name").and_then(|v| v.as_str()));
                if let Some(id) = id.map(str::trim).filter(|s| !s.is_empty())
                    && !out.iter().any(|x| x.eq_ignore_ascii_case(id))
                {
                    out.push(id.to_string());
                }
            }
        }
        if out.is_empty() && cfg.tts_engine.to_ascii_lowercase().contains("qwen") {
            out.extend(QWEN_SPEAKERS.iter().copied().map(String::from));
        } else if out.is_empty() && cfg.tts_engine.to_ascii_lowercase().contains("kokoro") {
            out.extend(
                [
                    DEFAULT_VOICE,
                    "bf_alice",
                    "bf_isabella",
                    "bf_lily",
                    "af_heart",
                ]
                .map(String::from),
            );
        }
        if !cfg.tts_voice.trim().is_empty()
            && !out
                .iter()
                .any(|x| x.eq_ignore_ascii_case(cfg.tts_voice.trim()))
        {
            out.insert(0, cfg.tts_voice.trim().to_string());
        }
        out.truncate(80);
        out
    }
}

#[derive(Deserialize)]
struct ModelsList {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

async fn probe_candidate(
    client: &reqwest::Client,
    endpoint: &str,
    fallback_label: &str,
    fallback_voice: &str,
) -> Option<DiscoveredTts> {
    let models_url = format!("{endpoint}/v1/models");
    if let Ok(resp) = client.get(&models_url).send().await
        && resp.status().is_success()
        && let Ok(list) = resp.json::<ModelsList>().await
        && let Some(first) = list.data.into_iter().next()
    {
        let lower = first.id.to_ascii_lowercase();
        let is_qwen = lower.contains("qwen");
        let is_kokoro = lower.contains("kokoro");
        let is_tts = is_qwen
            || is_kokoro
            || lower.contains("tts")
            || lower.contains("speech")
            || lower.contains("piper")
            || lower.contains("orpheus");
        if is_tts {
            let (kind, label, default_voice) = if is_qwen {
                ("qwen3-tts", fallback_label, QWEN_VOICE)
            } else if is_kokoro {
                ("kokoro", "Kokoro-82M (local)", DEFAULT_VOICE)
            } else {
                ("openai-compat", fallback_label, fallback_voice)
            };
            return Some(DiscoveredTts {
                endpoint: endpoint.to_string(),
                label: label.to_string(),
                model: first.id,
                default_voice: default_voice.to_string(),
                kind: kind.to_string(),
            });
        }
    }

    let voices_url = format!("{endpoint}/v1/audio/voices");
    if let Ok(resp) = client.get(&voices_url).send().await
        && resp.status().is_success()
    {
        return Some(DiscoveredTts {
            endpoint: endpoint.to_string(),
            label: fallback_label.to_string(),
            model: "tts-1".to_string(),
            default_voice: fallback_voice.to_string(),
            kind: "openai-compat".to_string(),
        });
    }
    None
}

/// Discovers running local OpenAI-compatible TTS servers on loopback only
/// (Qwen3-TTS gateway :8881, Qwen3-TTS engine :8882, Kokoro-82M :8880).
pub async fn discover_local_tts() -> Vec<DiscoveredTts> {
    if std::env::var_os("ACE_NO_VOICE_DISCOVERY").is_some() {
        return Vec::new();
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_millis(400))
        .no_proxy()
        .build()
    else {
        return Vec::new();
    };
    let (p8881, p8882, p8880) = tokio::join!(
        probe_candidate(
            &client,
            "http://127.0.0.1:8881",
            "Qwen3-TTS (local gateway)",
            QWEN_VOICE
        ),
        probe_candidate(
            &client,
            "http://127.0.0.1:8882",
            "Qwen3-TTS (local engine)",
            QWEN_VOICE
        ),
        probe_candidate(
            &client,
            "http://127.0.0.1:8880",
            "Kokoro-82M (local)",
            DEFAULT_VOICE
        ),
    );
    let mut found: Vec<_> = [p8880, p8881, p8882].into_iter().flatten().collect();
    found.sort_by_key(|tts| tts.kind != "kokoro");
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_protocol::{ComputeBackend, MemoryTier};

    fn test_hw() -> HardwareProfile {
        HardwareProfile {
            os: "linux".into(),
            arch: "x86_64".into(),
            cpu_cores: 8,
            simd_features: vec![],
            total_ram_mb: 16384,
            available_ram_mb: 8192,
            memory_tier: MemoryTier::Balanced,
            gpus: vec![],
            selected_backend: ComputeBackend::Cpu,
            available_backends: vec![ComputeBackend::Cpu],
            recommended_tts: "qwen3-tts-0.6b".into(),
            recommended_stt: "whisper".into(),
            idle_evict_secs: 180,
        }
    }

    #[test]
    fn fresh_install_prefers_emma_and_keeps_qwen_opt_in() {
        let engine = VoiceEngine::from_hardware(&test_hw());
        let mut cfg = engine.config();
        assert_eq!(cfg.tts_engine, "kokoro");
        assert_eq!(cfg.tts_voice, "bf_emma");
        let server = |kind: &str, voice: &str| DiscoveredTts {
            kind: kind.into(),
            model: kind.into(),
            default_voice: voice.into(),
            endpoint: "http://127.0.0.1:8881".into(),
            label: kind.into(),
        };
        let servers = [
            server("qwen3-tts", QWEN_VOICE),
            server("kokoro", DEFAULT_VOICE),
        ];
        assert_eq!(preferred_tts(&servers, &cfg.tts_voice), Some(&servers[1]));
        assert!(preferred_tts(&servers[..1], &cfg.tts_voice).is_none());
        assert_eq!(preferred_tts(&servers, "Ryan"), Some(&servers[0]));
        cfg.tts_voice = " ".into();
        engine.update_config(cfg);
        assert_eq!(engine.config().tts_voice, DEFAULT_VOICE);
        assert_eq!(engine.apply_discovered(&servers[0]).tts_voice, QWEN_VOICE);
    }

    #[test]
    fn persists_voice_config_and_respects_blank_disable() {
        let dir = std::env::temp_dir().join(format!("ace-voice-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("voice.json");

        let engine = VoiceEngine::from_hardware_with_path(&test_hw(), Some(path.clone()));
        let mut cfg = engine.config();
        cfg.tts_endpoint = Some("http://127.0.0.1:8881/".into());
        cfg.tts_engine = "qwen3-tts".into();
        cfg.tts_voice = "Serena".into();
        engine.update_config(cfg);

        // Reload from disk: endpoint normalized and persisted
        let reloaded = VoiceEngine::from_hardware_with_path(&test_hw(), Some(path.clone()));
        assert_eq!(reloaded.config().tts_voice, "Serena");
        assert_eq!(
            reloaded.config().tts_endpoint.as_deref(),
            Some("http://127.0.0.1:8881")
        );
        assert!(*reloaded.user_configured.lock());

        // Explicitly clearing endpoint persists None and marks user_configured
        let mut cleared = reloaded.config();
        cleared.tts_endpoint = None;
        reloaded.update_config(cleared);

        let after_clear = VoiceEngine::from_hardware_with_path(&test_hw(), Some(path));
        assert_eq!(after_clear.config().tts_endpoint, None);
        assert!(*after_clear.user_configured.lock());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
