//! Provider-agnostic subagent target catalog, permission-capped target
//! resolution, and orchestrator marker-line target directive parsing.
use crate::{
    catalog,
    chats::{installed, limits::LimitKey},
    state::AppState,
};
use ace_agents::chat as cli;
use ace_protocol::{AgentProviderKind, ChatOptions, ChatTarget};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_MODELS_PER_AGENT: usize = 8;
const MAX_PROFILES_IN_PROMPT: usize = 12;

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TargetChoice {
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub provider: Option<AgentProviderKind>,
    #[serde(default)]
    pub launcher: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

impl TargetChoice {
    pub fn is_empty(&self) -> bool {
        self.profile.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.provider.is_none()
            && self.launcher.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.model.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.effort.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.mode.as_deref().is_none_or(|s| s.trim().is_empty())
    }
}

#[derive(Clone)]
pub(crate) struct ResolvedTarget {
    pub target: ChatTarget,
    pub launcher: Option<cli::Launcher>,
}

pub(crate) fn describe_target(target: &ChatTarget) -> String {
    let mut out = if let Some(ref launcher) = target.options.launcher {
        if target.provider == AgentProviderKind::Custom {
            format!("@{launcher}")
        } else {
            format!("{}@{launcher}", target.provider)
        }
    } else {
        target.provider.to_string()
    };
    if let Some(ref model) = target.model {
        out.push('/');
        out.push_str(model);
    }
    let mut meta = Vec::new();
    if let Some(ref effort) = target.options.effort {
        meta.push(effort.as_str());
    }
    if let Some(ref mode) = target.options.mode {
        meta.push(mode.as_str());
    }
    if !meta.is_empty() {
        out.push_str(" (");
        out.push_str(&meta.join(", "));
        out.push(')');
    }
    out
}

/// Resolve a model-provided `TargetChoice` against currently installed and
/// enabled catalog entries, enforcing the chat's permission ceiling.
pub(crate) fn resolve_target_choice(
    s: &AppState,
    baseline: &ChatTarget,
    baseline_launcher: Option<&cli::Launcher>,
    choice: &TargetChoice,
) -> Result<ResolvedTarget> {
    let max_tier = cli::permission_tier(baseline, baseline_launcher);
    let profile_name = choice
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let chosen_launcher = choice
        .launcher
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let chosen_model = choice
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let chosen_effort = choice
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    let explicit_mode = choice
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());

    let mut from_profile = false;
    let mut candidate = if let Some(name) = profile_name {
        let profiles = s
            .store
            .profiles()
            .context("Could not load saved profiles")?;
        let profile = profiles
            .iter()
            .find(|p| p.name == name)
            .or_else(|| {
                let mut matches = profiles
                    .iter()
                    .filter(|p| p.name.eq_ignore_ascii_case(name));
                let first = matches.next()?;
                matches.next().is_none().then_some(first)
            })
            .ok_or_else(|| anyhow::anyhow!("Unknown saved profile: {name}"))?;
        if let Some(ref p) = choice.provider {
            ensure!(
                *p == profile.target.provider,
                "Profile {name} uses provider {}, not {p}",
                profile.target.provider
            );
        }
        if let Some(l) = chosen_launcher {
            ensure!(
                profile.target.options.launcher.as_deref() == Some(l),
                "Profile {name} does not use launcher {l}"
            );
        }
        from_profile = true;
        profile.target.clone()
    } else if let Some(l_id) = chosen_launcher {
        let launcher_provider = s
            .launchers
            .lock()
            .get(l_id)
            .map(|l| l.provider.clone())
            .ok_or_else(|| anyhow::anyhow!("Unknown launcher: {l_id}"))?;
        if let Some(ref p) = choice.provider {
            ensure!(
                *p == launcher_provider,
                "Launcher {l_id} belongs to provider {launcher_provider}, not {p}"
            );
        }
        if baseline.provider == launcher_provider
            && baseline.options.launcher.as_deref() == Some(l_id)
        {
            baseline.clone()
        } else {
            ChatTarget {
                provider: launcher_provider,
                model: None,
                options: ChatOptions {
                    launcher: Some(l_id.to_owned()),
                    ..Default::default()
                },
            }
        }
    } else if let Some(ref provider) = choice.provider {
        if *provider == baseline.provider && baseline.options.launcher.is_none() {
            baseline.clone()
        } else {
            ChatTarget {
                provider: provider.clone(),
                model: None,
                options: ChatOptions::default(),
            }
        }
    } else {
        baseline.clone()
    };

    if let Some(model) = chosen_model {
        candidate.model = Some(model.to_owned());
    }
    if let Some(effort) = chosen_effort {
        candidate.options.effort = Some(effort.to_owned());
    }
    if let Some(mode) = explicit_mode {
        candidate.options.mode = Some(mode.to_owned());
    }

    let resolved_launcher = candidate
        .options
        .launcher
        .as_ref()
        .and_then(|id| s.launchers.lock().get(id).cloned());
    if resolved_launcher
        .as_ref()
        .is_some_and(|l| l.browser_sandbox)
    {
        bail!("Browser sandbox launcher cannot be selected dynamically");
    }

    if max_tier <= cli::PermissionTier::ReadOnly {
        candidate.options.swarm = false;
    }

    if explicit_mode.is_some() {
        ensure!(
            cli::target_within_tier(&candidate, resolved_launcher.as_ref(), max_tier),
            "Subagent target cannot exceed the chat's permission mode"
        );
    } else if from_profile {
        candidate = cli::clamp_target_mode(&candidate, resolved_launcher.as_ref(), max_tier)
            .ok_or_else(|| {
                anyhow::anyhow!("Saved profile cannot run within the chat's permission mode")
            })?;
    } else if candidate.provider == baseline.provider
        && candidate.options.launcher == baseline.options.launcher
    {
        // Keep the baseline's exact mode when only changing model or effort.
        candidate.options.mode = baseline.options.mode.clone();
    } else {
        let mode =
            cli::best_mode_for_tier(&candidate.provider, resolved_launcher.as_ref(), max_tier)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Selected provider cannot run within the chat's permission mode"
                    )
                })?;
        candidate.options.mode = mode;
    }

    let launcher = installed(s, &candidate).map_err(|(_, err)| {
        anyhow::anyhow!(
            "{}",
            err.0["error"]
                .as_str()
                .unwrap_or("Selected subagent provider is unavailable")
        )
    })?;
    ensure!(
        cli::target_within_tier(&candidate, launcher.as_ref(), max_tier),
        "Subagent target cannot exceed the chat's permission mode"
    );
    Ok(ResolvedTarget {
        target: candidate,
        launcher,
    })
}

fn static_builtin_models(kind: &AgentProviderKind) -> &'static [&'static str] {
    match kind {
        AgentProviderKind::ClaudeCode => &["sonnet", "opus", "haiku", "fable"],
        AgentProviderKind::GeminiCli => &["auto", "pro", "flash", "flash-lite"],
        _ => &[],
    }
}

struct CatalogEntry {
    provider: AgentProviderKind,
    launcher: Option<String>,
    label: String,
    models: Vec<String>,
    efforts: Vec<String>,
    default_mode: Option<String>,
}

fn eligible_catalog_entries(s: &AppState, max_tier: cli::PermissionTier) -> Vec<CatalogEntry> {
    let disabled = s.store.disabled_providers().unwrap_or_default();
    let mut entries = Vec::new();

    let providers = s.providers.lock().clone();
    for p in providers {
        if !p.installed
            || matches!(
                p.kind,
                AgentProviderKind::Shell | AgentProviderKind::Conductor | AgentProviderKind::Custom
            )
        {
            continue;
        }
        let pid = catalog::provider_id(&p.kind, None);
        if disabled.contains(&pid) {
            continue;
        }
        let Some(default_mode) = cli::best_mode_for_tier(&p.kind, None, max_tier) else {
            continue;
        };
        let models = s
            .model_cache
            .peek(&pid)
            .map(|c| {
                c.models
                    .iter()
                    .take(MAX_MODELS_PER_AGENT)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| {
                static_builtin_models(&p.kind)
                    .iter()
                    .take(MAX_MODELS_PER_AGENT)
                    .map(|m| (*m).to_owned())
                    .collect()
            });
        let efforts = cli::choices(&p.kind)
            .1
            .iter()
            .map(|e| (*e).to_owned())
            .collect();
        entries.push(CatalogEntry {
            provider: p.kind,
            launcher: None,
            label: p.display_name,
            models,
            efforts,
            default_mode,
        });
    }

    let launchers = s.launchers.lock().clone();
    for (id, l) in launchers {
        if l.browser_sandbox
            || matches!(
                l.provider,
                AgentProviderKind::Shell | AgentProviderKind::Conductor
            )
        {
            continue;
        }
        let pid = catalog::provider_id(&l.provider, Some(&id));
        if disabled.contains(&pid) || ace_agents::providers::which_binary(&l.command[0]).is_none() {
            continue;
        }
        let Some(default_mode) = cli::best_mode_for_tier(&l.provider, Some(&l), max_tier) else {
            continue;
        };
        let models = if l.provider == AgentProviderKind::Custom {
            l.models
                .iter()
                .take(MAX_MODELS_PER_AGENT)
                .cloned()
                .collect()
        } else {
            s.model_cache
                .peek(&pid)
                .map(|c| {
                    c.models
                        .iter()
                        .take(MAX_MODELS_PER_AGENT)
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| {
                    static_builtin_models(&l.provider)
                        .iter()
                        .take(MAX_MODELS_PER_AGENT)
                        .map(|m| (*m).to_owned())
                        .collect()
                })
        };
        let efforts = if l.provider == AgentProviderKind::Custom {
            l.efforts.clone()
        } else {
            cli::choices(&l.provider)
                .1
                .iter()
                .map(|e| (*e).to_owned())
                .collect()
        };
        entries.push(CatalogEntry {
            provider: l.provider,
            launcher: Some(id),
            label: l.label,
            models,
            efforts,
            default_mode,
        });
    }
    entries
}

/// True when there is at least one installed, enabled, permission-compatible,
/// non-cooled-down target distinct from `failed_target`.
pub(crate) fn has_alternate_target(
    s: &AppState,
    baseline: &ChatTarget,
    baseline_launcher: Option<&cli::Launcher>,
    failed_target: &ChatTarget,
) -> bool {
    let max_tier = cli::permission_tier(baseline, baseline_launcher);
    let failed_key = LimitKey::from_target(failed_target);
    let active_cooldowns: std::collections::HashSet<LimitKey> = s
        .target_limits
        .active_snapshots()
        .into_iter()
        .map(|c| LimitKey {
            provider: c.provider,
            launcher: c.launcher,
            model: c.model,
        })
        .collect();

    for entry in eligible_catalog_entries(s, max_tier) {
        if entry.models.is_empty() {
            let key = LimitKey {
                provider: entry.provider,
                launcher: entry.launcher,
                model: None,
            };
            if key != failed_key && !active_cooldowns.contains(&key) {
                return true;
            }
        } else {
            // Check both default (None) when provider/launcher differs, and each listed model.
            let base_key = LimitKey {
                provider: entry.provider.clone(),
                launcher: entry.launcher.clone(),
                model: None,
            };
            if (entry.provider != failed_key.provider || entry.launcher != failed_key.launcher)
                && !active_cooldowns.contains(&base_key)
            {
                return true;
            }
            for model in entry.models {
                let key = LimitKey {
                    provider: entry.provider.clone(),
                    launcher: entry.launcher.clone(),
                    model: Some(model),
                };
                if key != failed_key && !active_cooldowns.contains(&key) {
                    return true;
                }
            }
        }
    }

    if let Ok(profiles) = s.store.profiles() {
        for p in profiles {
            if let Ok(resolved) = resolve_target_choice(
                s,
                baseline,
                baseline_launcher,
                &TargetChoice {
                    profile: Some(p.name),
                    ..Default::default()
                },
            ) {
                let key = LimitKey::from_target(&resolved.target);
                if key != failed_key && !active_cooldowns.contains(&key) {
                    return true;
                }
            }
        }
    }

    false
}

/// Build a compact prompt data block describing enabled, installed,
/// permission-compatible targets, saved profiles, and active cooldowns.
pub(crate) fn available_targets_hint(
    s: &AppState,
    baseline: &ChatTarget,
    baseline_launcher: Option<&cli::Launcher>,
) -> Option<String> {
    let max_tier = cli::permission_tier(baseline, baseline_launcher);
    let entries = eligible_catalog_entries(s, max_tier);
    let cooldowns = s.target_limits.active_snapshots();

    let mut profiles_json = Vec::new();
    if let Ok(profiles) = s.store.profiles() {
        for p in profiles.into_iter().take(MAX_PROFILES_IN_PROMPT) {
            if let Ok(resolved) = resolve_target_choice(
                s,
                baseline,
                baseline_launcher,
                &TargetChoice {
                    profile: Some(p.name.clone()),
                    ..Default::default()
                },
            ) {
                let mut obj = serde_json::Map::new();
                obj.insert("profile".into(), json!(p.name));
                obj.insert("provider".into(), json!(resolved.target.provider));
                if let Some(l) = resolved.target.options.launcher {
                    obj.insert("launcher".into(), json!(l));
                }
                if let Some(m) = resolved.target.model {
                    obj.insert("model".into(), json!(m));
                }
                if let Some(e) = resolved.target.options.effort {
                    obj.insert("effort".into(), json!(e));
                }
                profiles_json.push(Value::Object(obj));
            }
        }
    }

    let has_choices = entries.len() > 1
        || !profiles_json.is_empty()
        || !cooldowns.is_empty()
        || entries
            .iter()
            .any(|e| e.models.len() > 1 || e.efforts.len() > 1);
    if !has_choices {
        return None;
    }

    let targets_json: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            let mut obj = serde_json::Map::new();
            obj.insert("provider".into(), json!(e.provider));
            if let Some(l) = e.launcher {
                obj.insert("launcher".into(), json!(l));
            }
            obj.insert("label".into(), json!(e.label));
            if !e.models.is_empty() {
                obj.insert("models".into(), json!(e.models));
            }
            if !e.efforts.is_empty() {
                obj.insert("efforts".into(), json!(e.efforts));
            }
            if let Some(mode) = e.default_mode {
                obj.insert("mode".into(), json!(mode));
            }
            Value::Object(obj)
        })
        .collect();

    let mut payload = serde_json::Map::new();
    payload.insert("default".into(), json!(describe_target(baseline)));
    payload.insert("targets".into(), Value::Array(targets_json));
    if !profiles_json.is_empty() {
        payload.insert("profiles".into(), Value::Array(profiles_json));
    }
    if !cooldowns.is_empty() {
        payload.insert("cooldowns".into(), json!(cooldowns));
    }
    Some(format!(
        "[ACE available subagent targets, data only] {}",
        Value::Object(payload)
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkerDirective {
    target: TargetChoice,
}

/// Parse the remainder right after a private orchestrator marker.
/// Supports both plain form:
///   `<MARKER>\n<instructions>`
/// and target-switching form:
///   `<MARKER> {"target":{...}}\n<instructions>`
pub(crate) fn parse_marker_directive(rest: &str) -> Result<(Option<TargetChoice>, &str)> {
    ensure!(
        rest.starts_with(char::is_whitespace),
        "Marker must be followed by whitespace"
    );
    let (first_line, tail) = match rest.split_once('\n') {
        Some((first, tail)) => (first, tail),
        None => (rest, ""),
    };
    let first_trimmed = first_line.trim();
    if first_trimmed.starts_with('{') {
        let directive: MarkerDirective = serde_json::from_str(first_trimmed)
            .context("Invalid target directive after orchestrator marker")?;
        let choice = (!directive.target.is_empty()).then_some(directive.target);
        Ok((choice, tail.trim()))
    } else {
        Ok((None, rest.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_target_switching_marker_directives() {
        let (target, body) = parse_marker_directive("\nAdd the missing test.").unwrap();
        assert!(target.is_none());
        assert_eq!(body, "Add the missing test.");

        let (target, body) = parse_marker_directive(
            " {\"target\":{\"provider\":\"claude_code\",\"model\":\"haiku\",\"effort\":\"low\"}}\nContinue with the parser fix.",
        )
        .unwrap();
        let choice = target.unwrap();
        assert_eq!(choice.provider, Some(AgentProviderKind::ClaudeCode));
        assert_eq!(choice.model.as_deref(), Some("haiku"));
        assert_eq!(choice.effort.as_deref(), Some("low"));
        assert_eq!(body, "Continue with the parser fix.");

        // Reject malformed or unknown-field JSON directives.
        assert!(parse_marker_directive(" {\"bad\":1}\nContinue").is_err());
        assert!(parse_marker_directive(" {not json\nContinue").is_err());
        assert!(parse_marker_directive("immediate").is_err());
    }

    #[test]
    fn target_resolution_enforces_catalog_toggles_profiles_and_permission_caps() {
        use ace_protocol::{AgentProfile, ProviderDiagnostic};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("ace-targets-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let state =
            AppState::initialize(&dir.join("test.db"), 0, dir.display().to_string(), None).unwrap();

        // Replace host-discovered providers with a deterministic synthetic catalog.
        *state.providers.lock() = vec![
            ProviderDiagnostic {
                kind: AgentProviderKind::Codex,
                display_name: "Codex".into(),
                binary: "codex".into(),
                installed: true,
                resolved_path: Some("/bin/true".into()),
                version: Some("mock".into()),
            },
            ProviderDiagnostic {
                kind: AgentProviderKind::ClaudeCode,
                display_name: "Claude Code".into(),
                binary: "claude".into(),
                installed: true,
                resolved_path: Some("/bin/true".into()),
                version: Some("mock".into()),
            },
            ProviderDiagnostic {
                kind: AgentProviderKind::Hermes,
                display_name: "Hermes".into(),
                binary: "hermes".into(),
                installed: true,
                resolved_path: Some("/bin/true".into()),
                version: Some("mock".into()),
            },
            ProviderDiagnostic {
                kind: AgentProviderKind::GeminiCli,
                display_name: "Gemini".into(),
                binary: "gemini".into(),
                installed: false,
                resolved_path: None,
                version: None,
            },
        ];

        // Add custom launchers: one with modes, one unrestricted, one disabled, one browser sandbox.
        let with_modes: cli::Launcher = serde_json::from_value(json!({
            "provider": "custom",
            "label": "Sandboxed Custom",
            "command": ["/bin/sh", "-c", "true"],
            "mode_flag": "--mode",
            "modes": ["read-only", "workspace-write", "full-access"],
            "model_flag": "--model",
            "models": ["mini", "pro"]
        }))
        .unwrap();
        let unrestricted: cli::Launcher = serde_json::from_value(json!({
            "provider": "custom",
            "label": "Unrestricted Custom",
            "command": ["/bin/sh", "-c", "true"]
        }))
        .unwrap();
        let disabled_l: cli::Launcher = serde_json::from_value(json!({
            "provider": "custom",
            "label": "Disabled Custom",
            "command": ["/bin/sh", "-c", "true"]
        }))
        .unwrap();
        let sandbox_l: cli::Launcher = serde_json::from_value(json!({
            "provider": "custom",
            "label": "Browser Sandbox",
            "command": ["/bin/true"],
            "browser_sandbox": true
        }))
        .unwrap();
        {
            let mut launchers = state.launchers.lock();
            launchers.insert("boxed".into(), with_modes);
            launchers.insert("unrestricted".into(), unrestricted);
            launchers.insert("off".into(), disabled_l);
            launchers.insert("sandbox".into(), sandbox_l);
        }
        state.store.set_provider_enabled("@off", false).unwrap();

        // Save a high-privilege ClaudeCode profile.
        state
            .store
            .save_profile(&AgentProfile {
                name: "Fast Haiku".into(),
                target: ChatTarget {
                    provider: AgentProviderKind::ClaudeCode,
                    model: Some("haiku".into()),
                    options: ChatOptions {
                        mode: Some("bypassPermissions".into()),
                        effort: Some("low".into()),
                        ..Default::default()
                    },
                },
                is_default: false,
            })
            .unwrap();

        // 1. Read-only Codex baseline caps everything to ReadOnly.
        let ro_codex = ChatTarget::from_mode(AgentProviderKind::Codex, Some("read-only".into()));
        let hint = available_targets_hint(&state, &ro_codex, None).unwrap();
        assert!(hint.contains("\"claude_code\""));
        assert!(hint.contains("\"boxed\""));
        assert!(hint.contains("\"Fast Haiku\""));
        // Hermes (no read-only mode), Gemini (uninstalled), @off (disabled), @unrestricted (no read-only mode), and @sandbox must be excluded!
        for forbidden in [
            "\"hermes\"",
            "\"gemini_cli\"",
            "\"off\"",
            "\"unrestricted\"",
            "\"sandbox\"",
        ] {
            assert!(
                !hint.contains(forbidden),
                "unexpected {forbidden} in {hint}"
            );
        }

        // Switching to ClaudeCode omitting mode auto-selects read-only "plan".
        let claude_ro = resolve_target_choice(
            &state,
            &ro_codex,
            None,
            &TargetChoice {
                provider: Some(AgentProviderKind::ClaudeCode),
                model: Some("haiku".into()),
                effort: Some("low".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(claude_ro.target.options.mode.as_deref(), Some("plan"));

        // Explicit mode escalation is rejected.
        assert!(
            resolve_target_choice(
                &state,
                &ro_codex,
                None,
                &TargetChoice {
                    provider: Some(AgentProviderKind::ClaudeCode),
                    mode: Some("bypassPermissions".into()),
                    ..Default::default()
                },
            )
            .is_err()
        );
        // Saved profile with bypassPermissions is safely clamped down to "plan".
        let clamped_profile = resolve_target_choice(
            &state,
            &ro_codex,
            None,
            &TargetChoice {
                profile: Some("Fast Haiku".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(clamped_profile.target.options.mode.as_deref(), Some("plan"));
        assert_eq!(clamped_profile.target.model.as_deref(), Some("haiku"));

        // Custom launcher with modes caps to read-only when mode omitted, rejects full-access.
        let boxed_ro = resolve_target_choice(
            &state,
            &ro_codex,
            None,
            &TargetChoice {
                launcher: Some("boxed".into()),
                model: Some("mini".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(boxed_ro.target.options.mode.as_deref(), Some("read-only"));
        assert!(
            resolve_target_choice(
                &state,
                &ro_codex,
                None,
                &TargetChoice {
                    launcher: Some("boxed".into()),
                    mode: Some("full-access".into()),
                    ..Default::default()
                },
            )
            .is_err()
        );
        // Hermes, disabled @off, uninstalled Gemini, unrestricted custom, and browser sandbox are rejected under ReadOnly.
        for choice in [
            TargetChoice {
                provider: Some(AgentProviderKind::Hermes),
                ..Default::default()
            },
            TargetChoice {
                provider: Some(AgentProviderKind::GeminiCli),
                ..Default::default()
            },
            TargetChoice {
                launcher: Some("off".into()),
                ..Default::default()
            },
            TargetChoice {
                launcher: Some("unrestricted".into()),
                ..Default::default()
            },
            TargetChoice {
                launcher: Some("sandbox".into()),
                ..Default::default()
            },
        ] {
            assert!(
                resolve_target_choice(&state, &ro_codex, None, &choice).is_err(),
                "expected rejection for {choice:?}"
            );
        }

        // 2. Same provider + launcher with only model/effort override preserves exact baseline mode.
        let ws_codex =
            ChatTarget::from_mode(AgentProviderKind::Codex, Some("workspace-write".into()));
        let same_prov = resolve_target_choice(
            &state,
            &ws_codex,
            None,
            &TargetChoice {
                model: Some("gpt-5.4-mini".into()),
                effort: Some("low".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            same_prov.target.options.mode.as_deref(),
            Some("workspace-write")
        );
        assert_eq!(same_prov.target.model.as_deref(), Some("gpt-5.4-mini"));
        assert_eq!(same_prov.target.options.effort.as_deref(), Some("low"));

        // 3. Cooldowns appear in hint and drive has_alternate_target.
        state.target_limits.record_with_duration(
            &ro_codex,
            crate::chats::limits::LimitKind::RateLimit,
            "429 rate limit",
            Duration::from_secs(60),
        );
        let hint_cool = available_targets_hint(&state, &ro_codex, None).unwrap();
        assert!(hint_cool.contains("\"cooldowns\""));
        assert!(has_alternate_target(&state, &ro_codex, None, &ro_codex));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
