//! Provider-agnostic rate-limit, quota, and capacity failure detection plus
//! bounded in-memory per-target cooldown tracking.
use ace_protocol::{AgentProviderKind, ChatTarget};
use parking_lot::Mutex;
use serde::Serialize;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const MAX_COOLDOWN_ENTRIES: usize = 128;
const DEFAULT_RATE_LIMIT_SECS: u64 = 120;
const DEFAULT_OVERLOADED_SECS: u64 = 90;
const DEFAULT_QUOTA_SECS: u64 = 600;
const MIN_RETRY_AFTER_SECS: u64 = 15;
const MAX_RETRY_AFTER_SECS: u64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    RateLimit,
    QuotaExceeded,
    Overloaded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitKey {
    pub provider: AgentProviderKind,
    pub launcher: Option<String>,
    pub model: Option<String>,
}

impl std::hash::Hash for LimitKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.provider.to_string().hash(state);
        self.launcher.hash(state);
        self.model.hash(state);
    }
}

impl LimitKey {
    pub fn from_target(target: &ChatTarget) -> Self {
        Self {
            provider: target.provider.clone(),
            launcher: target.options.launcher.clone(),
            model: target.model.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitInfo {
    pub kind: LimitKind,
    pub cooldown: Duration,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CooldownSnapshot {
    pub provider: AgentProviderKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launcher: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub kind: LimitKind,
    pub remaining_secs: u64,
    pub reason: String,
}

struct CooldownEntry {
    kind: LimitKind,
    reason: String,
    recorded_at: Instant,
    until: Instant,
}

#[derive(Default)]
pub struct TargetLimits {
    entries: Mutex<HashMap<LimitKey, CooldownEntry>>,
}

impl TargetLimits {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune_locked(entries: &mut HashMap<LimitKey, CooldownEntry>, now: Instant) {
        entries.retain(|_, entry| entry.until > now);
    }

    pub fn record(&self, target: &ChatTarget, info: &LimitInfo) -> CooldownSnapshot {
        self.record_with_duration(target, info.kind, &info.reason, info.cooldown)
    }

    pub fn record_with_duration(
        &self,
        target: &ChatTarget,
        kind: LimitKind,
        reason: &str,
        duration: Duration,
    ) -> CooldownSnapshot {
        let now = Instant::now();
        let until = now + duration;
        let key = LimitKey::from_target(target);
        let reason = sanitize_reason(reason);
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        if !entries.contains_key(&key)
            && entries.len() >= MAX_COOLDOWN_ENTRIES
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, e)| e.recorded_at)
                .map(|(k, _)| k.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(
            key.clone(),
            CooldownEntry {
                kind,
                reason: reason.clone(),
                recorded_at: now,
                until,
            },
        );
        CooldownSnapshot {
            provider: key.provider,
            launcher: key.launcher,
            model: key.model,
            kind,
            remaining_secs: duration.as_secs().max(1),
            reason,
        }
    }

    /// Clear any active cooldown for this exact `(provider, launcher, model)` once
    /// a turn succeeds on it.
    pub fn clear(&self, target: &ChatTarget) {
        let key = LimitKey::from_target(target);
        self.entries.lock().remove(&key);
    }

    pub fn active_for(&self, target: &ChatTarget) -> Option<CooldownSnapshot> {
        let now = Instant::now();
        let key = LimitKey::from_target(target);
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        entries
            .get(&key)
            .map(|entry| snapshot_from(&key, entry, now))
    }

    pub fn active_snapshots(&self) -> Vec<CooldownSnapshot> {
        let now = Instant::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        let mut list: Vec<CooldownSnapshot> = entries
            .iter()
            .map(|(k, e)| snapshot_from(k, e, now))
            .collect();
        list.sort_by(|a, b| {
            a.provider
                .to_string()
                .cmp(&b.provider.to_string())
                .then_with(|| a.launcher.cmp(&b.launcher))
                .then_with(|| a.model.cmp(&b.model))
        });
        list
    }
}

fn snapshot_from(key: &LimitKey, entry: &CooldownEntry, now: Instant) -> CooldownSnapshot {
    let remaining_secs = entry.until.saturating_duration_since(now).as_secs().max(1);
    CooldownSnapshot {
        provider: key.provider.clone(),
        launcher: key.launcher.clone(),
        model: key.model.clone(),
        kind: entry.kind,
        remaining_secs,
        reason: entry.reason.clone(),
    }
}

fn sanitize_reason(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(180)
        .collect()
}

fn contains_http_status(lower: &str, code: u16) -> bool {
    let code_str = code.to_string();
    let prefixes = [
        format!("http {code_str}"),
        format!("http/1.1 {code_str}"),
        format!("http/2 {code_str}"),
        format!("status {code_str}"),
        format!("status: {code_str}"),
        format!("status={code_str}"),
        format!("status_code {code_str}"),
        format!("status_code: {code_str}"),
        format!("status code {code_str}"),
        format!("status code: {code_str}"),
        format!("code {code_str}"),
        format!("code: {code_str}"),
        format!("code={code_str}"),
        format!("error {code_str}"),
        format!("error: {code_str}"),
        format!("({code_str})"),
        format!("[{code_str}]"),
        format!("{code_str} too many"),
        format!("{code_str} rate"),
        format!("{code_str} resource"),
        format!("{code_str} overloaded"),
        format!("{code_str} service unavailable"),
    ];
    if prefixes.iter().any(|p| lower.contains(p)) {
        return true;
    }
    let trimmed = lower.trim_start();
    trimmed.starts_with(&format!("{code_str} ")) || trimmed.starts_with(&format!("{code_str}:"))
}

fn parse_retry_after(lower: &str) -> Option<Duration> {
    let markers = [
        "retry-after:",
        "retry-after ",
        "retry after ",
        "try again in ",
        "resets in ",
        "reset in ",
        "wait ",
    ];
    for marker in markers {
        let mut rest = lower;
        while let Some(pos) = rest.find(marker) {
            let after = rest[pos + marker.len()..].trim_start();
            let digits_end = after
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after.len());
            if digits_end > 0
                && let Ok(num) = after[..digits_end].parse::<u64>()
            {
                let unit_tail = after[digits_end..].trim_start();
                let mult = if unit_tail.starts_with("ms") || unit_tail.starts_with("millisec") {
                    let secs = num.div_ceil(1000);
                    return Some(Duration::from_secs(
                        secs.clamp(MIN_RETRY_AFTER_SECS, MAX_RETRY_AFTER_SECS),
                    ));
                } else if unit_tail.starts_with("hour") || unit_tail.starts_with('h') {
                    3600
                } else if unit_tail.starts_with("min") || unit_tail.starts_with('m') {
                    60
                } else if unit_tail.is_empty()
                    || unit_tail.starts_with("sec")
                    || unit_tail.starts_with('s')
                    || unit_tail.starts_with('.')
                    || unit_tail.starts_with(',')
                    || unit_tail.starts_with(')')
                {
                    1
                } else {
                    0
                };
                if mult > 0 {
                    let secs = num
                        .saturating_mul(mult)
                        .clamp(MIN_RETRY_AFTER_SECS, MAX_RETRY_AFTER_SECS);
                    return Some(Duration::from_secs(secs));
                }
            }
            rest = &rest[pos + marker.len()..];
        }
    }
    None
}

/// Inspect a failure error (and optionally short plain-text stdout on failure)
/// to determine whether the provider hit a rate limit, quota/usage limit, or
/// temporary capacity/overload error.
pub fn classify_limit_error(
    error: Option<&str>,
    reply_fallback: Option<&str>,
) -> Option<LimitInfo> {
    if let Some(err) = error
        && let Some(info) = classify_text(err)
    {
        return Some(info);
    }
    // Some plain-text CLIs print the provider's 429/quota error to stdout and
    // exit non-zero with empty stderr. Only inspect short failure text.
    if let Some(body) = reply_fallback
        && body.len() <= 1024
    {
        return classify_text(body);
    }
    None
}

fn classify_text(raw: &str) -> Option<LimitInfo> {
    let normalized = sanitize_reason(raw);
    if normalized.is_empty() {
        return None;
    }
    let lower = normalized.to_ascii_lowercase();

    // Exclude local ACE / auth / context-window errors that are NOT quota/rate limits.
    if lower.contains("orchestrator query limit")
        || lower.contains("recursion limit")
        || lower.contains("context length exceeded")
        || lower.contains("maximum context length")
        || lower.contains("prompt is too long")
        || lower.contains("authentication_failed")
        || lower.contains("needs a fresh login")
        || lower.contains("needs sign-in")
        || lower.contains("invalid api key")
        || lower.contains("invalid_api_key")
        || lower.contains("outside the sandbox")
    {
        return None;
    }

    let retry_after = parse_retry_after(&lower);

    const QUOTA_PATTERNS: &[&str] = &[
        "quota exceeded",
        "exceeded your current quota",
        "insufficient_quota",
        "insufficient quota",
        "out of quota",
        "quota exhausted",
        "quota limit",
        "usage limit",
        "usage cap",
        "spending limit",
        "credit balance",
        "insufficient credits",
        "out of credits",
        "credits exhausted",
        "billing limit",
        "plan limit",
        "weekly limit",
        "daily limit",
        "monthly limit",
        "5-hour limit",
        "session limit",
        "hit your limit",
        "reached your limit",
        "resource_exhausted",
        "resource exhausted",
    ];
    if QUOTA_PATTERNS.iter().any(|p| lower.contains(p)) {
        return Some(LimitInfo {
            kind: LimitKind::QuotaExceeded,
            cooldown: retry_after.unwrap_or(Duration::from_secs(DEFAULT_QUOTA_SECS)),
            reason: normalized,
        });
    }

    const RATE_PATTERNS: &[&str] = &[
        "rate limit",
        "rate_limit",
        "ratelimit",
        "rate-limit",
        "too many requests",
        "throttled",
        "throttling",
        "requests per minute",
        "tokens per minute",
        "requests per day",
        "rpm limit",
        "tpm limit",
        "retry-after",
    ];
    if RATE_PATTERNS.iter().any(|p| lower.contains(p))
        || contains_http_status(&lower, 429)
        || (lower.contains("slow down")
            && (lower.contains("request")
                || lower.contains("limit")
                || lower.contains("try again")
                || lower.contains("second")
                || lower.contains("minute")))
    {
        return Some(LimitInfo {
            kind: LimitKind::RateLimit,
            cooldown: retry_after.unwrap_or(Duration::from_secs(DEFAULT_RATE_LIMIT_SECS)),
            reason: normalized,
        });
    }

    const OVERLOADED_PATTERNS: &[&str] = &[
        "overloaded_error",
        "api is overloaded",
        "server is overloaded",
        "model is overloaded",
        "temporarily overloaded",
        "service overloaded",
        "currently overloaded",
        "over capacity",
        "at capacity",
        "capacity exceeded",
        "no capacity",
        "high demand",
    ];
    let overloaded_503 = contains_http_status(&lower, 503)
        && (lower.contains("unavailable")
            || lower.contains("overloaded")
            || lower.contains("capacity")
            || lower.contains("busy")
            || lower.contains("try again"));
    let temp_unavailable = lower.contains("temporarily unavailable")
        && (lower.contains("service")
            || lower.contains("server")
            || lower.contains("api")
            || lower.contains("model")
            || lower.contains("upstream")
            || lower.contains("provider"));
    if OVERLOADED_PATTERNS.iter().any(|p| lower.contains(p))
        || contains_http_status(&lower, 529)
        || overloaded_503
        || temp_unavailable
    {
        return Some(LimitInfo {
            kind: LimitKind::Overloaded,
            cooldown: retry_after.unwrap_or(Duration::from_secs(DEFAULT_OVERLOADED_SECS)),
            reason: normalized,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_protocol::ChatOptions;

    #[test]
    fn classifies_provider_agnostic_limit_errors_and_avoids_false_positives() {
        let cases = [
            (
                "HTTP 429 Too Many Requests: rate_limit_exceeded. Retry after 45 seconds.",
                Some((LimitKind::RateLimit, 45)),
            ),
            (
                "Agent exited (exit status: 1). Error: You exceeded your current quota, please check your plan.",
                Some((LimitKind::QuotaExceeded, DEFAULT_QUOTA_SECS)),
            ),
            (
                "RESOURCE_EXHAUSTED: Gemini API quota exhausted, try again in 5 minutes",
                Some((LimitKind::QuotaExceeded, 300)),
            ),
            (
                "Anthropic API error (529): overloaded_error — server is overloaded",
                Some((LimitKind::Overloaded, DEFAULT_OVERLOADED_SECS)),
            ),
            (
                "Error 503: Service temporarily unavailable, please try again in 2m",
                Some((LimitKind::Overloaded, 120)),
            ),
            (
                "You've hit your usage limit. Resets in 1 hour.",
                Some((LimitKind::QuotaExceeded, 3600)),
            ),
            (
                "Agent exited (exit status: 1). syntax error on line 429",
                None,
            ),
            (
                "Claude Code needs a fresh login on the host. Run claude auth login.",
                None,
            ),
            ("Invalid API key provided (401 Unauthorized)", None),
            ("Orchestrator query limit reached for this task.", None),
            (
                "Context length exceeded: maximum context length is 128000 tokens",
                None,
            ),
            ("Agent timed out after 300s of silence", None),
        ];
        for (text, expected) in cases {
            let got = classify_limit_error(Some(text), None);
            match expected {
                Some((kind, secs)) => {
                    let info = got.unwrap_or_else(|| panic!("expected limit for: {text}"));
                    assert_eq!(info.kind, kind, "{text}");
                    assert_eq!(info.cooldown.as_secs(), secs, "{text}");
                }
                None => assert!(got.is_none(), "unexpected limit for: {text} -> {got:?}"),
            }
        }
    }

    #[test]
    fn cooldowns_track_per_provider_launcher_model_and_clear_on_success() {
        let limits = TargetLimits::new();
        let a = ChatTarget {
            provider: AgentProviderKind::Codex,
            model: Some("gpt-5.4".into()),
            options: ChatOptions::default(),
        };
        let b = ChatTarget {
            provider: AgentProviderKind::Codex,
            model: Some("gpt-5.4-mini".into()),
            options: ChatOptions::default(),
        };
        let c = ChatTarget {
            provider: AgentProviderKind::Custom,
            model: Some("fast".into()),
            options: ChatOptions {
                launcher: Some("cheap".into()),
                ..Default::default()
            },
        };
        let info = classify_limit_error(Some("429 rate limit exceeded"), None).unwrap();
        limits.record(&a, &info);
        assert!(limits.active_for(&a).is_some());
        assert!(limits.active_for(&b).is_none());
        assert!(limits.active_for(&c).is_none());

        limits.record_with_duration(&c, LimitKind::Overloaded, "busy", Duration::from_secs(30));
        assert_eq!(limits.active_snapshots().len(), 2);

        limits.clear(&a);
        assert!(limits.active_for(&a).is_none());
        assert_eq!(limits.active_snapshots().len(), 1);
    }
}
