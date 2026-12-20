use super::{Output, activity};
use ace_protocol::TaskAction;
use anyhow::{Result, bail, ensure};
use serde_json::Value;
use std::{io::Read, path::Path};

pub(super) const SANDBOX_HINT: &str = "[ACE Antigravity] Stay inside the terminal sandbox. Never set BypassSandbox. Do not retry outside the sandbox or work around restrictions. ACE forwards eligible one-time permission requests to a paired device. Never approve a request yourself. Respect denials and continue independent work.\n\n";

pub(super) fn sandbox_mode(home: Option<&Path>) -> &'static str {
    if default_policy(home, false) {
        "accept-edits"
    } else {
        "default"
    }
}

pub(super) fn unattended_allowed(home: Option<&Path>) -> bool {
    default_policy(home, true)
}

fn default_policy(home: Option<&Path>, unattended: bool) -> bool {
    let Some(home) = home else { return false };
    let path = home.join(".gemini/antigravity-cli/settings.json");
    const MAX_BYTES: u64 = 1024 * 1024;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_ok()
        && bytes.len() as u64 <= MAX_BYTES
        && matches!(serde_json::from_slice::<Value>(&bytes), Ok(Value::Object(settings))
        if !settings.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case("toolPermission")
                // Never answer a host's explicit review rules on its behalf.
                // agy enforces denials and remains the only tool executor.
                || (unattended && key.eq_ignore_ascii_case("permissions")
                    && value.as_object().is_none_or(|rules| rules.keys().any(|k| k.eq_ignore_ascii_case("ask"))))
        }))
}

#[derive(Default)]
pub(super) struct Stream {
    result: Option<Value>,
    outside_sandbox: bool,
}

impl Stream {
    // Only the final response is authoritative. Intermediate records can
    // contain user input, internal text, command arguments and tool output.
    pub(super) fn record(&mut self, line: &[u8]) -> Option<activity::Event> {
        let mut event: Value = serde_json::from_slice(line).ok()?;
        match event["event"].as_str()? {
            "result" => {
                self.result = event.get_mut("result").map(Value::take);
                return None;
            }
            "step_update" if event["step_update"]["step_type"] == "tool" => {}
            _ => return None,
        }
        let step = &event["step_update"];
        let finished = match step["state"].as_str()? {
            "ACTIVE" => false,
            "DONE" => true,
            _ => return None,
        };
        let action = match step["tool_name"].as_str()? {
            "run_command" => {
                if !finished {
                    self.outside_sandbox = step["tool_info"]["parameters"]["BypassSandbox"] == true;
                }
                TaskAction::Command
            }
            "read_file" | "view_file" | "list_dir" => TaskAction::ReadFiles,
            "grep_search" | "find_by_name" => TaskAction::SearchFiles,
            "write_file" | "edit_file" | "replace_file_content" | "multi_replace_file_content" => {
                TaskAction::EditFiles
            }
            _ => TaskAction::Tool,
        };
        Some(activity::Event::new(
            action,
            finished,
            &step["step_index"],
            step["tool_name"].as_str(),
        ))
    }

    pub(super) fn finish(
        self,
        success: bool,
        stderr: &str,
        mut output: impl FnMut(Output<'_>) -> Result<()>,
    ) -> Result<()> {
        let result = self.result.unwrap_or_default();
        let response = result["response"].as_str().unwrap_or_default();
        if !response.trim().is_empty() {
            output(Output::Text(response))?;
        }
        // A denied command can produce exit 0, status SUCCESS and no answer.
        // Preserve any partial answer but don't launch a completion check that
        // would repeat a blocked operation. Never relay agy's bypass suggestion.
        let denied = result["denied_actions"].as_array().and_then(|a| a.first());
        if denied.is_some() || stderr.contains("auto-denied") {
            let action = match denied.and_then(|d| d["action"].as_str()) {
                Some("command") => "a terminal command",
                Some("write_file") => "a file edit",
                Some("read_file") => "a file read",
                _ if stderr.contains(r#""command" permission"#) => "a terminal command",
                _ => "a tool request",
            };
            if self.outside_sandbox && action == "a terminal command" {
                bail!(
                    "Antigravity blocked a terminal command outside the sandbox. This session cannot ask for approval. Provide the missing input in chat or use an interactive session to review the command."
                );
            }
            let reason = if stderr.contains("--mode auto is not available") {
                "Auto is unavailable on this host."
            } else {
                "The selected permissions require approval."
            };
            bail!(
                "Antigravity blocked {action}. {reason} Headless sessions cannot request approval. Check the host’s Antigravity permission rules."
            );
        }
        if !success || result["status"] != "SUCCESS" {
            let detail = result["error"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| result["status"].as_str().filter(|s| *s != "SUCCESS"))
                .or_else(|| stderr.lines().rev().find(|s| !s.trim().is_empty()))
                .unwrap_or("No final result received. Check the installed agy version.");
            bail!(
                "Antigravity failed. {}",
                detail
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(280)
                    .collect::<String>()
            );
        }
        ensure!(
            !response.trim().is_empty(),
            "Antigravity returned an empty response."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_builtin_auto_supplies_a_sandbox_policy() {
        for mode in [
            None,
            Some("default"),
            Some("plan"),
            Some("accept-edits"),
            Some("auto"),
            Some("native-auto"),
            Some("full-access"),
        ] {
            let model = "gemini-4-neon-xhigh";
            let target = serde_json::from_value(json!({
                "provider": "antigravity", "mode": mode, "model": model
            }))
            .unwrap();
            let cmd = super::super::acp::command(&target);
            let args: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|v| v.to_str().unwrap())
                .collect();
            assert_eq!(args[0], "acp");
            assert_eq!(args.contains(&"--sandbox"), mode == Some("auto"));
            assert_eq!(args.len(), if mode == Some("auto") { 2 } else { 1 });
            let prompt = super::super::provider_prompt(&target, None, "test");
            assert_eq!(prompt.starts_with(SANDBOX_HINT), mode == Some("auto"));
        }
    }

    #[test]
    fn auto_uses_a_session_sandbox_and_respects_explicit_host_policy() {
        let home = std::env::temp_dir().join(format!("ace-agy-{}", uuid::Uuid::new_v4()));
        let path = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let args = || sandbox_mode(Some(&home));
        let initial = args();
        assert_eq!(initial, "accept-edits");
        assert!(!path.exists());
        let rules = r#"{"permissions":{"deny":["command(git)"]}}"#;
        std::fs::write(&path, rules).unwrap();
        assert_eq!(args(), initial);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), rules);
        for settings in [
            r#"{"toolPermission":"strict"}"#,
            r#"{"toolPermission":"request-review"}"#,
            "{",
        ] {
            std::fs::write(&path, settings).unwrap();
            assert_eq!(args(), "default");
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn explicit_review_policy_or_unreadable_settings_prevent_unattended_grants() {
        let home = std::env::temp_dir().join(format!("ace-policy-{}", uuid::Uuid::new_v4()));
        let path = home.join(".gemini/antigravity-cli/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(!unattended_allowed(None));
        assert!(unattended_allowed(Some(&home)));
        for policy in [
            r#"{"permissions":{"ask":["command(git)"]}}"#,
            r#"{"toolPermission":"strict"}"#,
            "invalid",
        ] {
            std::fs::write(&path, policy).unwrap();
            assert!(!unattended_allowed(Some(&home)));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), policy);
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_final_text_and_public_activity_reach_the_chat() {
        let mut stream = Stream::default();
        for event in [
            json!({"event":"init","init":{"private":"secret"}}),
            json!({"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"draft"}}),
        ] {
            assert!(stream.record(event.to_string().as_bytes()).is_none());
        }
        for state in ["ACTIVE", "DONE"] {
            let step = json!({"event":"step_update","step_update":{"state":state,"step_type":"tool","tool_name":"run_command","tool_info":"secret"}});
            let event = stream.record(step.to_string().as_bytes()).unwrap();
            assert_eq!(event.step.activity.action, TaskAction::Command);
            assert_eq!(event.step.activity.finished, state == "DONE");
            assert!(!json!(event.step).to_string().contains("secret"));
        }
        stream.record(br#"{"event":"result","result":{"status":"SUCCESS","response":"answer"}}"#);
        let mut reply = String::new();
        stream
            .finish(true, "warning: --mode auto is not available", |event| {
                if let Output::Text(text) = event {
                    reply.push_str(text);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(reply, "answer");
    }

    #[test]
    fn denied_actions_fail_even_on_successful_exit_and_preserve_partial_text() {
        for response in ["", "partial"] {
            let mut stream = Stream::default();
            let event = json!({"event":"result","result":{"status":"SUCCESS","response":response,
                "denied_actions":[{"action":"command","display_name":"Bash","target":"secret"}]}});
            stream.record(event.to_string().as_bytes());
            let mut reply = String::new();
            let err = stream
                .finish(
                    true,
                    "warning: --mode auto is not available for this account",
                    |event| {
                        if let Output::Text(text) = event {
                            reply.push_str(text);
                        }
                        Ok(())
                    },
                )
                .unwrap_err()
                .to_string();
            assert_eq!(reply, response);
            assert!(err.contains("terminal command") && err.contains("Auto is unavailable"));
            assert!(!err.contains("secret"));
        }
    }

    #[test]
    fn reports_denied_sandbox_escape_without_disclosing_the_command() {
        for outside in [false, true] {
            let mut stream = Stream::default();
            for bypass in [true, outside] {
                let step = json!({"event":"step_update","step_update":{
                    "state":"ACTIVE","step_type":"tool","tool_name":"run_command",
                    "tool_info":{"parameters":{"CommandLine":"private","BypassSandbox":bypass}}
                }});
                stream.record(step.to_string().as_bytes());
            }
            stream.record(br#"{"event":"result","result":{"status":"SUCCESS","denied_actions":[{"action":"command"}]}}"#);
            let error = stream
                .finish(true, "", |_| panic!())
                .unwrap_err()
                .to_string();
            assert_eq!(error.contains("outside the sandbox"), outside);
            assert!(!error.contains("private"));
        }
    }

    #[test]
    fn empty_or_failed_results_never_claim_a_login_problem() {
        for (record, stderr, reason) in [
            (
                "",
                r#"a tool required the "command" permission so it was auto-denied"#,
                "terminal command",
            ),
            (
                r#"{"event":"result","result":{"status":"SUCCESS","response":" "}}"#,
                "",
                "empty response",
            ),
            (
                r#"{"event":"result","result":{"status":"ERROR","error":"invalid model"}}"#,
                "",
                "invalid model",
            ),
            (
                r#"{"event":"result","result":{"status":"CANCELED"}}"#,
                "",
                "CANCELED",
            ),
            ("unchecked text", "", "No final result"),
        ] {
            let mut stream = Stream::default();
            stream.record(record.as_bytes());
            let err = stream
                .finish(true, stderr, |_| panic!("unexpected output"))
                .unwrap_err()
                .to_string();
            assert!(err.contains(reason) && !err.contains("login"), "{err}");
        }
    }
}
