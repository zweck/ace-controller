use ace_protocol::{AgentProviderKind, ProviderDiagnostic};
use std::process::Command;

/// Fast startup discovery: checks PATH only (< 5ms) without spawning slow Node/CLI `--version` checks.
pub fn discover_providers_fast() -> Vec<ProviderDiagnostic> {
    let specs = [
        (AgentProviderKind::ClaudeCode, "Claude Code", "claude"),
        (AgentProviderKind::Codex, "OpenAI Codex · ChatGPT", "codex"),
        (AgentProviderKind::OpenCode, "OpenCode", "opencode"),
        (AgentProviderKind::GeminiCli, "Gemini CLI", "gemini"),
        (AgentProviderKind::Aider, "Aider", "aider"),
        (AgentProviderKind::Hermes, "Hermes", "hermes"),
        (AgentProviderKind::Pi, "Pi", "pi"),
        (AgentProviderKind::Grok, "Grok", "grok"),
        (AgentProviderKind::Antigravity, "Antigravity", "agy"),
        (AgentProviderKind::Copilot, "GitHub Copilot", "copilot"),
        (AgentProviderKind::Muse, "Muse Code", "muse"),
        (AgentProviderKind::Shell, "Direct Shell Runner", "sh"),
    ];

    specs
        .into_iter()
        .map(|(kind, display_name, binary)| {
            let resolved_path = which_binary(binary);
            let installed = resolved_path.is_some();
            ProviderDiagnostic {
                kind,
                display_name: display_name.into(),
                binary: binary.into(),
                installed,
                resolved_path,
                version: if installed {
                    Some("ready".into())
                } else {
                    None
                },
            }
        })
        .collect()
}

/// Full provider discovery including `--version` probing (run asynchronously in background).
pub fn discover_providers() -> Vec<ProviderDiagnostic> {
    let mut providers = discover_providers_fast();
    for p in &mut providers {
        if p.installed {
            p.version = if p.binary == "sh" {
                Some("POSIX shell".into())
            } else {
                probe_version(&p.binary)
            };
        }
    }
    providers
}

#[cfg(unix)]
pub fn which_binary(binary: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(binary))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map(|p| p.display().to_string())
}

#[cfg(not(unix))]
pub fn which_binary(binary: &str) -> Option<String> {
    #[cfg(target_os = "windows")]
    let cmd = "where";
    #[cfg(not(target_os = "windows"))]
    let cmd = "which";

    Command::new(cmd)
        .arg(binary)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn probe_version(binary: &str) -> Option<String> {
    Command::new(binary)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

/// Maps an agent provider to its non-interactive CLI invocation arguments.
pub fn build_provider_command(
    provider: &AgentProviderKind,
    prompt: &str,
) -> Option<(String, Vec<String>)> {
    Some(match provider {
        AgentProviderKind::Custom => return None,
        AgentProviderKind::ClaudeCode => (
            "claude".into(),
            vec![
                "-p".into(),
                prompt.into(),
                "--output-format".into(),
                "text".into(),
            ],
        ),
        AgentProviderKind::Codex => ("codex".into(), vec!["exec".into(), prompt.into()]),
        AgentProviderKind::OpenCode => ("opencode".into(), vec!["run".into(), prompt.into()]),
        AgentProviderKind::GeminiCli => ("gemini".into(), vec!["-p".into(), prompt.into()]),
        AgentProviderKind::Aider => ("aider".into(), vec!["--message".into(), prompt.into()]),
        AgentProviderKind::Hermes => (
            "hermes".into(),
            vec![
                "chat".into(),
                "--oneshot".into(),
                "-Q".into(),
                "-q".into(),
                prompt.into(),
            ],
        ),
        AgentProviderKind::Grok => ("grok".into(), vec!["-p".into(), prompt.into()]),
        AgentProviderKind::Pi => (
            "pi".into(),
            vec!["--no-session".into(), "--print".into(), prompt.into()],
        ),
        AgentProviderKind::Antigravity => ("agy".into(), vec!["acp".into()]),
        AgentProviderKind::Copilot => (
            "copilot".into(),
            vec!["--silent".into(), "-p".into(), prompt.into()],
        ),
        AgentProviderKind::Muse => ("muse".into(), vec!["exec".into(), prompt.into()]),
        AgentProviderKind::Conductor | AgentProviderKind::Shell => {
            ("sh".into(), vec!["-lc".into(), prompt.into()])
        }
    })
}
