//! Public task timeline. Result text is stored separately from snapshots.
//! Never persist provider IDs, raw arguments or private reasoning.
pub(super) mod output;
use ace_protocol::{AgentProviderKind as Kind, TaskAction, TaskActivity, TaskProgress, TaskStep};
use serde_json::Value;
use std::collections::VecDeque;

pub struct Event {
    id: Option<String>,
    pub step: TaskStep,
    pub(super) output: Option<String>,
}

impl Event {
    pub(super) fn new(action: TaskAction, finished: bool, id: &Value, name: Option<&str>) -> Self {
        let id = match id {
            Value::String(s) if !s.is_empty() && s.len() <= 256 => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        let name = name.filter(|s| {
            !s.is_empty()
                && s.len() <= 80
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        });
        Self {
            id,
            output: None,
            step: TaskStep {
                has_output: false,
                text_offset: 0,
                summary_range: None,
                activity: TaskActivity {
                    action,
                    finished,
                    at: chrono::Utc::now(),
                },
                name: name.map(str::to_owned),
                duration_ms: None,
                exit_code: None,
                failed: false,
            },
        }
    }
}

// Each reply (including a check or steer) gets a fresh history. Snapshotting
// keeps reconnects and out-of-order events idempotent, even after eviction.
pub(super) const MAX_STEPS: usize = 96;
#[derive(Default)]
pub struct History {
    steps: VecDeque<Event>,
    revision: u64,
    omitted: usize,
    responses: VecDeque<usize>,
    summary_end: usize,
}

impl History {
    pub fn response(&mut self, offset: usize) -> TaskProgress {
        if self.responses.len() == MAX_STEPS {
            self.responses.pop_front();
        }
        self.responses.push_back(offset);
        self.snapshot()
    }

    #[cfg(test)]
    fn record(&mut self, event: Event) -> TaskProgress {
        self.record_at(event, 0, 0).0
    }

    pub fn record_at(
        &mut self,
        mut event: Event,
        offset: usize,
        summary_end: usize,
    ) -> (TaskProgress, Option<(usize, String)>) {
        event.step.text_offset = offset;
        let mut output = event.output.take();
        event.step.has_output = output.is_some();
        if event.step.activity.action == TaskAction::Thinking
            && event.step.activity.finished
            && summary_end > self.summary_end
        {
            event.step.summary_range = Some([self.summary_end, summary_end]);
            self.summary_end = summary_end;
        }
        let step = &event.step;
        let existing = self.steps.iter_mut().enumerate().find(|(_, old)| {
            if event.id.is_some() {
                old.id == event.id
            } else {
                // Some providers omit call IDs. Match completions in start order.
                step.activity.finished
                    && old.id.is_none()
                    && !old.step.activity.finished
                    && old.step.activity.action == step.activity.action
                    && old.step.name == step.name
            }
        });
        // Absolute indexes stay stable as older steps leave the window.
        let index = if let Some((index, old)) = existing {
            if !old.step.activity.finished && step.activity.finished {
                let start = old.step.activity.at;
                old.step.duration_ms = step.duration_ms.or_else(|| {
                    (step.activity.at - start)
                        .num_milliseconds()
                        .try_into()
                        .ok()
                });
                old.step.activity.finished = true;
                old.step.summary_range = step.summary_range;
                old.step.failed = step.failed;
                old.step.exit_code = step.exit_code;
                old.step.has_output = step.has_output;
            } else {
                output = None;
            }
            index
        } else {
            if self.steps.len() == MAX_STEPS {
                self.steps.pop_front();
                self.omitted += 1;
            }
            self.steps.push_back(event);
            self.steps.len() - 1
        };
        (
            self.snapshot(),
            output.map(|text| (self.omitted + index, text)),
        )
    }

    pub fn total_steps(&self) -> usize {
        self.omitted + self.steps.len()
    }

    pub fn failure_summary(&self) -> Option<String> {
        let total = self.total_steps();
        if total == 0 {
            return None;
        }
        let last = self.steps.back()?;
        let state = if last.step.failed {
            "failed"
        } else if last.step.activity.finished {
            "completed"
        } else {
            "still in progress"
        };
        let name = last
            .step
            .name
            .as_deref()
            .unwrap_or(match last.step.activity.action {
                TaskAction::Command => "command",
                TaskAction::EditFiles => "file edit",
                TaskAction::ReadFiles => "file read",
                TaskAction::SearchFiles => "file search",
                TaskAction::SearchWeb => "web search",
                TaskAction::Thinking => "thinking",
                TaskAction::ConsultParent => "orchestrator query",
                TaskAction::WaitApproval => "approval",
                TaskAction::GenerateImage => "image generation",
                TaskAction::ViewImage => "image inspection",
                TaskAction::Tool => "tool",
            });
        Some(format!(
            "{total} tool step(s) recorded before failure; last step: {name} ({state})."
        ))
    }

    fn snapshot(&mut self) -> TaskProgress {
        self.revision += 1;
        TaskProgress {
            revision: self.revision,
            omitted: self.omitted,
            responses: self.responses.iter().copied().collect(),
            steps: self.steps.iter().map(|e| e.step.clone()).collect(),
        }
    }
}

// Only the provider's explicit summary field is public. Never infer one
// from reasoning text, content blocks or encrypted data.
pub(super) fn public_summary(item: &Value) -> impl Iterator<Item = &str> {
    item["summary"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn codex(method: &str, item: &Value) -> Option<Event> {
    let finished = match method {
        "item/started" | "item.started" => false,
        "item/completed" | "item.completed" => true,
        _ => return None,
    };
    let (action, name) = match item["type"].as_str()? {
        "commandExecution" | "command_execution" => {
            let action = match item["commandActions"][0]["type"].as_str() {
                Some("read" | "listFiles") => TaskAction::ReadFiles,
                Some("search") => TaskAction::SearchFiles,
                _ => TaskAction::Command,
            };
            (action, None)
        }
        "fileChange" | "file_change" => (TaskAction::EditFiles, None),
        "webSearch" | "web_search" => (TaskAction::SearchWeb, None),
        "imageGeneration" | "image_generation" => (TaskAction::GenerateImage, None),
        "imageView" | "image_view" => (TaskAction::ViewImage, None),
        "reasoning" => (TaskAction::Thinking, None),
        "mcpToolCall"
        | "mcp_tool_call"
        | "dynamicToolCall"
        | "collabAgentToolCall"
        | "collab_tool_call" => (TaskAction::Tool, item["tool"].as_str()),
        "functionCallOutput" => (TaskAction::Tool, item["name"].as_str()),
        _ => return None,
    };
    let mut event = Event::new(action, finished, &item["id"], name);
    if finished {
        event.output = output::codex(item);
        event.step.duration_ms = item["durationMs"].as_u64();
        event.step.exit_code = item["exitCode"]
            .as_i64()
            .or_else(|| item["exit_code"].as_i64())
            .and_then(|code| code.try_into().ok());
        event.step.failed = event.step.exit_code.is_some_and(|code| code != 0)
            || item["success"] == false
            || matches!(
                item["status"].as_str(),
                Some("failed" | "declined" | "rejected")
            );
    }
    Some(event)
}

// Structured CLI streams only. Plain-text providers have no reliable boundary
// between an answer and a tool call.
pub(super) fn cli(
    provider: &Kind,
    record: &Value,
    mut emit: impl FnMut(Event) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    match (provider, record["type"].as_str().unwrap_or_default()) {
        (Kind::Codex, method) => {
            if let Some(event) = codex(method, &record["item"]) {
                emit(event)?;
            }
        }
        (Kind::GeminiCli, kind @ ("tool_use" | "tool_result")) => {
            let mut event = Event::new(
                TaskAction::Tool,
                kind == "tool_result",
                &record["tool_id"],
                record["tool_name"].as_str(),
            );
            event.step.failed = record["status"] == "error";
            if kind == "tool_result" {
                event.output = output::text(&record["output"])
                    .or_else(|| output::text(&record["result"]))
                    .or_else(|| output::text(&record["error"]["message"]));
            }
            emit(event)?;
        }
        (Kind::OpenCode, "tool_use") => {
            let part = &record["part"];
            let status = part["state"]["status"].as_str();
            let mut event = Event::new(
                TaskAction::Tool,
                !matches!(status, Some("running" | "pending")),
                &part["callID"],
                part["tool"].as_str(),
            );
            event.step.failed = status == Some("error");
            if event.step.activity.finished {
                event.output = output::text(&part["state"]["output"])
                    .or_else(|| output::text(&part["state"]["error"]));
            }
            emit(event)?;
        }
        (Kind::ClaudeCode, "assistant" | "user") if record["parent_tool_use_id"].is_null() => {
            if let Some(blocks) = record["message"]["content"].as_array() {
                for block in blocks {
                    match block["type"].as_str() {
                        Some("tool_use") => emit(Event::new(
                            TaskAction::Tool,
                            false,
                            &block["id"],
                            block["name"].as_str(),
                        ))?,
                        Some("tool_result") => {
                            let mut event =
                                Event::new(TaskAction::Tool, true, &block["tool_use_id"], None);
                            event.step.failed = block["is_error"] == true;
                            event.output = output::text(&block["content"]);
                            emit(event)?;
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overlapping_calls_finish_once_without_leaking_inputs_or_ids() {
        let mut history = History::default();
        let call = |id: &str, name: &str, done: bool| {
            codex(
                if done {
                    "item/completed"
                } else {
                    "item/started"
                },
                &json!({
                    "type":"dynamicToolCall", "id":id, "tool":name, "arguments":"private",
                    "contentItems":["private"], "durationMs":43, "success":false
                }),
            )
            .unwrap()
        };
        history.record(call("private1", "get_status", false));
        history.record(call("private2", "invalid/private", false));
        history.record(call("private2", "invalid/private", true));
        let p = history.record(call("private2", "invalid/private", true));
        assert_eq!(p.steps.len(), 2);
        assert!(!p.steps[0].activity.finished);
        assert_eq!(p.steps[0].name.as_deref(), Some("get_status"));
        assert!(p.steps[1].activity.finished && p.steps[1].failed);
        assert_eq!(p.steps[1].duration_ms, Some(43));
        assert!(!json!(p).to_string().contains("private"));
        let p = history.record(
            codex(
                "item/completed",
                &json!({
                    "type":"reasoning","id":"private","content":["private"],"summary":["public"]
                }),
            )
            .unwrap(),
        );
        assert_eq!(p.steps[2].activity.action, TaskAction::Thinking);
        assert!(!json!(p).to_string().contains("private"));
    }

    #[test]
    fn completion_keeps_the_start_position_and_summary_ranges_do_not_repeat() {
        let mut history = History::default();
        let event = |id: i32, done| Event::new(TaskAction::Thinking, done, &json!(id), None);
        let first = "Hello 👋".encode_utf16().count();
        history.record_at(event(1, false), first, 0);
        history.response(first + 1);
        history.record_at(event(1, true), first + 2, 11);
        let (progress, _) = history.record_at(event(2, true), first + 4, 18);
        assert_eq!(progress.steps[0].text_offset, first);
        assert_eq!(progress.responses, vec![first + 1]);
        assert_eq!(progress.steps[0].summary_range, Some([0, 11]));
        assert_eq!(progress.steps[1].summary_range, Some([11, 18]));
    }

    #[test]
    fn out_of_order_results_keep_absolute_indexes_without_repeating() {
        let mut history = History::default();
        let call = |id, done| {
            codex(
                if done {
                    "item/completed"
                } else {
                    "item/started"
                },
                &json!({"id":id, "type":"commandExecution","aggregatedOutput":"result"}),
            )
            .unwrap()
        };
        for i in 0..MAX_STEPS + 2 {
            assert!(history.record_at(call(i, false), 0, 0).1.is_none());
        }
        for id in [7, 3, 2] {
            let (p, result) = history.record_at(call(id, true), 0, 0);
            assert_eq!(result, Some((id, "result".into())));
            assert!(p.steps[id - p.omitted].has_output);
            assert!(!json!(p).to_string().contains("result"));
            assert!(history.record_at(call(id, true), 0, 0).1.is_none());
        }
    }

    #[test]
    fn bounded_history_keeps_recent_steps_and_numbers_snapshots() {
        let mut history = History::default();
        for n in 0..MAX_STEPS + 4 {
            let snapshot = history.record(Event::new(
                TaskAction::Tool,
                true,
                &json!(n),
                Some(&n.to_string()),
            ));
            assert_eq!(snapshot.revision, (n + 1) as u64);
            assert!(snapshot.steps.len() <= MAX_STEPS);
            if n >= MAX_STEPS {
                assert_eq!(snapshot.omitted, n + 1 - MAX_STEPS);
                assert_eq!(snapshot.steps[0].name, Some(snapshot.omitted.to_string()));
            }
        }
    }

    #[test]
    fn structured_providers_separate_tool_results_from_metadata() {
        for (provider, events) in [
            (
                Kind::ClaudeCode,
                vec![
                    json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"private"},
                    {"type":"tool_use","id":"private","name":"Read","input":"private"}]}}),
                    json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"private","content":"private"}]}}),
                ],
            ),
            (
                Kind::GeminiCli,
                vec![
                    json!({"type":"tool_use","tool_id":"private","tool_name":"Read","parameters":"private"}),
                    json!({"type":"tool_result","tool_id":"private","result":"private","status":"success"}),
                ],
            ),
            (
                Kind::OpenCode,
                vec![
                    json!({"type":"tool_use","part":{"callID":"private","tool":"Read","state":{"status":"completed","output":"private"}}}),
                ],
            ),
        ] {
            let mut history = History::default();
            let mut result = TaskProgress::default();
            let mut output = None;
            for e in events {
                cli(&provider, &e, |event| {
                    (result, output) = history.record_at(event, 0, 0);
                    Ok(())
                })
                .unwrap();
            }
            assert_eq!(result.steps.len(), 1);
            assert!(result.steps[0].has_output);
            assert_eq!(output, Some((0, "private".to_owned())));
            assert_eq!(result.steps[0].name.as_deref(), Some("Read"));
            assert!(result.steps[0].activity.finished);
            assert!(!json!(result).to_string().contains("private"));
        }
    }

    #[test]
    fn failure_summary_reports_public_step_count_and_last_state_only() {
        let mut history = History::default();
        assert_eq!(history.total_steps(), 0);
        assert!(history.failure_summary().is_none());

        history.record(Event::new(
            TaskAction::EditFiles,
            true,
            &json!("e1"),
            Some("write_file"),
        ));
        let mut cmd = Event::new(
            TaskAction::Command,
            false,
            &json!("c1"),
            Some("run_command"),
        );
        history.record(cmd);
        assert_eq!(history.total_steps(), 2);
        assert_eq!(
            history.failure_summary().as_deref(),
            Some(
                "2 tool step(s) recorded before failure; last step: run_command (still in progress)."
            )
        );

        cmd = Event::new(TaskAction::Command, true, &json!("c1"), Some("run_command"));
        cmd.step.failed = true;
        history.record(cmd);
        assert_eq!(history.total_steps(), 2);
        assert_eq!(
            history.failure_summary().as_deref(),
            Some("2 tool step(s) recorded before failure; last step: run_command (failed).")
        );
    }
}
