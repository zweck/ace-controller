use ace_protocol::{AgentProviderKind, MethodologyPreset};

/// Structured intent extracted by the Voice Conductor for instant sub-second dispatch.
#[derive(Debug, Clone)]
pub enum ConductorIntent {
    StatusBriefing,
    HardwareReport,
    StopAll,
    PauseLoops,
    ResumeLoops,
    RememberLesson {
        title: String,
        lesson: String,
    },
    StartLoop {
        goal: String,
        provider: AgentProviderKind,
        methodology: MethodologyPreset,
        infinite: bool,
        verify_command: Option<String>,
    },
    SpawnAgent {
        provider: AgentProviderKind,
        prompt: String,
    },
}

/// Opinionated, zero-latency Voice Conductor parser.
/// Immediately turns spoken commands into deterministic control-plane actions
/// so voice-to-voice interaction feels instant even before calling an external LLM.
pub fn parse_voice_intent(transcript: &str) -> ConductorIntent {
    let raw = transcript.trim();
    let lower = raw.to_ascii_lowercase();

    if lower.contains("stop all")
        || lower.contains("kill all")
        || lower.contains("abort everything")
        || lower == "stop"
    {
        return ConductorIntent::StopAll;
    }

    if lower.contains("pause") && (lower.contains("loop") || lower.contains("all")) {
        return ConductorIntent::PauseLoops;
    }

    if lower.contains("resume") && (lower.contains("loop") || lower.contains("all")) {
        return ConductorIntent::ResumeLoops;
    }

    if lower.contains("hardware")
        || lower.contains("gpu")
        || lower.contains("cuda")
        || lower.contains("metal")
        || lower.contains("vulkan")
        || lower.contains("memory usage")
        || lower.contains("rss")
    {
        return ConductorIntent::HardwareReport;
    }

    if lower.starts_with("remember") || lower.starts_with("note that") {
        let cleaned = raw
            .trim_start_matches(|c: char| !c.is_whitespace())
            .trim()
            .trim_start_matches("that")
            .trim();
        let title: String = cleaned.chars().take(48).collect();
        return ConductorIntent::RememberLesson {
            title: if title.is_empty() {
                "Voice insight".into()
            } else {
                title
            },
            lesson: cleaned.to_string(),
        };
    }

    if lower.contains("status")
        || lower.contains("what is running")
        || lower.contains("what's running")
        || lower.contains("how are my agents")
        || lower.contains("briefing")
        || lower.contains("report")
    {
        return ConductorIntent::StatusBriefing;
    }

    let provider = detect_provider(&lower);

    if lower.contains("loop")
        || lower.contains("ralph")
        || lower.contains("never stop")
        || lower.contains("forever")
        || lower.contains("overnight")
        || lower.contains("council")
        || lower.contains("swarm")
    {
        let methodology = if lower.contains("council") || lower.contains("swarm") {
            MethodologyPreset::CouncilSwarm
        } else if lower.contains("overnight") || lower.contains("caretaker") {
            MethodologyPreset::OvernightCaretaker
        } else if lower.contains("review") || lower.contains("plan") {
            MethodologyPreset::PlanExecuteReview
        } else {
            MethodologyPreset::RalphPerpetual
        };

        let infinite = lower.contains("forever")
            || lower.contains("never stop")
            || lower.contains("overnight")
            || lower.contains("perpetual")
            || lower.contains("ralph");

        let verify_command = if lower.contains("cargo test") {
            Some("cargo test".into())
        } else if lower.contains("npm test") {
            Some("npm test".into())
        } else if lower.contains("pytest") {
            Some("pytest".into())
        } else {
            None
        };

        return ConductorIntent::StartLoop {
            goal: raw.to_string(),
            provider,
            methodology,
            infinite,
            verify_command,
        };
    }

    ConductorIntent::SpawnAgent {
        provider,
        prompt: raw.to_string(),
    }
}

fn detect_provider(lower: &str) -> AgentProviderKind {
    if lower.contains("codex") {
        AgentProviderKind::Codex
    } else if lower.contains("opencode") || lower.contains("open code") {
        AgentProviderKind::OpenCode
    } else if lower.contains("gemini") {
        AgentProviderKind::GeminiCli
    } else if lower.contains("aider") {
        AgentProviderKind::Aider
    } else if lower.contains("shell") || lower.contains("bash") || lower.contains("command") {
        AgentProviderKind::Shell
    } else {
        AgentProviderKind::ClaudeCode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ralph_loop_voice_command() {
        match parse_voice_intent("Start a Ralph loop with codex to make cargo test pass forever") {
            ConductorIntent::StartLoop {
                provider,
                methodology,
                infinite,
                verify_command,
                ..
            } => {
                assert_eq!(provider, AgentProviderKind::Codex);
                assert_eq!(methodology, MethodologyPreset::RalphPerpetual);
                assert!(infinite);
                assert_eq!(verify_command.as_deref(), Some("cargo test"));
            }
            other => panic!("unexpected intent: {:?}", other),
        }
    }
}
