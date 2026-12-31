//! Extract only result text, never a serialized provider record. Tool output
//! may include source, terminal escapes or credentials. Treat it as untrusted.
use regex_lite::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const LIMIT: usize = 16 * 1024;
const CLIPPED: &str = "\n… [output truncated]";

#[derive(Default)]
pub(in crate::chat) struct Buffer {
    value: String,
    clipped: bool,
}

impl Buffer {
    pub(in crate::chat) fn push(&mut self, text: &str) {
        if self.clipped {
            return;
        }
        let end = text.floor_char_boundary((LIMIT - self.value.len()).min(text.len()));
        self.value.push_str(&text[..end]);
        self.clipped = end < text.len();
    }

    pub(in crate::chat) fn finish(self) -> Option<String> {
        static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\|$))|[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]").unwrap()
        });
        // Best effort. Never render the result as markup or feed it back to an agent.
        static SECRETS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)|(?:authorization|cookie|password|passwd|token|ace_team_session|api[_-]?key|secret|access[_-]?key)["']?\s*[:=][^\n]*|\bbearer\s+\S+|\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-)[a-zA-Z0-9_-]{12,}"#).unwrap()
        });
        let clean = ESCAPES.replace_all(&self.value, "");
        let mut text = SECRETS.replace_all(&clean, "[redacted]").into_owned();
        if self.clipped {
            text.push_str(CLIPPED);
        }
        (!text.trim().is_empty()).then_some(text)
    }
}

fn lines<'a>(parts: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut buffer = Buffer::default();
    for part in parts {
        if !buffer.value.is_empty() {
            buffer.push("\n");
        }
        buffer.push(part);
        if buffer.clipped {
            break;
        }
    }
    buffer.finish()
}

pub(super) fn text(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        return lines([s]);
    }
    lines(
        value
            .as_array()?
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" | "inputText" | "input_text" => block["text"].as_str(),
                _ => None,
            }),
    )
}

pub(super) fn codex(item: &Value) -> Option<String> {
    match item["type"].as_str()? {
        "commandExecution" | "command_execution" => {
            text(&item["aggregatedOutput"]).or_else(|| text(&item["aggregated_output"]))
        }
        "functionCallOutput" => text(&item["output"]),
        "dynamicToolCall" => text(&item["contentItems"]),
        "mcpToolCall" | "mcp_tool_call" => {
            text(&item["result"]["content"]).or_else(|| text(&item["error"]["message"]))
        }
        "fileChange" | "file_change" => {
            lines(item["changes"].as_array()?.iter().flat_map(|change| {
                [change["path"].as_str(), change["diff"].as_str()]
                    .into_iter()
                    .flatten()
            }))
        }
        "webSearch" | "web_search" => {
            lines(item["results"].as_array()?.iter().flat_map(|result| {
                ["title", "url", "snippet"]
                    .into_iter()
                    .filter_map(|key| result[key].as_str())
            }))
        }
        _ => None,
    }
}

pub(in crate::chat) fn acp(update: &Value) -> Option<String> {
    // ACP wraps display content separately from rawInput and rawOutput.
    let content = update["content"].as_array()?;
    lines(content.iter().filter_map(|part| {
        let body = &part["content"];
        if part["type"] == "content" && body["type"] == "text" {
            body["text"].as_str()
        } else {
            None
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn result_types_are_explicit() {
        for (item, expected) in [
            (
                json!({"type":"functionCallOutput","output":[{"type":"input_text","text":"result"},
                {"type":"encrypted_content","text":"hidden"}]}),
                "result",
            ),
            (
                json!({"type":"dynamicToolCall","contentItems":[{"type":"inputText","text":"result"}]}),
                "result",
            ),
            (
                json!({"type":"mcpToolCall","result":{"content":[{"type":"text","text":"result"}],"_meta":"hidden"}}),
                "result",
            ),
            (
                json!({"type":"mcp_tool_call","error":{"message":"failed"}}),
                "failed",
            ),
            (
                json!({"type":"command_execution","aggregated_output":"ok"}),
                "ok",
            ),
            (
                json!({"type":"fileChange","changes":[{"path":"src/a","diff":"+line"}]}),
                "src/a\n+line",
            ),
            (
                json!({"type":"webSearch","results":[{"title":"ACE","snippet":"result"}]}),
                "ACE\nresult",
            ),
        ] {
            assert_eq!(codex(&item).as_deref(), Some(expected));
        }
        assert_eq!(
            codex(&json!({"type":"reasoning","content":["hidden"],"output":"hidden"})),
            None
        );
        assert_eq!(
            acp(&json!({"rawOutput":"hidden","content":[
            {"type":"content","content":{"type":"text","text":"shown"}},
            {"type":"content","content":{"type":"image","text":"hidden"}}]}))
            .as_deref(),
            Some("shown")
        );
    }

    #[test]
    fn bounds_unicode_and_filters_common_credentials_and_terminal_controls() {
        let raw = "\x1b[32mTest\x1b[0m\r\nAuthorization: Bearer hidden\nAPI_KEY=hidden\nACE_TEAM_SESSION=hidden\n{\"password\":\"hidden\"}\n-----BEGIN PRIVATE KEY-----\nhidden\n-----END PRIVATE KEY-----\n";
        let value = lines([raw, &"🛠".repeat(LIMIT)]).unwrap();
        assert!(value.starts_with("Test\n"));
        assert!(!value.contains("hidden"));
        assert!(value.ends_with(CLIPPED));
        assert!(value.len() <= LIMIT + CLIPPED.len());
        assert_eq!(lines([" \n"]), None);
    }
}
