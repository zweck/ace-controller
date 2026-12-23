//! Host-defined command prefixes. Only capabilities and labels leave the host.
use ace_protocol::{AgentProviderKind as Kind, ChatTarget};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launcher {
    pub provider: Kind,
    pub label: String,
    pub command: Vec<String>,
    /// A dedicated offline practice worker. Never run it as a normal CLI.
    #[serde(default)]
    pub browser_sandbox: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub model_flag: Option<String>,
    pub prompt_flag: Option<String>,
    pub mode_flag: Option<String>,
    pub effort_flag: Option<String>,
    #[serde(default)]
    pub modes: Vec<String>,
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default)]
    pub swarm_args: Vec<String>,
}
pub type Launchers = BTreeMap<String, Launcher>;

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
fn valid_flag(s: &str) -> bool {
    s.strip_prefix("--")
        .or_else(|| s.strip_prefix('-'))
        .is_some_and(valid_id)
}
pub fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 192
        && !model.starts_with('-')
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._:#@+-[]".contains(c))
}
impl Launcher {
    pub fn validate(&self, id: &str) -> Result<()> {
        if self.browser_sandbox {
            ensure!(
                cfg!(target_os = "linux")
                    && self.provider == Kind::Custom
                    && self.command.len() == 1
                    && std::path::Path::new(&self.command[0]).is_absolute()
                    && self.env.is_empty()
                    && self.swarm_args.is_empty()
                    && self.models.is_empty()
                    && self.modes.is_empty()
                    && self.efforts.is_empty()
                    && self.model_flag.is_none()
                    && self.mode_flag.is_none()
                    && self.effort_flag.is_none()
                    && self.prompt_flag.is_none(),
                "Browser sandbox requires one absolute custom worker executable without options"
            );
        }
        ensure!(
            valid_id(id),
            "Use a launcher ID of up to 64 letters, digits, underscores or hyphens"
        );
        ensure!(
            !matches!(self.provider, Kind::Shell | Kind::Conductor)
                && !self.label.trim().is_empty()
                && self.label.chars().count() <= 80
                && !self.label.chars().any(char::is_control)
                && self.command.first().is_some_and(|s| !s.trim().is_empty())
                && self
                    .command
                    .iter()
                    .chain(self.swarm_args.iter())
                    .all(|s| !s.contains('\0'))
                && self
                    .env
                    .iter()
                    .all(|(k, v)| !k.is_empty() && !k.contains(['=', '\0']) && !v.contains('\0')),
            "Check the provider, label, command and environment for {id}"
        );
        let flags = [
            &self.model_flag,
            &self.mode_flag,
            &self.effort_flag,
            &self.prompt_flag,
        ];
        if self.provider != Kind::Custom {
            ensure!(
                flags.iter().all(|f| f.is_none())
                    && self.modes.is_empty()
                    && self.efforts.is_empty()
                    && self.models.is_empty()
                    && self.swarm_args.is_empty(),
                "Use provider custom for custom flags and choices"
            );
            return Ok(());
        }
        ensure!(
            flags.into_iter().flatten().all(|f| valid_flag(f)),
            "Each custom flag must be a single option such as --model"
        );
        ensure!(
            self.efforts.is_empty() == self.effort_flag.is_none()
                && self.modes.is_empty() == self.mode_flag.is_none()
                && self
                    .modes
                    .iter()
                    .chain(self.efforts.iter())
                    .all(|s| valid_id(s) && !s.starts_with('-'))
                && (self.models.is_empty() || self.model_flag.is_some())
                && self.models.iter().all(|s| valid_model(s)),
            "Provide mode_flag with modes, effort_flag with efforts, and model_flag for model IDs"
        );
        ensure!(
            self.swarm_args.is_empty() || self.swarm_args.first().is_some_and(|v| valid_flag(v)),
            "swarm_args must begin with a provider option"
        );
        Ok(())
    }
}

pub fn parse_launchers(bytes: &[u8]) -> Result<Launchers> {
    let list: Launchers = serde_json::from_slice(bytes).context("Invalid providers.json")?;
    for (id, l) in &list {
        l.validate(id)?;
    }
    Ok(list)
}
pub fn launchers() -> Result<Launchers> {
    let file = ace_core::ace_home().join("providers.json");
    if !file.try_exists()? {
        return Ok(Launchers::new());
    }
    parse_launchers(&std::fs::read(&file)?)
}

/// Dedicated CLI switches are distinct from asking a provider to delegate.
pub fn swarm(kind: &Kind, launcher: Option<&Launcher>) -> Option<&'static str> {
    match kind {
        Kind::Copilot => Some("fleet"),
        Kind::ClaudeCode | Kind::OpenCode | Kind::Hermes | Kind::Codex | Kind::Grok => {
            Some("delegate")
        }
        Kind::Custom if launcher.is_some_and(|l| !l.swarm_args.is_empty()) => Some("native"),
        _ => None,
    }
}
pub fn validate_selection(t: &ChatTarget, l: Option<&Launcher>) -> Result<()> {
    ensure!(
        t.options.launcher.is_some() == l.is_some() && l.is_none_or(|l| l.provider == t.provider),
        "Launcher is unavailable"
    );
    ensure!(
        !t.options.swarm || swarm(&t.provider, l).is_some(),
        "This provider does not support Swarm"
    );
    if t.provider == Kind::Custom {
        let l = l.context("Custom providers require a registered host launcher")?;
        ensure!(
            t.options.mode.as_ref().is_none_or(|m| l.modes.contains(m)),
            "Unknown provider mode"
        );
        ensure!(
            t.options
                .effort
                .as_ref()
                .is_none_or(|e| l.efforts.contains(e)),
            "Unknown thinking level"
        );
        ensure!(
            t.model
                .as_ref()
                .is_none_or(|m| l.model_flag.is_some() && valid_model(m)),
            "This provider needs a configured model flag and a valid model ID"
        );
        return Ok(());
    }
    crate::chat::validate(t)
}
