use super::AceStore;
use ace_protocol::{
    AssumedIntentConfig, Chat, ChatAttention, ChatLoopConfig, ChatMessage, ChatTarget, ContextTask,
    FailureVerdict, PairedDevice, PendingClarification, PendingInput, ReplyStatus, TaskProgress,
};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Don't teach a fresh agent to repeat the stock introduction. Keep the action
/// and all subsequent content. Stored text and timeline offsets stay verbatim.
pub fn concise_reply(text: &str) -> Cow<'_, str> {
    let Some((lead @ ("I'll" | "I’ll" | "I will"), rest)) = text.split_once(" use ") else {
        return text.into();
    };
    let Some((name, rest)) = rest.split_once(" skill") else {
        return text.into();
    };
    let name = name.strip_prefix("the ").unwrap_or(name);
    let name = name
        .strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .unwrap_or(name);
    if !name.eq_ignore_ascii_case("ace-controller") && !name.eq_ignore_ascii_case("ace controller")
    {
        return text.into();
    }
    if let Some(action) = rest.strip_prefix(" to ").filter(|s| !s.trim().is_empty()) {
        return format!("{lead} {action}").into();
    }
    if let Some(next) = rest.strip_prefix('.')
        && next.starts_with(char::is_whitespace)
        && !next.trim().is_empty()
    {
        return next.trim_start().into();
    }
    text.into()
}

/// Preserve the goal at the start and corrections or limits at the end.
/// Excerpts are for prompt history only. Never modify the stored message.
fn history_excerpt(text: &str, bytes: usize) -> Cow<'_, str> {
    const GAP: &str = "\n[… omitted from history …]\n";
    if text.len() <= bytes {
        return text.into();
    }
    if bytes <= GAP.len() + 2 {
        return text[..text.floor_char_boundary(bytes)].into();
    }
    let half = (bytes - GAP.len()) / 2;
    let head = &text[..text.floor_char_boundary(half)];
    let tail = &text[text.ceil_char_boundary(text.len() - half)..];
    format!("{head}{GAP}{tail}").into()
}

fn short_label(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn summarize_ace_ui_block(raw_json: &str, include_options: bool) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(raw_json.trim()).ok()?;
    let kind = v["kind"].as_str().unwrap_or("card");
    let title = v["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| short_label(s, 80));
    let mut out = match &title {
        Some(t) => format!("[UI {kind}: {t}"),
        None => format!("[UI {kind}"),
    };
    if include_options {
        match kind {
            "decision" => {
                if let Some(opts) = v["options"].as_array() {
                    let labels: Vec<String> = opts
                        .iter()
                        .take(6)
                        .filter_map(|o| {
                            let name = o
                                .as_str()
                                .or_else(|| o["name"].as_str())
                                .or_else(|| o["title"].as_str())
                                .or_else(|| o["label"].as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())?;
                            let summary = o["recommended_summary"]
                                .as_str()
                                .or_else(|| {
                                    (o["recommended"] == true)
                                        .then(|| v["recommended_summary"].as_str())
                                        .flatten()
                                })
                                .or_else(|| o["summary"].as_str())
                                .or_else(|| o["description"].as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            Some(match summary {
                                Some(s) => {
                                    format!("{} ({})", short_label(name, 48), short_label(s, 72))
                                }
                                None => short_label(name, 48),
                            })
                        })
                        .collect();
                    if !labels.is_empty() {
                        out.push_str(" — options: ");
                        out.push_str(&labels.join("; "));
                    }
                }
            }
            "clarify" => {
                if let Some(qs) = v["questions"].as_array() {
                    let labels: Vec<String> = qs
                        .iter()
                        .take(6)
                        .filter_map(|q| {
                            let qlabel = q["label"]
                                .as_str()
                                .or_else(|| q["question"].as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())?;
                            let opts: Vec<String> = q["options"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .take(4)
                                .filter_map(|o| {
                                    o.as_str()
                                        .or_else(|| o["label"].as_str())
                                        .or_else(|| o["value"].as_str())
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(|s| short_label(s, 36))
                                })
                                .collect();
                            Some(if opts.is_empty() {
                                short_label(qlabel, 48)
                            } else {
                                format!("{} ({})", short_label(qlabel, 48), opts.join("/"))
                            })
                        })
                        .collect();
                    if !labels.is_empty() {
                        out.push_str(" — questions: ");
                        out.push_str(&labels.join("; "));
                    }
                }
            }
            "card" | "actions" => {
                if let Some(acts) = v["actions"].as_array() {
                    let labels: Vec<String> = acts
                        .iter()
                        .take(6)
                        .filter_map(|a| {
                            a["label"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(|s| short_label(s, 48))
                        })
                        .collect();
                    if !labels.is_empty() {
                        out.push_str(" — actions: ");
                        out.push_str(&labels.join("; "));
                    }
                } else if let Some(summary) = v["summary"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str(" — ");
                    out.push_str(&short_label(summary, 96));
                }
            }
            _ => {
                if let Some(summary) = v["summary"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push_str(" — ");
                    out.push_str(&short_label(summary, 96));
                }
            }
        }
    }
    out.push(']');
    Some(out)
}

/// Replace fenced `ace-ui` / `ace-loop` JSON cards with compact one-line
/// summaries for prompt history only. Stored transcript text stays verbatim.
fn compact_ace_ui_blocks(text: &str, include_options: bool) -> Cow<'_, str> {
    if !text.contains("```ace-ui") && !text.contains("```ace-loop") {
        return Cow::Borrowed(text);
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut changed = false;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "```ace-ui" || trimmed == "```ace-loop" {
            let mut j = i + 1;
            let mut body = String::new();
            let mut closed = false;
            while j < lines.len() {
                if lines[j].trim() == "```" {
                    closed = true;
                    break;
                }
                body.push_str(lines[j]);
                body.push('\n');
                j += 1;
            }
            if closed {
                let summary = summarize_ace_ui_block(&body, include_options)
                    .unwrap_or_else(|| "[UI card]".to_string());
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&summary);
                out.push('\n');
                changed = true;
                i = j + 1;
                continue;
            }
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(lines[i]);
        i += 1;
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    Cow::Owned(out.trim().to_string())
}

/// Keep the newest `max_bytes` of a history field without cutting mid-word.
fn clean_tail(text: &str, max_bytes: usize, truncated_in_sql: bool) -> Cow<'_, str> {
    let text = if truncated_in_sql {
        Cow::Borrowed(text)
    } else {
        concise_reply(text)
    };
    if !truncated_in_sql && text.len() <= max_bytes {
        return text;
    }
    const ELLIPSIS: &str = "… ";
    if max_bytes <= ELLIPSIS.len() {
        let slice = text.as_ref();
        return Cow::Owned(
            slice[slice.ceil_char_boundary(slice.len().saturating_sub(max_bytes))..].to_string(),
        );
    }
    let slice = text.as_ref();
    let cap = max_bytes - ELLIPSIS.len();
    let start = if slice.len() > cap {
        slice.ceil_char_boundary(slice.len() - cap)
    } else {
        0
    };
    let mut tail = &slice[start..];
    // Snap past a leading partial word when the cut landed inside prose.
    let cut_mid_word = truncated_in_sql
        || (start > 0
            && !slice[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace));
    if cut_mid_word && !tail.starts_with(char::is_whitespace) {
        let scan_end = tail.floor_char_boundary(tail.len().min(48));
        if let Some(ws) = tail[..scan_end].find(char::is_whitespace) {
            let candidate = tail[ws..].trim_start();
            if !candidate.is_empty() {
                tail = candidate;
            }
        }
    } else {
        tail = tail.trim_start();
    }
    Cow::Owned(format!("{ELLIPSIS}{tail}"))
}

#[derive(Default)]
pub struct Assignment {
    pub task_id: Option<Uuid>,
    /// True when `task_id` was freshly generated for a new delegated worker
    /// rather than resuming an existing task.
    pub new_task: bool,
    pub adjusts: Option<i64>,
    /// Wait for this pass without sealing, interrupting or answering it.
    pub queue_after: Option<i64>,
    pub dictated: bool,
    /// An ordinary user reply can dismiss a question. Independent tasks and
    /// scheduled runs must leave other tasks' questions alone.
    pub answers_input: bool,
    pub answer_to: Option<i64>,
    /// Optional distinct target for the assistant/subagent reply when different
    /// from the chat's orchestrator `target` (which still guards the chat lock).
    pub worker_target: Option<ChatTarget>,
}

/// Short, task-visible exchanges for matching user selections to their cards.
/// Several replies to a split request share a single user_id.
pub struct IntentTurn {
    pub user_id: i64,
    pub task: Option<String>,
    pub request: String,
    pub reply_tail: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChatArchiveFilter {
    #[default]
    Active,
    Archived,
    All,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveChatOutcome {
    pub changed: bool,
    pub schedules_paused: bool,
    pub schedule_run_restored: bool,
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS chats(
            id TEXT PRIMARY KEY, title TEXT NOT NULL, target TEXT NOT NULL,
            workspace_path TEXT NOT NULL, worktree_path TEXT, updated_at TEXT NOT NULL,
            archived INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS disabled_completion_checks(
            chat_id TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS chat_loops(
            chat_id TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
            config_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS acp_loop_contexts(
            loop_id TEXT PRIMARY KEY, chat_id TEXT NOT NULL REFERENCES chats(id), target TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS acp_choices(
            id INTEGER PRIMARY KEY, chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
            fingerprint TEXT NOT NULL, allowed INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS acp_choices_chat ON acp_choices(chat_id,id);
        CREATE TABLE IF NOT EXISTS chat_assumed_intent(
            chat_id TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
            enabled INTEGER NOT NULL,
            timeout_minutes INTEGER NOT NULL,
            pending_message_id INTEGER,
            pending_answer TEXT,
            pending_summary TEXT,
            proceed_at TEXT,
            reminder_sent INTEGER NOT NULL DEFAULT 0,
            pending_approved INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS chat_assumed_due
            ON chat_assumed_intent(proceed_at) WHERE proceed_at IS NOT NULL;
        CREATE TABLE IF NOT EXISTS host_prefs(
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS messages(
            id INTEGER PRIMARY KEY, chat_id TEXT NOT NULL REFERENCES chats(id),
            role TEXT NOT NULL, target TEXT NOT NULL, body TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL, error TEXT, created_at TEXT NOT NULL, request_id TEXT NOT NULL,
            UNIQUE(chat_id,request_id,role)
        );
        -- Receipt for a consumed decision card. No prompt, permission or
        -- deadline lives here. Only a currently pending timer can run.
        CREATE TABLE IF NOT EXISTS timed_approval_cards(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS chat_page ON messages(chat_id,id);
        CREATE TABLE IF NOT EXISTS chat_attention(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
            kind TEXT NOT NULL CHECK(kind IN ('needs_input','error','unread'))
        );
        CREATE INDEX IF NOT EXISTS attention_by_chat ON chat_attention(chat_id,kind);
        CREATE TABLE IF NOT EXISTS chat_unread_markers(
            chat_id TEXT PRIMARY KEY REFERENCES chats(id) ON DELETE CASCADE,
            marker TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_summaries(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            summary TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_progress(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            progress TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_failure_checks(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            verdict TEXT NOT NULL CHECK(verdict IN ('checking','false_negative','retrying','confirmed_failure'))
        );
        CREATE TABLE IF NOT EXISTS chat_tool_outputs(
            message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            step INTEGER NOT NULL, output TEXT NOT NULL,
            PRIMARY KEY(message_id,step)
        );
        DROP INDEX IF EXISTS single_turn;
        CREATE INDEX IF NOT EXISTS running_passes ON messages(chat_id,id) WHERE status='running';
        CREATE TABLE IF NOT EXISTS chat_assignments(
            chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
            request_id TEXT NOT NULL, task_id TEXT,
            reply_id INTEGER NOT NULL UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
            dictated INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(chat_id,request_id)
        );
        CREATE INDEX IF NOT EXISTS task_history ON chat_assignments(chat_id,task_id,reply_id);
        CREATE TABLE IF NOT EXISTS chat_parts(
            reply_id INTEGER PRIMARY KEY REFERENCES chat_assignments(reply_id) ON DELETE CASCADE,
            root_reply INTEGER NOT NULL REFERENCES chat_assignments(reply_id) ON DELETE CASCADE,
            scope TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS task_exclusions(
            task_id TEXT NOT NULL, reply_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            PRIMARY KEY(task_id,reply_id)
        );
        CREATE TABLE IF NOT EXISTS workspaces(
            id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, root TEXT NOT NULL, name TEXT NOT NULL,
            branch TEXT, pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS chat_workspace ON chats(coalesce(worktree_path,workspace_path),updated_at DESC);
        INSERT OR IGNORE INTO workspaces(path,root,name)
            SELECT DISTINCT coalesce(worktree_path,workspace_path),workspace_path,'' FROM chats;
        CREATE TABLE IF NOT EXISTS hidden_chat_providers(id TEXT PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS agent_profiles(
            name TEXT PRIMARY KEY COLLATE NOCASE, target TEXT NOT NULL, is_default INTEGER NOT NULL
        );
        CREATE UNIQUE INDEX IF NOT EXISTS default_profile ON agent_profiles(is_default) WHERE is_default=1;
        CREATE TABLE IF NOT EXISTS devices(
            id TEXT PRIMARY KEY, token_hash TEXT UNIQUE NOT NULL, label TEXT NOT NULL, created_at TEXT NOT NULL
        );
        -- Retire per-device grants and invalidate any outstanding tickets.
        DROP TABLE IF EXISTS ace_update_requests;
        DROP TABLE IF EXISTS ace_update_permissions;
        CREATE TABLE IF NOT EXISTS invitations(token_hash TEXT PRIMARY KEY, expires INTEGER NOT NULL);
    ")?;
    let chat_cols = {
        let mut stmt = db.prepare("PRAGMA table_info(chats)")?;
        stmt.query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !chat_cols.iter().any(|c| c == "subagent_target") {
        db.execute("ALTER TABLE chats ADD COLUMN subagent_target TEXT", [])?;
    }
    if !chat_cols.iter().any(|c| c == "archived") {
        db.execute(
            "ALTER TABLE chats ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let cols = {
        let mut stmt = db.prepare("PRAGMA table_info(chat_assumed_intent)")?;
        stmt.query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !cols.iter().any(|c| c == "reminder_sent") {
        db.execute(
            "ALTER TABLE chat_assumed_intent ADD COLUMN reminder_sent INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !cols.iter().any(|c| c == "pending_approved") {
        db.execute(
            "ALTER TABLE chat_assumed_intent ADD COLUMN pending_approved INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
        db.execute(
            "UPDATE chat_assumed_intent SET pending_approved=1
             WHERE pending_message_id IS NOT NULL
               AND EXISTS(SELECT 1 FROM timed_approval_cards WHERE message_id=pending_message_id)",
            [],
        )?;
    }
    // Clear older needs_input markers on delegated tasks that already continued.
    db.execute(
        "DELETE FROM chat_attention
         WHERE kind='needs_input'
           AND EXISTS (
             SELECT 1 FROM messages m
             JOIN chat_assignments cur ON cur.chat_id=m.chat_id AND cur.request_id=m.request_id
             JOIN chat_assignments later
               ON later.chat_id=cur.chat_id AND later.task_id=cur.task_id AND later.reply_id>cur.reply_id
             JOIN messages reply ON reply.id=later.reply_id AND reply.status NOT IN ('queued','skipped')
             WHERE m.id=chat_attention.message_id AND cur.task_id IS NOT NULL
           )",
        [],
    )?;
    Ok(())
}
// Keep each running pass with its task flag and history anchor. A finish
// waiting on storage must be excluded from all three activity indicators.
const CHATS: &str = "SELECT chats.id,chats.title,chats.target,chats.workspace_path,chats.worktree_path,chats.updated_at,
    (SELECT json_group_array(json_array(a.id,t.task_id IS NOT NULL,u.id) ORDER BY a.id) FROM messages a
       LEFT JOIN chat_assignments t USING(chat_id,request_id)
       LEFT JOIN chat_parts p ON p.reply_id=t.reply_id
       LEFT JOIN chat_assignments root ON root.reply_id=p.root_reply
       LEFT JOIN messages u ON u.chat_id=a.chat_id AND u.request_id=coalesce(root.request_id,a.request_id) AND u.role='user'
       WHERE a.chat_id=chats.id AND a.status='running'),
    NOT EXISTS(SELECT 1 FROM disabled_completion_checks WHERE chat_id=chats.id),
    (SELECT config_json FROM chat_loops WHERE chat_id=chats.id),
    ai.enabled,ai.timeout_minutes,ai.pending_message_id,ai.pending_answer,ai.pending_summary,ai.proceed_at,
    (SELECT kind FROM chat_attention WHERE chat_id=chats.id
       ORDER BY CASE kind WHEN 'needs_input' THEN 0 WHEN 'error' THEN 1 ELSE 2 END LIMIT 1),
    coalesce(ai.pending_approved, 0) != 0,
    (SELECT marker FROM chat_unread_markers WHERE chat_id=chats.id),
    EXISTS(SELECT 1 FROM chat_attention WHERE chat_id=chats.id AND kind IN ('unread','error')),
    CASE WHEN EXISTS(SELECT 1 FROM chat_attention WHERE chat_id=chats.id AND kind='needs_input') THEN
      (SELECT json_group_array(json_object(
          'message_id', a.message_id,
          'task_id', t.task_id,
          'tail', substr(m.body, -32768),
          'head', CASE WHEN length(m.body)>32768 THEN substr(m.body,1,32768) END,
          'superseded', EXISTS(
              SELECT 1 FROM messages newer
              JOIN messages reply ON reply.chat_id=newer.chat_id AND reply.request_id=newer.request_id
                AND reply.role='assistant' AND reply.status NOT IN ('queued','skipped')
              WHERE newer.chat_id=a.chat_id AND newer.id>a.message_id AND newer.role='user'
          )
      ))
      FROM (
          SELECT message_id, chat_id FROM chat_attention
          WHERE chat_id=chats.id AND kind='needs_input'
          ORDER BY message_id DESC LIMIT 20
      ) a
      JOIN messages m ON m.id=a.message_id
      LEFT JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id)
    END,
    chats.subagent_target,
    chats.archived != 0,
    (SELECT max(id) FROM messages WHERE chat_id=chats.id)
    FROM chats LEFT JOIN chat_assumed_intent ai ON ai.chat_id=chats.id";

fn truncate_label(raw: &str, max_chars: usize) -> Option<String> {
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (i, ch) in clean.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    Some(out)
}

fn value_requires_approval(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Array(items) => items.iter().any(value_requires_approval),
        serde_json::Value::Object(fields) => {
            fields.get("requires_approval").is_some_and(|v| v != false)
                || fields.values().any(value_requires_approval)
        }
        _ => false,
    }
}

fn plaintext_requires_approval(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(
            word,
            "install"
                | "reinstall"
                | "uninstall"
                | "installation"
                | "deploy"
                | "deployment"
                | "publish"
                | "approval"
                | "approve"
                | "permission"
                | "permissions"
                | "authorize"
                | "authorise"
                | "delete"
                | "push"
                | "commit"
                | "erase"
                | "overwrite"
        )
    }) {
        return true;
    }
    [
        "drop table",
        "drop database",
        "rm -rf",
        "wipe",
        "format disk",
        "destructive",
        "irreversible",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

// Match the two bounded windows checked by the daemon. A long report can
// follow the approval card. Never parse a card across the omitted middle.
fn extract_pending_input_meta(head: Option<&str>, body: &str) -> (Option<String>, bool) {
    let mut blocks = Vec::new();
    for sample in head.into_iter().chain([body]) {
        let mut lines = sample.lines();
        while let Some(line) = lines.next() {
            let trimmed = line.trim();
            if trimmed == "```ace-ui" || trimmed == "```ace-loop" {
                let mut raw = String::new();
                for next in lines.by_ref() {
                    if next.trim() == "```" {
                        break;
                    }
                    raw.push_str(next);
                    raw.push('\n');
                }
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw.trim()) {
                    blocks.push(val);
                }
            }
        }
    }
    let requires_approval = blocks.iter().any(value_requires_approval)
        || (blocks.is_empty() && plaintext_requires_approval(body));
    let interactive = blocks
        .iter()
        .rev()
        .find(|card| match card["kind"].as_str() {
            Some("decision") => card["options"].as_array().is_some_and(|o| !o.is_empty()),
            Some("clarify") => card["questions"].as_array().is_some_and(|q| !q.is_empty()),
            Some("plan") => true,
            _ => false,
        });
    if let Some(card) = interactive {
        let title = card["title"]
            .as_str()
            .and_then(|s| truncate_label(s, 96))
            .or_else(|| {
                if card["kind"] == "clarify" {
                    card["questions"]
                        .as_array()
                        .and_then(|qs| qs.first())
                        .and_then(|q| q["label"].as_str().or_else(|| q["question"].as_str()))
                        .and_then(|s| truncate_label(s, 96))
                } else {
                    None
                }
            });
        return (title, requires_approval);
    }
    let fallback_line = body
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("```"))
        .find(|l| l.contains('?'))
        .or_else(|| {
            body.lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("```"))
        });
    let title = fallback_line.and_then(|line| {
        let stripped: String = line
            .trim_start_matches(['#', '>', '-', '*', ' '])
            .chars()
            .filter(|c| !matches!(c, '*' | '_' | '`'))
            .collect();
        truncate_label(&stripped, 96)
    });
    (title, requires_approval)
}

#[derive(serde::Deserialize)]
struct PendingInputRow {
    message_id: i64,
    task_id: Option<String>,
    head: Option<String>,
    tail: String,
    superseded: i64,
}

fn parse_pending_inputs(raw: Option<String>) -> rusqlite::Result<Vec<PendingInput>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let rows: Vec<PendingInputRow> = serde_json::from_str(&raw).map_err(decode)?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let task_id = row.task_id.map(|t| t.parse().map_err(decode)).transpose()?;
        let (title, requires_approval) = extract_pending_input_meta(row.head.as_deref(), &row.tail);
        items.push(PendingInput {
            message_id: row.message_id,
            task_id,
            title,
            requires_approval,
            superseded: row.superseded != 0,
        });
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.message_id));
    Ok(items)
}

fn decode<E: std::error::Error + Send + Sync + 'static>(e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e))
}
fn chat(r: &Row<'_>, pending: &HashMap<i64, ReplyFinish>) -> rusqlite::Result<Chat> {
    let loop_json: Option<String> = r.get(8)?;
    let loop_config = match loop_json {
        Some(raw) => serde_json::from_str(&raw).ok(),
        None => None,
    };
    let ai_enabled: Option<i64> = r.get(9)?;
    let ai_minutes: Option<i64> = r.get(10)?;
    let assumed_intent = match (ai_enabled, ai_minutes) {
        (Some(enabled), Some(minutes)) => Some(AssumedIntentConfig {
            enabled: enabled != 0,
            timeout_minutes: minutes.clamp(1, 120) as u16,
        }),
        _ => None,
    };
    let pending_clarification = match (
        r.get::<_, Option<i64>>(11)?,
        r.get::<_, Option<String>>(12)?,
        r.get::<_, Option<String>>(13)?,
        r.get::<_, Option<String>>(14)?,
    ) {
        (Some(message_id), Some(recommended_answer), Some(summary), Some(proceed_raw)) => {
            let approved = r.get(16)?;
            proceed_raw
                .parse::<DateTime<Utc>>()
                .ok()
                .map(|proceed_at| PendingClarification {
                    message_id,
                    approved,
                    recommended_answer,
                    summary,
                    proceed_at,
                })
        }
        _ => None,
    };
    let mut passes: Vec<(i64, usize, Option<i64>)> =
        serde_json::from_str(&r.get::<_, String>(6)?).map_err(decode)?;
    passes.retain(|(id, _, _)| !pending.contains_key(id));
    let active_from = passes.iter().filter_map(|p| p.2).min();
    let active_subagents = passes.iter().map(|p| p.1).sum();
    let active_messages: Vec<_> = passes.into_iter().map(|p| p.0).collect();
    let unread_marker = r
        .get::<_, Option<String>>(17)?
        .map(|v| v.parse().map_err(decode))
        .transpose()?;
    let subagent_target = r
        .get::<_, Option<String>>(20)?
        .map(|raw| serde_json::from_str(&raw).map_err(decode))
        .transpose()?;
    Ok(Chat {
        id: r.get::<_, String>(0)?.parse().map_err(decode)?,
        title: r.get(1)?,
        target: serde_json::from_str(&r.get::<_, String>(2)?).map_err(decode)?,
        subagent_target,
        workspace_path: r.get(3)?,
        worktree_path: r.get(4)?,
        updated_at: r.get::<_, String>(5)?.parse().map_err(decode)?,
        active_message: active_messages.first().copied(),
        active_messages,
        active_subagents,
        active_from,
        completion_check: r.get(7)?,
        loop_config,
        assumed_intent,
        pending_clarification,
        pending_inputs: parse_pending_inputs(r.get(19)?)?,
        subagent_approvals: Vec::new(),
        attention: r
            .get::<_, Option<String>>(15)?
            .map(|kind| serde_json::from_value(kind.into()).map_err(decode))
            .transpose()?
            .or(unread_marker.map(|_| ChatAttention::Unread)),
        unread: unread_marker.is_some() || r.get::<_, bool>(18)?,
        unread_marker,
        archived: r.get(21)?,
        last_message_id: r.get(22)?,
    })
}
fn message(r: &Row<'_>) -> rusqlite::Result<ChatMessage> {
    Ok(ChatMessage {
        id: r.get(0)?,
        chat_id: r.get::<_, String>(1)?.parse().map_err(decode)?,
        role: r.get(2)?,
        target: serde_json::from_str(&r.get::<_, String>(3)?).map_err(decode)?,
        text: r.get(4)?,
        status: serde_json::from_value(r.get::<_, String>(5)?.into()).map_err(decode)?,
        unread: r.get(14)?,
        needs_input: r.get(15)?,
        timed_approval: r.get(16)?,
        activity: None,
        adjustment: None,
        error: r.get(6)?,
        created_at: r.get::<_, String>(7)?.parse().map_err(decode)?,
        request_id: r.get::<_, String>(8)?.parse().map_err(decode)?,
        task_id: r
            .get::<_, Option<String>>(9)?
            .map(|v| v.parse().map_err(decode))
            .transpose()?,
        dictated: r.get(10)?,
        reasoning_summary: r.get(11)?,
        task_scope: r.get(12)?,
        progress: r
            .get::<_, Option<String>>(13)?
            .map(|json| serde_json::from_str(&json).map_err(decode))
            .transpose()?,
        failure_verdict: r
            .get::<_, Option<String>>(17)?
            .map(|v| serde_json::from_value(v.into()).map_err(decode))
            .transpose()?,
    })
}

pub(super) struct ReplyFinish {
    status: ReplyStatus,
    error: Option<String>,
    needs_input: bool,
    failure_verdict: Option<FailureVerdict>,
}

impl ReplyFinish {
    fn save(&self, db: &mut Connection, id: i64) -> Result<Option<Uuid>> {
        let Self {
            status,
            ref error,
            needs_input,
            failure_verdict,
        } = *self;
        let value = serde_json::to_value(status)?;
        let verdict_val = failure_verdict.map(serde_json::to_value).transpose()?;
        let tx = db.transaction()?;
        let expected = if status == ReplyStatus::Skipped {
            "queued"
        } else {
            "running"
        };
        let Some(chat_id) = tx
            .query_row(
                "UPDATE messages SET status=?,error=? WHERE id=? AND status=? RETURNING chat_id",
                params![value.as_str(), error, id, expected],
                |r| r.get::<_, String>(0)?.parse::<Uuid>().map_err(decode),
            )
            .optional()?
        else {
            return Ok(None);
        };
        if let Some(ref v) = verdict_val {
            tx.execute(
                "INSERT INTO chat_failure_checks(message_id, verdict) VALUES(?1, ?2)
                 ON CONFLICT(message_id) DO UPDATE SET verdict=excluded.verdict",
                params![id, v.as_str()],
            )?;
        }
        let kind = match status {
            ReplyStatus::Completed if needs_input => Some("needs_input"),
            ReplyStatus::Completed if failure_verdict == Some(FailureVerdict::ConfirmedFailure) => {
                Some("error")
            }
            ReplyStatus::Completed => Some("unread"),
            ReplyStatus::Interrupted | ReplyStatus::Failed => Some("error"),
            _ => None,
        };
        if let Some(kind) = kind {
            tx.execute(
                "INSERT INTO chat_attention SELECT id,chat_id,? FROM messages WHERE id=?",
                params![kind, id],
            )?;
        }
        tx.commit()?;
        Ok(Some(chat_id))
    }
}

impl AceStore {
    pub fn recover_chats(&self) -> Result<()> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        // A queued instruction did not run. Never replay it after a restart.
        tx.execute(
            "UPDATE messages SET status='skipped',error='Update skipped because the host restarted.' WHERE status='queued'",
            [],
        )?;
        tx.execute(
            "INSERT INTO chat_attention SELECT id,chat_id,'error' FROM messages
             WHERE status='running'",
            [],
        )?;
        tx.execute(
            "UPDATE messages SET status='interrupted',error='Daemon restarted'
             WHERE status='running'",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// A late task can finish with a lower id than a reply already on screen.
    /// Only acknowledge the exact results shown, never a high-water mark.
    pub fn mark_read(&self, id: Uuid, messages: &[i64]) -> Result<bool> {
        Ok(self.conn.lock().execute(
            "DELETE FROM chat_attention WHERE chat_id=? AND kind!='needs_input'
             AND message_id IN (SELECT value FROM json_each(?))",
            params![id.to_string(), serde_json::to_string(messages)?],
        )? > 0)
    }
    /// A manual reminder belongs to the chat, even when there are no messages.
    /// Reading the whole chat acknowledges all finished results, never questions.
    pub fn set_chat_unread(&self, id: Uuid, unread: bool) -> Result<bool> {
        let key = id.to_string();
        let mut db = self.conn.lock();
        if unread {
            return Ok(db.execute(
                "INSERT INTO chat_unread_markers(chat_id,marker) VALUES(?,?)
                 ON CONFLICT(chat_id) DO NOTHING",
                params![key, Uuid::new_v4().to_string()],
            )? > 0);
        }
        let tx = db.transaction()?;
        let markers = tx.execute("DELETE FROM chat_unread_markers WHERE chat_id=?", [&key])?;
        let results = tx.execute(
            "DELETE FROM chat_attention WHERE chat_id=? AND kind IN ('unread','error')",
            [&key],
        )?;
        tx.commit()?;
        Ok(markers + results > 0)
    }
    /// A delayed open from another client must leave newer reminders intact.
    pub fn acknowledge_unread_marker(&self, id: Uuid, marker: Uuid) -> Result<bool> {
        Ok(self.conn.lock().execute(
            "DELETE FROM chat_unread_markers WHERE chat_id=? AND marker=?",
            params![id.to_string(), marker.to_string()],
        )? > 0)
    }
    /// Dismiss specific (or all) open `needs_input` markers without touching
    /// unread/error notifications, sidebar ordering, or unrelated countdowns.
    pub fn dismiss_needs_input(&self, id: Uuid, message_ids: Option<&[i64]>) -> Result<bool> {
        let key = id.to_string();
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let pending_msg: Option<i64> = tx
            .query_row(
                "SELECT pending_message_id FROM chat_assumed_intent WHERE chat_id=?",
                [&key],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let (deleted, clear_pending) = match message_ids {
            Some(ids) => {
                let json_ids = serde_json::to_string(ids)?;
                let clear_pending = pending_msg.is_some_and(|mid| ids.contains(&mid));
                let deleted = tx.execute(
                    "DELETE FROM chat_attention WHERE chat_id=? AND kind='needs_input'
                     AND message_id IN (SELECT value FROM json_each(?))",
                    params![key, json_ids],
                )?;
                (deleted, clear_pending)
            }
            None => {
                let clear_pending = match pending_msg {
                    Some(mid) => tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM chat_attention
                         WHERE chat_id=? AND kind='needs_input' AND message_id=?)",
                        params![key, mid],
                        |r| r.get::<_, bool>(0),
                    )?,
                    None => false,
                };
                let deleted = tx.execute(
                    "DELETE FROM chat_attention WHERE chat_id=? AND kind='needs_input'",
                    [&key],
                )?;
                (deleted, clear_pending)
            }
        };
        let mut cleared_timer = 0;
        if clear_pending {
            cleared_timer = tx.execute(
                "UPDATE chat_assumed_intent
                 SET pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL,
                     proceed_at=NULL, reminder_sent=0, pending_approved=0
                 WHERE chat_id=? AND pending_message_id=?",
                params![key, pending_msg],
            )?;
        }
        tx.commit()?;
        Ok(deleted + cleared_timer > 0)
    }
    /// Restore `needs_input` on a completed reply when its Assumed Intent
    /// countdown is cancelled, turned off, or cannot auto-proceed.
    pub fn mark_needs_input(&self, id: Uuid, message_id: i64) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO chat_attention(message_id,chat_id,kind)
             SELECT id, chat_id, 'needs_input' FROM messages
             WHERE id=?1 AND chat_id=?2 AND status='completed'
             ON CONFLICT(message_id) DO UPDATE SET kind='needs_input'",
            params![message_id, id.to_string()],
        )?;
        Ok(())
    }
    pub fn create_chat(&self, c: &Chat) -> Result<()> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        Self::insert_chat(&tx, c)?;
        tx.commit()?;
        Ok(())
    }
    pub(super) fn insert_chat(tx: &Connection, c: &Chat) -> Result<()> {
        let subagent_target = c
            .subagent_target
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        tx.execute(
            "INSERT INTO chats(id,title,target,subagent_target,workspace_path,worktree_path,updated_at,archived) VALUES(?,?,?,?,?,?,?,?)",
            params![
                c.id.to_string(),
                c.title,
                serde_json::to_string(&c.target)?,
                subagent_target,
                c.workspace_path,
                c.worktree_path,
                c.updated_at.to_rfc3339(),
                i64::from(c.archived)
            ],
        )?;
        if !c.completion_check {
            tx.execute(
                "INSERT INTO disabled_completion_checks VALUES(?)",
                [c.id.to_string()],
            )?;
        }
        if let Some(ref lc) = c.loop_config {
            tx.execute(
                "INSERT INTO chat_loops VALUES(?,?)",
                params![c.id.to_string(), serde_json::to_string(lc)?],
            )?;
        }
        if let Some(ref ai) = c.assumed_intent {
            tx.execute(
                "INSERT INTO chat_assumed_intent(chat_id,enabled,timeout_minutes) VALUES(?,?,?)",
                params![
                    c.id.to_string(),
                    i64::from(ai.enabled),
                    i64::from(ai.timeout_minutes.clamp(1, 120))
                ],
            )?;
        }
        Ok(())
    }
    pub fn default_assumed_intent(&self) -> Result<AssumedIntentConfig> {
        let raw: Option<String> = self
            .conn
            .lock()
            .query_row(
                "SELECT value FROM host_prefs WHERE key='default_assumed_intent'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let mut cfg = raw
            .and_then(|v| serde_json::from_str::<AssumedIntentConfig>(&v).ok())
            .unwrap_or_default();
        cfg.timeout_minutes = cfg.timeout_minutes.clamp(1, 120);
        Ok(cfg)
    }
    // Keep the original Antigravity table name for previously saved runs.
    // Only the host may bind a new loop to a chat. Never infer ownership
    // from an editable loop card, folder, or the latest chat in a workspace.
    pub fn bind_loop_context(
        &self,
        loop_id: Uuid,
        chat_id: Uuid,
        target: &ChatTarget,
    ) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO acp_loop_contexts VALUES(?,?,?)",
            params![
                loop_id.to_string(),
                chat_id.to_string(),
                serde_json::to_string(target)?
            ],
        )?;
        Ok(())
    }

    pub fn loop_context(&self, loop_id: Uuid) -> Result<Option<(Uuid, ChatTarget)>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT chat_id,target FROM acp_loop_contexts WHERE loop_id=?",
                [loop_id.to_string()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?.parse().map_err(decode)?,
                        serde_json::from_str(&r.get::<_, String>(1)?).map_err(decode)?,
                    ))
                },
            )
            .optional()?)
    }

    // Store only exact-match digests of explicit taps while learning is on.
    // Neither a provider suggestion nor an expired request enters this table.
    pub fn remember_acp_choice(&self, chat: Uuid, fingerprint: &str, allow: bool) -> Result<()> {
        let id = chat.to_string();
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO acp_choices(chat_id,fingerprint,allowed)
                    SELECT chat_id,?2,?3 FROM chat_assumed_intent WHERE chat_id=?1 AND enabled=1",
            params![id, fingerprint, allow],
        )?;
        tx.execute(
            "DELETE FROM acp_choices WHERE chat_id=?1 AND id NOT IN
                    (SELECT id FROM acp_choices WHERE chat_id=?1 ORDER BY id DESC LIMIT 48)",
            [&id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn acp_preference(&self, chat: Uuid, fingerprint: &str) -> Result<Option<(bool, usize)>> {
        let db = self.conn.lock();
        let mut q = db.prepare(
            "SELECT allowed FROM acp_choices JOIN chat_assumed_intent USING(chat_id)
                    WHERE chat_id=? AND enabled=1 AND fingerprint=? ORDER BY id DESC",
        )?;
        let mut choices = q.query_map(params![chat.to_string(), fingerprint], |row| {
            row.get::<_, bool>(0)
        })?;
        let Some(latest) = choices.next().transpose()? else {
            return Ok(None);
        };
        let mut times = 1;
        for choice in choices {
            if choice? != latest {
                break;
            }
            times += 1;
        }
        Ok((times >= 2).then_some((latest, times)))
    }

    pub fn set_default_assumed_intent(&self, config: &AssumedIntentConfig) -> Result<()> {
        let normalized = AssumedIntentConfig {
            enabled: config.enabled,
            timeout_minutes: config.timeout_minutes.clamp(1, 120),
        };
        self.conn.lock().execute(
            "INSERT INTO host_prefs(key,value) VALUES('default_assumed_intent',?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [serde_json::to_string(&normalized)?],
        )?;
        Ok(())
    }
    pub fn set_assumed_intent(&self, id: Uuid, config: &AssumedIntentConfig) -> Result<()> {
        let conn = self.conn.lock();
        let minutes = i64::from(config.timeout_minutes.clamp(1, 120));
        if config.enabled {
            conn.execute(
                "INSERT INTO chat_assumed_intent(chat_id,enabled,timeout_minutes) VALUES(?,1,?)
                 ON CONFLICT(chat_id) DO UPDATE SET enabled=1, timeout_minutes=excluded.timeout_minutes",
                params![id.to_string(), minutes],
            )?;
        } else {
            conn.execute("DELETE FROM acp_choices WHERE chat_id=?", [id.to_string()])?;
            conn.execute(
                "INSERT INTO chat_assumed_intent(chat_id,enabled,timeout_minutes,pending_message_id,pending_answer,pending_summary,proceed_at,reminder_sent,pending_approved)
                 VALUES(?,0,?,NULL,NULL,NULL,NULL,0,0)
                 ON CONFLICT(chat_id) DO UPDATE SET enabled=0, timeout_minutes=excluded.timeout_minutes,
                 pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL, proceed_at=NULL, reminder_sent=0, pending_approved=0",
                params![id.to_string(), minutes],
            )?;
        }
        Ok(())
    }

    /// A decision submitted from a second device can outlive its attention
    /// marker. Don't let a stale task card steer or clear a newer pass. Main
    /// chat turns and other tasks are independent, even when sent more recently.
    pub fn card_reply(
        &self,
        chat: Uuid,
        reply: i64,
        task: Option<Uuid>,
    ) -> Result<Option<(String, bool)>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT m.body, EXISTS(SELECT 1 FROM chat_attention
              WHERE message_id=m.id AND kind='needs_input')
             FROM messages m JOIN chats c ON c.id=m.chat_id
             LEFT JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
             WHERE c.id=? AND m.id=? AND m.role IN ('assistant','check')
               AND m.status='completed' AND t.task_id IS ?
               AND NOT EXISTS (SELECT 1 FROM chat_assignments newer
                 JOIN messages reply ON reply.id=newer.reply_id AND reply.status NOT IN ('queued','skipped')
                 WHERE newer.chat_id=t.chat_id AND newer.task_id=t.task_id AND newer.reply_id>t.reply_id)",
                params![chat.to_string(), reply, task.map(|id| id.to_string())],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn timed_approval(&self, chat: Uuid, reply: i64) -> Result<bool> {
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM timed_approval_cards t JOIN messages m ON m.id=t.message_id
              WHERE m.chat_id=? AND m.id=?)",
            params![chat.to_string(), reply],
            |r| r.get(0),
        )?)
    }

    pub fn set_pending_clarification(
        &self,
        id: Uuid,
        pending: Option<&PendingClarification>,
    ) -> Result<()> {
        let mut db = self.conn.lock();
        let conn = db.transaction()?;
        if let Some(p) = pending {
            ensure!(
                conn.execute(
                    "UPDATE chat_assumed_intent
                 SET pending_message_id=?, pending_answer=?, pending_summary=?, proceed_at=?,
                     pending_approved=?,
                     reminder_sent=CASE WHEN timeout_minutes <= 5 THEN 1 ELSE 0 END
                 WHERE chat_id=? AND enabled=1 AND pending_message_id IS NULL",
                    params![
                        p.message_id,
                        p.recommended_answer,
                        p.summary,
                        p.proceed_at
                            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                        i64::from(p.approved),
                        id.to_string()
                    ],
                )? == 1,
                "Assumed Intent is off or already counting down"
            );
        } else {
            conn.execute(
                "UPDATE chat_assumed_intent
                 SET pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL, proceed_at=NULL, reminder_sent=0, pending_approved=0
                 WHERE chat_id=?",
                [id.to_string()],
            )?;
        }
        conn.commit()?;
        Ok(())
    }
    /// Extend an active pending clarification's `proceed_at` by `extra` (clamped by `max_cap` from `now`),
    /// and re-arm the 5-minute heads-up reminder.
    pub fn snooze_pending_clarification(
        &self,
        id: Uuid,
        extra: chrono::Duration,
        now: DateTime<Utc>,
        max_cap: chrono::Duration,
    ) -> Result<Option<PendingClarification>> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let row: Option<(i64, String, String, String, bool)> = tx
            .query_row(
                "SELECT pending_message_id, pending_answer, pending_summary, proceed_at,
                        pending_approved != 0
                 FROM chat_assumed_intent
                 WHERE chat_id=? AND enabled=1 AND pending_message_id IS NOT NULL AND proceed_at IS NOT NULL",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((message_id, recommended_answer, summary, proceed_raw, approved)) = row else {
            return Ok(None);
        };
        let current_deadline: DateTime<Utc> = proceed_raw.parse()?;
        let base = current_deadline.max(now);
        let next_deadline = (base + extra).min(now + max_cap);
        tx.execute(
            "UPDATE chat_assumed_intent
             SET proceed_at=?, reminder_sent=0
             WHERE chat_id=?",
            params![
                next_deadline.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                id.to_string()
            ],
        )?;
        tx.commit()?;
        Ok(Some(PendingClarification {
            message_id,
            approved,
            recommended_answer,
            summary,
            proceed_at: next_deadline,
        }))
    }
    /// Atomically claim any pending clarifications eligible for a heads-up reminder
    /// (`reminder_sent == 0`, and `now < proceed_at <= now + lead`).
    pub fn take_due_reminders(
        &self,
        now: DateTime<Utc>,
        lead: chrono::Duration,
    ) -> Result<Vec<(Uuid, PendingClarification)>> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let now_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let cutoff_str = (now + lead).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut due = Vec::new();
        {
            let mut q = tx.prepare(
                "SELECT ai.chat_id, ai.pending_message_id, ai.pending_answer, ai.pending_summary, ai.proceed_at,
                        ai.pending_approved != 0
                 FROM chat_assumed_intent ai
                 JOIN chats c ON c.id = ai.chat_id
                 WHERE c.archived=0 AND ai.enabled=1 AND ai.reminder_sent=0
                   AND ai.pending_message_id IS NOT NULL AND ai.proceed_at IS NOT NULL
                   AND ai.proceed_at > ?1 AND ai.proceed_at <= ?2",
            )?;
            let mut rows = q.query(params![&now_str, &cutoff_str])?;
            while let Some(r) = rows.next()? {
                let chat_id: Uuid = r.get::<_, String>(0)?.parse()?;
                let proceed_at: DateTime<Utc> = r.get::<_, String>(4)?.parse()?;
                due.push((
                    chat_id,
                    PendingClarification {
                        message_id: r.get(1)?,
                        approved: r.get(5)?,
                        recommended_answer: r.get(2)?,
                        summary: r.get(3)?,
                        proceed_at,
                    },
                ));
            }
        }
        for (chat_id, _) in &due {
            tx.execute(
                "UPDATE chat_assumed_intent SET reminder_sent=1 WHERE chat_id=?",
                [chat_id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(due)
    }
    /// Atomically claim and clear any pending clarifications whose `proceed_at <= now`.
    pub fn take_due_clarifications(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<(Uuid, PendingClarification)>> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let now_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut due = Vec::new();
        {
            let mut q = tx.prepare(
                "SELECT ai.chat_id, ai.pending_message_id, ai.pending_answer, ai.pending_summary, ai.proceed_at,
                        ai.pending_approved != 0
                 FROM chat_assumed_intent ai
                 JOIN chats c ON c.id = ai.chat_id
                 WHERE c.archived=0 AND ai.enabled=1 AND ai.pending_message_id IS NOT NULL
                   AND ai.proceed_at IS NOT NULL AND ai.proceed_at <= ?",
            )?;
            let mut rows = q.query([&now_str])?;
            while let Some(r) = rows.next()? {
                let chat_id: Uuid = r.get::<_, String>(0)?.parse()?;
                let proceed_at: DateTime<Utc> = r.get::<_, String>(4)?.parse()?;
                due.push((
                    chat_id,
                    PendingClarification {
                        message_id: r.get(1)?,
                        approved: r.get(5)?,
                        recommended_answer: r.get(2)?,
                        summary: r.get(3)?,
                        proceed_at,
                    },
                ));
            }
        }
        for (chat_id, _) in &due {
            tx.execute(
                "UPDATE chat_assumed_intent
                 SET pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL, proceed_at=NULL, reminder_sent=0, pending_approved=0
                 WHERE chat_id=?",
                [chat_id.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(due)
    }
    pub fn set_chat_loop(&self, id: Uuid, config: Option<&ChatLoopConfig>) -> Result<()> {
        let conn = self.conn.lock();
        if let Some(lc) = config {
            conn.execute(
                "INSERT INTO chat_loops VALUES(?,?) ON CONFLICT(chat_id) DO UPDATE SET config_json=excluded.config_json",
                params![id.to_string(), serde_json::to_string(lc)?],
            )?;
        } else {
            conn.execute("DELETE FROM chat_loops WHERE chat_id=?", [id.to_string()])?;
        }
        Ok(())
    }
    pub fn set_completion_check(&self, id: Uuid, enabled: bool) -> Result<()> {
        self.conn.lock().execute(
            if enabled {
                "DELETE FROM disabled_completion_checks WHERE chat_id=?"
            } else {
                "INSERT OR IGNORE INTO disabled_completion_checks VALUES(?)"
            },
            [id.to_string()],
        )?;
        Ok(())
    }

    /// Transition directly from a completed answer to its one allowed follow-up.
    /// A reader never sees a gap with no running message between the two.
    pub fn begin_completion_check(&self, reply: i64) -> Result<(i64, String)> {
        self.begin_completion_check_with_target(reply, None)
    }

    pub fn begin_completion_check_with_target(
        &self,
        reply: i64,
        check_target: Option<&ChatTarget>,
    ) -> Result<(i64, String)> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let (tail, truncated): (String, bool) = tx.query_row(
            "UPDATE messages SET status='completed' WHERE id=? AND status='running' AND role='assistant'
             RETURNING substr(body,-4096), length(body)>4096",
            [reply], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let target_override = check_target.map(serde_json::to_string).transpose()?;
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,status,created_at,request_id)
            SELECT chat_id,'check',coalesce(?1, target),'running',?2,request_id FROM messages WHERE id=?3",
            params![target_override, Utc::now().to_rfc3339(), reply],
        )?;
        let check = tx.last_insert_rowid();
        tx.commit()?;
        let tail = if truncated {
            tail
        } else {
            concise_reply(&tail).into_owned()
        };
        Ok((check, tail))
    }

    /// Transition directly from a failed subagent pass to its post-failure
    /// completion check. Records the failure on the worker message without
    /// setting unresolved error attention while recovery/verification runs.
    pub fn begin_failure_check_with_target(
        &self,
        reply: i64,
        error: &str,
        check_target: Option<&ChatTarget>,
    ) -> Result<(i64, String)> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let (tail, truncated): (String, bool) = tx.query_row(
            "UPDATE messages SET status='failed', error=?1 WHERE id=?2 AND status='running' AND role='assistant'
             RETURNING substr(body,-4096), length(body)>4096",
            params![error, reply],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let target_override = check_target.map(serde_json::to_string).transpose()?;
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,status,created_at,request_id)
            SELECT chat_id,'check',coalesce(?1, target),'running',?2,request_id FROM messages WHERE id=?3",
            params![target_override, Utc::now().to_rfc3339(), reply],
        )?;
        let check = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_failure_checks(message_id, verdict) VALUES(?1, 'checking')",
            [check],
        )?;
        tx.commit()?;
        let tail = if truncated {
            tail
        } else {
            concise_reply(&tail).into_owned()
        };
        Ok((check, tail))
    }

    /// Record an orchestrator answer for a subagent's running question/blocker
    /// and atomically open the next running subagent pass on the same `task_id`.
    pub fn continue_task_with_orchestrator(
        &self,
        chat: Uuid,
        reply: i64,
        task: Uuid,
        orchestrator_target: &ChatTarget,
        worker_target: &ChatTarget,
        answer: &str,
    ) -> Result<(i64, i64)> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let chat_key = chat.to_string();
        let task_key = task.to_string();
        let (prev_req, dictated): (String, bool) = tx.query_row(
            "SELECT m.request_id, t.dictated
             FROM messages m
             JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
             WHERE m.id=?1 AND m.chat_id=?2 AND m.role='assistant' AND m.status='running' AND t.task_id=?3",
            params![reply, chat_key, task_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            tx.execute(
                "UPDATE messages SET status='completed' WHERE id=?1 AND chat_id=?2 AND status='running' AND role='assistant'",
                params![reply, chat_key],
            )? == 1,
            "Subagent reply is no longer running"
        );
        let now = Utc::now().to_rfc3339();
        let orch_json = serde_json::to_string(orchestrator_target)?;
        let worker_json = serde_json::to_string(worker_target)?;
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'orchestrator',?2,?3,'completed',?4,?5)",
            params![chat_key, orch_json, answer, now, prev_req],
        )?;
        let orch_msg_id = tx.last_insert_rowid();
        let (root_reply, scope): (i64, String) = tx
            .query_row(
                "SELECT root_reply, scope FROM chat_parts WHERE reply_id=?1",
                [reply],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((reply, String::new()));
        let next_req = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'assistant',?2,'','running',?3,?4)",
            params![chat_key, worker_json, now, next_req],
        )?;
        let next_reply = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated) VALUES(?1,?2,?3,?4,?5)",
            params![chat_key, next_req, task_key, next_reply, dictated],
        )?;
        tx.execute(
            "INSERT INTO chat_parts(reply_id,root_reply,scope) VALUES(?1,?2,?3)",
            params![next_reply, root_reply, scope],
        )?;
        tx.execute(
            "UPDATE chats SET updated_at=?1 WHERE id=?2",
            params![now, chat_key],
        )?;
        tx.commit()?;
        Ok((orch_msg_id, next_reply))
    }

    /// Record a subagent pass failure, insert an orchestrator failover handoff
    /// message, and atomically open the next running subagent pass on the same
    /// `task_id` with an alternate target (without setting unresolved error
    /// attention while automatic recovery is underway).
    #[allow(clippy::too_many_arguments)]
    pub fn continue_task_after_failure(
        &self,
        chat: Uuid,
        reply: i64,
        task: Uuid,
        error: &str,
        orchestrator_target: &ChatTarget,
        worker_target: &ChatTarget,
        handoff_note: &str,
    ) -> Result<(i64, i64)> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let chat_key = chat.to_string();
        let task_key = task.to_string();
        let (prev_req, dictated): (String, bool) = tx.query_row(
            "SELECT m.request_id, t.dictated
             FROM messages m
             JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
             WHERE m.id=?1 AND m.chat_id=?2 AND m.role='assistant' AND m.status='running' AND t.task_id=?3",
            params![reply, chat_key, task_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            tx.execute(
                "UPDATE messages SET status='failed', error=?1 WHERE id=?2 AND chat_id=?3 AND status='running' AND role='assistant'",
                params![error, reply, chat_key],
            )? == 1,
            "Subagent reply is no longer running"
        );
        let now = Utc::now().to_rfc3339();
        let orch_json = serde_json::to_string(orchestrator_target)?;
        let worker_json = serde_json::to_string(worker_target)?;
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'orchestrator',?2,?3,'completed',?4,?5)",
            params![chat_key, orch_json, handoff_note, now, prev_req],
        )?;
        let orch_msg_id = tx.last_insert_rowid();
        let (root_reply, scope): (i64, String) = tx
            .query_row(
                "SELECT root_reply, scope FROM chat_parts WHERE reply_id=?1",
                [reply],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((reply, String::new()));
        let next_req = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'assistant',?2,'','running',?3,?4)",
            params![chat_key, worker_json, now, next_req],
        )?;
        let next_reply = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated) VALUES(?1,?2,?3,?4,?5)",
            params![chat_key, next_req, task_key, next_reply, dictated],
        )?;
        tx.execute(
            "INSERT INTO chat_parts(reply_id,root_reply,scope) VALUES(?1,?2,?3)",
            params![next_reply, root_reply, scope],
        )?;
        tx.execute(
            "UPDATE chats SET updated_at=?1 WHERE id=?2",
            params![now, chat_key],
        )?;
        tx.commit()?;
        Ok((orch_msg_id, next_reply))
    }

    /// Hand off a currently running subagent pass (during a live orchestrator
    /// consultation) to a different target: mark the current pass `adjusted`,
    /// record the orchestrator handoff message, and open the new running pass
    /// on the same `task_id`.
    pub fn handoff_running_task_with_orchestrator(
        &self,
        chat: Uuid,
        reply: i64,
        task: Uuid,
        orchestrator_target: &ChatTarget,
        worker_target: &ChatTarget,
        handoff_note: &str,
    ) -> Result<(i64, i64)> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let chat_key = chat.to_string();
        let task_key = task.to_string();
        let (prev_req, dictated): (String, bool) = tx.query_row(
            "SELECT m.request_id, t.dictated
             FROM messages m
             JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
             WHERE m.id=?1 AND m.chat_id=?2 AND m.role='assistant' AND m.status='running' AND t.task_id=?3",
            params![reply, chat_key, task_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            tx.execute(
                "UPDATE messages SET status='adjusted' WHERE id=?1 AND chat_id=?2 AND status='running' AND role='assistant'",
                params![reply, chat_key],
            )? == 1,
            "Subagent reply is no longer running"
        );
        let now = Utc::now().to_rfc3339();
        let orch_json = serde_json::to_string(orchestrator_target)?;
        let worker_json = serde_json::to_string(worker_target)?;
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'orchestrator',?2,?3,'completed',?4,?5)",
            params![chat_key, orch_json, handoff_note, now, prev_req],
        )?;
        let orch_msg_id = tx.last_insert_rowid();
        let (root_reply, scope): (i64, String) = tx
            .query_row(
                "SELECT root_reply, scope FROM chat_parts WHERE reply_id=?1",
                [reply],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((reply, String::new()));
        let next_req = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'assistant',?2,'','running',?3,?4)",
            params![chat_key, worker_json, now, next_req],
        )?;
        let next_reply = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated) VALUES(?1,?2,?3,?4,?5)",
            params![chat_key, next_req, task_key, next_reply, dictated],
        )?;
        tx.execute(
            "INSERT INTO chat_parts(reply_id,root_reply,scope) VALUES(?1,?2,?3)",
            params![next_reply, root_reply, scope],
        )?;
        tx.execute(
            "UPDATE chats SET updated_at=?1 WHERE id=?2",
            params![now, chat_key],
        )?;
        tx.commit()?;
        Ok((orch_msg_id, next_reply))
    }

    /// Complete an orchestrator Auto-check that requested follow-up work and
    /// atomically start the subagent's continuation pass on the same `task_id`.
    pub fn continue_task_after_check(
        &self,
        chat: Uuid,
        check_id: i64,
        task: Uuid,
        worker_target: &ChatTarget,
        review_note: &str,
    ) -> Result<i64> {
        self.continue_after_check(chat, check_id, Some(task), worker_target, review_note)
    }

    /// Complete a completion or failure check that requested follow-up work and
    /// atomically start the continuation pass (supporting both delegated tasks
    /// and direct main-chat turns).
    pub fn continue_after_check(
        &self,
        chat: Uuid,
        check_id: i64,
        task: Option<Uuid>,
        worker_target: &ChatTarget,
        review_note: &str,
    ) -> Result<i64> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let chat_key = chat.to_string();
        let task_key = task.map(|t| t.to_string());
        let (prev_reply, dictated): (i64, bool) = if let Some(ref tk) = task_key {
            tx.query_row(
                "SELECT t.reply_id, t.dictated
                 FROM messages m
                 JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                 WHERE m.id=?1 AND m.chat_id=?2 AND m.role='check' AND m.status='running' AND t.task_id=?3",
                params![check_id, chat_key, tk],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        } else {
            tx.query_row(
                "SELECT t.reply_id, t.dictated
                 FROM messages m
                 JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                 WHERE m.id=?1 AND m.chat_id=?2 AND m.role='check' AND m.status='running' AND t.task_id IS NULL",
                params![check_id, chat_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        };
        ensure!(
            tx.execute(
                "UPDATE messages SET body=?1, status='completed' WHERE id=?2 AND chat_id=?3 AND status='running' AND role='check'",
                params![review_note, check_id, chat_key],
            )? == 1,
            "Completion check is no longer running"
        );
        tx.execute(
            "UPDATE chat_failure_checks SET verdict='retrying' WHERE message_id=?1",
            [check_id],
        )?;
        let (root_reply, scope): (i64, String) = tx
            .query_row(
                "SELECT root_reply, scope FROM chat_parts WHERE reply_id=?1",
                [prev_reply],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((prev_reply, String::new()));
        let now = Utc::now().to_rfc3339();
        let worker_json = serde_json::to_string(worker_target)?;
        let next_req = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id)
             VALUES(?1,'assistant',?2,'','running',?3,?4)",
            params![chat_key, worker_json, now, next_req],
        )?;
        let next_reply = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated) VALUES(?1,?2,?3,?4,?5)",
            params![chat_key, next_req, task_key, next_reply, dictated],
        )?;
        tx.execute(
            "INSERT INTO chat_parts(reply_id,root_reply,scope) VALUES(?1,?2,?3)",
            params![next_reply, root_reply, scope],
        )?;
        tx.execute(
            "UPDATE chats SET updated_at=?1 WHERE id=?2",
            params![now, chat_key],
        )?;
        tx.commit()?;
        Ok(next_reply)
    }
    pub fn chats(&self, offset: u32, workspace_id: Option<i64>) -> Result<Vec<Chat>> {
        self.chats_filtered(offset, workspace_id, ChatArchiveFilter::Active)
    }
    pub fn chats_filtered(
        &self,
        offset: u32,
        workspace_id: Option<i64>,
        filter: ChatArchiveFilter,
    ) -> Result<Vec<Chat>> {
        let db = self.conn.lock();
        let archive_clause = match filter {
            ChatArchiveFilter::Active => {
                "AND chats.archived=0 AND chats.id NOT IN (SELECT chat_id FROM archived_schedule_chats)"
            }
            ChatArchiveFilter::Archived => "AND chats.archived=1",
            ChatArchiveFilter::All => {
                "AND (chats.archived=1 OR chats.id NOT IN (SELECT chat_id FROM archived_schedule_chats))"
            }
        };
        let mut q = db.prepare(&format!(
            "{CHATS} WHERE coalesce(chats.worktree_path,chats.workspace_path) IN
            (SELECT path FROM workspaces WHERE archived=0 AND (?1 IS NULL OR id=?1))
             {archive_clause}
             ORDER BY chats.updated_at DESC,chats.id LIMIT 50 OFFSET ?2"
        ))?;
        let pending = self.pending_finishes.lock();
        Ok(
            q.query_map(params![workspace_id, offset], |row| chat(row, &pending))?
                .collect::<rusqlite::Result<_>>()?,
        )
    }
    /// Archive or restore a context while keeping its transcript, tasks and files.
    /// Archiving cancels any pending Assumed Intent countdown and pauses attached schedules.
    pub fn set_chat_archived(&self, id: Uuid, archived: bool) -> Result<ArchiveChatOutcome> {
        let key = id.to_string();
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        if archived {
            let running: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE chat_id=? AND status IN ('running','queued'))",
                [&key],
                |r| r.get(0),
            )?;
            ensure!(
                !running,
                "Finish or stop running tasks before archiving this context."
            );
            let changed = tx.execute(
                "UPDATE chats SET archived=1 WHERE id=? AND archived=0",
                [&key],
            )? == 1;
            tx.execute(
                "UPDATE chat_assumed_intent
                 SET pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL,
                     proceed_at=NULL, reminder_sent=0, pending_approved=0
                 WHERE chat_id=?",
                [&key],
            )?;
            let mut schedules_paused = false;
            let attached: Vec<super::Schedule> = {
                let mut stmt = tx.prepare("SELECT data FROM schedules WHERE chat_id=?")?;
                let mut rows = stmt.query([&key])?;
                let mut list = Vec::new();
                while let Some(row) = rows.next()? {
                    list.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
                }
                list
            };
            for mut job in attached {
                if job.run_now || (!job.paused && job.next_run.is_some()) {
                    let previous = job.revision;
                    job.revision += 1;
                    job.run_now = false;
                    if job.next_run.is_some() {
                        job.paused = true;
                    }
                    if tx.execute(
                        "UPDATE schedules SET revision=?,due_ms=?,data=? WHERE id=? AND revision=?",
                        params![
                            job.revision,
                            job.due_ms(),
                            serde_json::to_string(&job)?,
                            job.id.to_string(),
                            previous
                        ],
                    )? == 1
                    {
                        schedules_paused = true;
                    }
                }
            }
            tx.commit()?;
            Ok(ArchiveChatOutcome {
                changed,
                schedules_paused,
                schedule_run_restored: false,
            })
        } else {
            let changed = tx.execute(
                "UPDATE chats SET archived=0 WHERE id=? AND archived=1",
                [&key],
            )? == 1;
            let schedule_run_restored = tx.execute(
                "UPDATE schedule_runs SET archive=0 WHERE chat_id=? AND archive=1",
                [&key],
            )? > 0;
            tx.commit()?;
            Ok(ArchiveChatOutcome {
                changed,
                schedules_paused: false,
                schedule_run_restored,
            })
        }
    }
    pub fn chat(&self, id: Uuid) -> Result<Option<Chat>> {
        let db = self.conn.lock();
        let pending = self.pending_finishes.lock();
        Ok(db
            .query_row(
                &format!("{CHATS} WHERE chats.id=?"),
                [id.to_string()],
                |row| chat(row, &pending),
            )
            .optional()?)
    }
    /// Keep the chat ID (including its messages, task assignments and preferences).
    /// Register a new destination and change the context's location atomically.
    pub fn move_scratch_chat(
        &self,
        id: Uuid,
        scratch: &str,
        destination: &str,
        new_name: Option<&str>,
    ) -> Result<Option<Chat>> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        if let Some(name) = new_name
            && tx.execute(
                "INSERT OR IGNORE INTO workspaces(path,root,name) VALUES (?1,?1,?2)",
                params![destination, name],
            )? == 0
        {
            return Ok(None);
        }
        let key = id.to_string();
        let changed = tx.execute(
            "UPDATE chats SET workspace_path=w.root,
                 worktree_path=CASE WHEN w.root<>w.path THEN w.path END, updated_at=?1
             FROM workspaces w
             WHERE chats.id=?2 AND chats.archived=0 AND chats.workspace_path=?3 AND chats.worktree_path IS NULL
               AND w.path=?4 AND w.path<>?3 AND w.archived=0
               AND NOT EXISTS(SELECT 1 FROM messages WHERE chat_id=?2 AND status IN ('running','queued'))
               AND NOT EXISTS(SELECT 1 FROM chat_assumed_intent WHERE chat_id=?2 AND pending_message_id IS NOT NULL)",
            params![Utc::now().to_rfc3339(), key, scratch, destination],
        )?;
        if changed != 1 {
            return Ok(None);
        }
        let moved = tx.query_row(&format!("{CHATS} WHERE chats.id=?"), [key], |row| {
            chat(row, &self.pending_finishes.lock())
        })?;
        tx.commit()?;
        Ok(Some(moved))
    }
    // Renaming is metadata only. Keep the chat's position in paged history.
    pub fn rename_chat(&self, id: Uuid, previous: &str, title: &str) -> Result<bool> {
        Ok(self.conn.lock().execute(
            "UPDATE chats SET title=? WHERE id=? AND title=?",
            params![title, id.to_string(), previous],
        )? == 1)
    }
    pub fn set_chat_target(&self, id: Uuid, target: &ChatTarget) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE chats SET target=?,updated_at=? WHERE id=?",
            params![
                serde_json::to_string(target)?,
                Utc::now().to_rfc3339(),
                id.to_string()
            ],
        )?;
        Ok(())
    }
    pub fn set_chat_subagent_target(&self, id: Uuid, target: Option<&ChatTarget>) -> Result<()> {
        let json = target.map(serde_json::to_string).transpose()?;
        self.conn.lock().execute(
            "UPDATE chats SET subagent_target=? WHERE id=?",
            params![json, id.to_string()],
        )?;
        Ok(())
    }
    pub fn messages(&self, id: Uuid, before: Option<i64>) -> Result<Vec<ChatMessage>> {
        self.message_page(id, before, None)
    }
    /// Resolve a file link against the stored message and its actual checkout.
    pub fn link_context(&self, chat: Uuid, message: i64) -> Result<Option<(String, String, bool)>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT coalesce(c.worktree_path,c.workspace_path), m.body, m.role='user'
                 FROM messages m JOIN chats c ON c.id=m.chat_id
                 WHERE c.id=?1 AND m.id=?2 AND m.status='completed'",
                params![chat.to_string(), message],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    }
    /// Read goals independently of scrollback. Keep the first assignment's
    /// scope even when later turns only say "yes" or change the instructions.
    pub fn context_tasks(
        &self,
        id: Uuid,
        before: Option<i64>,
        task: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<ContextTask>> {
        let db = self.conn.lock();
        // The first page includes older live work and unanswered questions.
        // The cursor still follows chronological order, so these rows can
        // safely be merged by task ID when paging through completed work.
        let mut q = db.prepare(
            "WITH tasks AS (
                SELECT t.task_id, min(t.reply_id) first_id, max(m.id) latest_id
                FROM chat_assignments t JOIN messages m USING(chat_id,request_id)
                WHERE t.chat_id=?1 AND t.task_id IS NOT NULL AND (?2 IS NULL OR t.task_id=?2)
                  AND m.role!='user' AND m.status NOT IN ('queued','skipped')
                GROUP BY t.task_id
            ), recent AS (
                SELECT latest_id FROM tasks WHERE ?3 IS NULL OR latest_id<?3
                ORDER BY latest_id DESC LIMIT ?4
            )
            SELECT t.task_id, substr(coalesce(nullif(p.scope,''),u.body),1,320), u.id,
                   m.id,m.role,m.status,m.created_at,m.target,
                   (a.message_id IS NOT NULL OR ai.pending_message_id IS NOT NULL) waiting,
                   fc.verdict
            FROM tasks t JOIN messages m ON m.id=t.latest_id AND m.chat_id=?1
            JOIN chat_assignments first ON first.reply_id=t.first_id
            LEFT JOIN chat_parts p ON p.reply_id=first.reply_id
            LEFT JOIN chat_assignments root ON root.reply_id=p.root_reply
            JOIN messages u ON u.chat_id=?1 AND u.request_id=coalesce(root.request_id,first.request_id) AND u.role='user'
            LEFT JOIN chat_attention a ON a.message_id=m.id AND a.kind='needs_input'
            LEFT JOIN chat_assumed_intent ai ON ai.chat_id=?1 AND ai.pending_message_id=m.id
            LEFT JOIN chat_failure_checks fc ON fc.message_id=m.id
            WHERE m.id IN recent OR (?3 IS NULL AND (m.status='running' OR waiting))
            ORDER BY m.id DESC",
        )?;
        let rows = q.query_map(
            params![id.to_string(), task.map(|v| v.to_string()), before, limit],
            |r| {
                Ok(ContextTask {
                    chat_id: id,
                    task_id: r.get::<_, String>(0)?.parse().map_err(decode)?,
                    goal: r.get(1)?,
                    goal_message_id: r.get(2)?,
                    id: r.get(3)?,
                    role: r.get(4)?,
                    status: serde_json::from_value(r.get::<_, String>(5)?.into())
                        .map_err(decode)?,
                    created_at: r.get::<_, String>(6)?.parse().map_err(decode)?,
                    target: serde_json::from_str(&r.get::<_, String>(7)?).map_err(decode)?,
                    needs_input: r.get(8)?,
                    failure_verdict: r
                        .get::<_, Option<String>>(9)?
                        .map(|v| serde_json::from_value(v.into()).map_err(decode))
                        .transpose()?,
                })
            },
        )?;
        let mut tasks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let pending = self.pending_finishes.lock();
        for task in &mut tasks {
            if task.status == ReplyStatus::Running
                && let Some(finish) = pending.get(&task.id)
            {
                task.status = finish.status;
                task.failure_verdict = finish.failure_verdict;
            }
        }
        Ok(tasks)
    }

    pub fn message_page(
        &self,
        id: Uuid,
        before: Option<i64>,
        request: Option<Uuid>,
    ) -> Result<Vec<ChatMessage>> {
        self.filtered_messages(id, before, request, None)
    }

    pub fn filtered_messages(
        &self,
        id: Uuid,
        before: Option<i64>,
        request: Option<Uuid>,
        task: Option<Uuid>,
    ) -> Result<Vec<ChatMessage>> {
        self.filtered_messages_window(id, before, None, request, task)
    }

    /// Fetch messages in a chat, optionally constrained to `id < before` and/or `id > after`.
    /// When `after` is supplied without `before` or `request`, returns up to the 30 newest
    /// messages strictly after `after` (ascending order), enabling incremental client sync.
    pub fn filtered_messages_window(
        &self,
        id: Uuid,
        before: Option<i64>,
        after: Option<i64>,
        request: Option<Uuid>,
        task: Option<Uuid>,
    ) -> Result<Vec<ChatMessage>> {
        let db = self.conn.lock();
        // A request lookup must include all four workers, each with up to
        // four answer/check pairs, and the original user message (33 rows).
        let limit = if request.is_some() { 40 } else { 30 };
        let mut q = db.prepare(
            "SELECT m.id,m.chat_id,m.role,m.target,m.body,m.status,m.error,m.created_at,
                      coalesce(root.request_id,m.request_id),
                      CASE WHEN m.role!='user' OR p.reply_id IS NULL THEN t.task_id END,
                      m.role='user' AND coalesce(t.dictated,0), s.summary,
                      CASE WHEN m.role!='user' THEN NULLIF(p.scope,'') END, progress.progress,
                      EXISTS(SELECT 1 FROM chat_attention WHERE message_id=m.id AND kind!='needs_input'),
                      EXISTS(SELECT 1 FROM chat_attention WHERE message_id=m.id AND kind='needs_input'),
                      EXISTS(SELECT 1 FROM timed_approval_cards WHERE message_id=m.id),
                      fc.verdict
                      FROM messages m LEFT JOIN chat_assignments t USING(chat_id,request_id)
                      LEFT JOIN chat_parts p ON p.reply_id=t.reply_id
                      LEFT JOIN chat_assignments root ON root.reply_id=p.root_reply
                      LEFT JOIN chat_summaries s ON s.message_id=m.id
                      LEFT JOIN chat_progress progress ON progress.message_id=m.id
                      LEFT JOIN chat_failure_checks fc ON fc.message_id=m.id
                      WHERE m.chat_id=?1 AND m.id<?2 AND (?6 IS NULL OR m.id>?6)
                      AND (?3 IS NULL OR coalesce(root.request_id,m.request_id)=?3)
                      AND (?5 IS NULL OR (t.task_id=?5 AND (m.role!='user' OR p.reply_id IS NULL)))
                      ORDER BY m.id DESC LIMIT ?4",
        )?;
        let mut rows = q
            .query_map(
                params![
                    id.to_string(),
                    before.unwrap_or(i64::MAX),
                    request.map(|r| r.to_string()),
                    limit,
                    task.map(|t| t.to_string()),
                    after,
                ],
                message,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        let pending = self.pending_finishes.lock();
        for msg in &mut rows {
            if matches!(msg.status, ReplyStatus::Running | ReplyStatus::Queued)
                && let Some(finish) = pending.get(&msg.id)
            {
                msg.status = finish.status;
                msg.error.clone_from(&finish.error);
                msg.failure_verdict = finish.failure_verdict;
            }
        }
        Ok(rows)
    }
    /// Return the newest completed exchanges, never materialising the entire transcript.
    pub fn context(&self, id: Uuid) -> Result<String> {
        self.task_context(id, None)
    }
    /// A worker inherits the parent's completed exchanges at dispatch. On
    /// resumption it also sees its own work, but no later sibling exchanges.
    pub fn task_context(&self, id: Uuid, task: Option<Uuid>) -> Result<String> {
        self.context_before(id, task, i64::MAX)
    }
    // Keep the same visibility boundary for the transcript and Assumed Intent.
    const VISIBLE_EXCHANGES: &str = "
            FROM messages a
            LEFT JOIN chat_parts p ON p.reply_id=a.id
            LEFT JOIN chat_assignments root ON root.reply_id=p.root_reply
            JOIN messages u ON a.chat_id=u.chat_id AND coalesce(root.request_id,a.request_id)=u.request_id AND u.role='user'
            LEFT JOIN messages c ON c.chat_id=a.chat_id AND c.request_id=a.request_id AND c.role='check' AND c.id<?3
            LEFT JOIN messages o ON o.chat_id=a.chat_id AND o.request_id=a.request_id AND o.role='orchestrator' AND o.status='completed' AND o.id<?3
            LEFT JOIN chat_assignments t ON t.reply_id=a.id
            WHERE a.chat_id=?1 AND a.id<?3 AND a.role='assistant'
            AND (a.status='completed' OR (a.status='failed' AND c.status='completed') OR (t.task_id=?2 AND a.status IN ('adjusted','interrupted','failed','stopped')))
            AND (?2 IS NULL OR t.task_id=?2 OR (a.id < (
                SELECT min(coalesce(part.root_reply,own.reply_id)) FROM chat_assignments own
                LEFT JOIN chat_parts part ON part.reply_id=own.reply_id WHERE own.chat_id=?1 AND own.task_id=?2
            ) AND NOT EXISTS (SELECT 1 FROM task_exclusions e WHERE e.task_id=?2 AND e.reply_id=a.id)))
            ";

    /// Newest first. Skip oversized inputs rather than acting on a partial
    /// instruction. Only the last pass of an orchestrated exchange can receive
    /// a real user selection. Keep split siblings distinct.
    pub fn intent_history(
        &self,
        id: Uuid,
        task: Option<Uuid>,
        before: i64,
    ) -> Result<Vec<IntentTurn>> {
        let db = self.conn.lock();
        let mut q = db.prepare(&format!(
            "SELECT u.id,t.task_id,
             CASE WHEN length(coalesce(NULLIF(p.scope,''),u.body))<=1024 THEN coalesce(NULLIF(p.scope,''),u.body) ELSE '' END,
             substr(a.body,-4096)
             {} AND a.status='completed'
             AND NOT EXISTS (
                 SELECT 1 FROM chat_assignments n JOIN chat_parts part ON part.reply_id=n.reply_id
                 WHERE n.chat_id=a.chat_id AND n.task_id=t.task_id AND n.reply_id>a.id AND n.reply_id<?3
                   AND part.root_reply=coalesce(p.root_reply,a.id)
             ) ORDER BY a.id DESC LIMIT 48",
            Self::VISIBLE_EXCHANGES
        ))?;
        let rows = q.query_map(
            params![id.to_string(), task.map(|t| t.to_string()), before],
            |r| {
                Ok(IntentTurn {
                    user_id: r.get(0)?,
                    task: r.get(1)?,
                    request: r.get(2)?,
                    reply_tail: r.get(3)?,
                })
            },
        )?;
        let mut turns = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        // A late continuation still belongs to the earlier user's choice.
        turns.sort_by_key(|turn| std::cmp::Reverse(turn.user_id));
        Ok(turns)
    }

    pub fn context_before(&self, id: Uuid, task: Option<Uuid>, before: i64) -> Result<String> {
        self.context_before_budget(id, task, before, 32768)
    }

    pub fn context_before_budget(
        &self,
        id: Uuid,
        task: Option<Uuid>,
        before: i64,
        max_bytes: usize,
    ) -> Result<String> {
        let db = self.conn.lock();
        let chat = id.to_string();
        let task = task.map(|t| t.to_string());
        let goal_cap = (max_bytes / 4).clamp(256, 8192);
        let user_cap = (max_bytes / 4).clamp(256, 8192);
        let reply_cap = (max_bytes / 2).clamp(512, 16384);
        // A short adjustment ("use blue instead") may outlive both the
        // 12-exchange window and the byte budget. Reserve its original scope.
        let mut goal = if task.is_some() {
            db.query_row(
                &format!(
                    "SELECT u.id,coalesce(NULLIF(p.scope,''),u.body)
                     {} AND t.task_id=?2 ORDER BY a.id LIMIT 1",
                    Self::VISIBLE_EXCHANGES
                ),
                params![chat, task, before],
                |r| {
                    let scope = history_excerpt(r.get_ref(1)?.as_str()?, goal_cap);
                    Ok((
                        r.get::<_, i64>(0)?,
                        format!("[Original task, subject to later corrections] {scope}\n"),
                    ))
                },
            )
            .optional()?
        } else {
            None
        };
        let mut q = db.prepare(&format!(
            "SELECT coalesce(NULLIF(p.scope,''),u.body),a.body,substr(c.body,-1100),coalesce(t.dictated,0),a.status,length(c.body)>1024,substr(o.body,-2150),length(o.body)>2048,u.id,t.task_id,c.status
             {} ORDER BY a.id DESC LIMIT 12", Self::VISIBLE_EXCHANGES
        ))?;
        let mut rows = q.query(params![chat, task, before])?;
        struct RawRow {
            user_id: i64,
            worker: Option<String>,
            request: String,
            reply_body: String,
            status: String,
            orch: Option<(String, bool)>,
            check_status: Option<String>,
            check_summary: Option<(String, bool)>,
        }
        let mut recent = Vec::new();
        while let Some(r) = rows.next()? {
            let user = history_excerpt(r.get_ref(0)?.as_str()?, user_cap);
            let source = if r.get::<_, bool>(3)? {
                " (dictated)"
            } else {
                ""
            };
            recent.push(RawRow {
                user_id: r.get(8)?,
                worker: r.get(9)?,
                request: format!("User{source}: {user}\n"),
                reply_body: r.get(1)?,
                status: r.get(4)?,
                orch: r
                    .get::<_, Option<String>>(6)?
                    .map(|body| (body, r.get::<_, bool>(7).unwrap_or(false))),
                check_status: r.get(10)?,
                check_summary: r
                    .get::<_, Option<String>>(2)?
                    .map(|body| (body, r.get::<_, bool>(5).unwrap_or(false))),
            });
        }
        // A late pass on older work cannot take priority over a newer
        // instruction. Sort only the bounded window, preserving pass order.
        recent.sort_by_key(|row| std::cmp::Reverse(row.user_id));
        let mut history = Vec::new();
        let mut left = max_bytes.saturating_sub(goal.as_ref().map_or(0, |(_, text)| text.len()));
        for (idx, row) in recent.into_iter().enumerate() {
            let cleaned = concise_reply(&row.reply_body);
            let compacted = compact_ace_ui_blocks(&cleaned, idx == 0);
            let reply = clean_tail(&compacted, reply_cap, false);
            let mut answer = format!("Assistant: {reply}\n");
            if row.status != "completed" {
                answer.push_str(&format!(
                    "[Work {}. Check existing changes and avoid repeating actions.]\n",
                    row.status
                ));
            }
            if let Some((orch, truncated)) = row.orch {
                let orch = clean_tail(&orch, 2048, truncated);
                answer.push_str(&format!("Orchestrator: {orch}\n"));
            }
            if let Some(status) = row.check_status
                && status != "completed"
            {
                answer.push_str(&format!(
                    "[Completion check {status}. Verification incomplete.]\n"
                ));
            } else if let Some((summary, truncated)) = row.check_summary {
                let summary = clean_tail(&summary, 1024, truncated);
                answer.push_str(&format!("Completion check: {summary}\n"));
            }
            let is_goal =
                row.worker == task && goal.as_ref().is_some_and(|(id, _)| *id == row.user_id);
            let budget = left
                + if is_goal {
                    goal.as_ref().unwrap().1.len()
                } else {
                    0
                };
            if history.is_empty() {
                // Oversized multibyte check or orchestrator notes must never
                // evict the most recent instruction altogether.
                answer =
                    history_excerpt(&answer, budget.saturating_sub(row.request.len())).into_owned();
            } else if row.request.len() + answer.len() > budget {
                break;
            }
            if is_goal {
                goal = None;
            }
            left = budget.saturating_sub(row.request.len() + answer.len());
            history.push(((row.user_id, row.worker), row.request, answer));
        }
        let mut context = goal.map(|(_, text)| text).unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        for (key, request, answer) in history.into_iter().rev() {
            // Automatic continuations are additional replies to one user
            // message. A split request can have a different scope per worker.
            if seen.insert(key) {
                context.push_str(&request);
            }
            context.push_str(&answer);
        }
        Ok(context)
    }
    pub fn reply_for(&self, id: Uuid, request: Uuid) -> Result<Option<i64>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT id FROM messages WHERE chat_id=? AND request_id=? AND role='assistant'",
                params![id.to_string(), request.to_string()],
                |r| r.get(0),
            )
            .optional()?)
    }
    pub fn reply_target(&self, chat: Uuid, reply: i64) -> Result<ChatTarget> {
        let raw: String = self.conn.lock().query_row(
            "SELECT target FROM messages WHERE chat_id=? AND id=?",
            params![chat.to_string(), reply],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn task_for_reply(&self, chat: Uuid, reply: i64) -> Result<Option<Uuid>> {
        let task: Option<String> = self
            .conn
            .lock()
            .query_row(
                "SELECT t.task_id FROM messages m JOIN chat_assignments t USING(chat_id,request_id)
                 WHERE m.chat_id=? AND m.id=? AND m.role IN ('assistant','check')",
                params![chat.to_string(), reply],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(task.map(|t| t.parse()).transpose()?)
    }
    pub fn has_task(&self, chat: Uuid, task: Uuid) -> Result<bool> {
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_assignments WHERE chat_id=? AND task_id=?)",
            params![chat.to_string(), task.to_string()],
            |r| r.get(0),
        )?)
    }
    /// Save both sides atomically, including the provider that will answer this turn.
    pub fn start_turn(
        &self,
        id: Uuid,
        target: &ChatTarget,
        request: Uuid,
        text: &str,
    ) -> Result<i64> {
        self.save_turn(id, target, request, text, Default::default())
    }
    pub fn save_turn(
        &self,
        id: Uuid,
        target: &ChatTarget,
        request: Uuid,
        text: &str,
        assignment: Assignment,
    ) -> Result<i64> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let now = Utc::now().to_rfc3339();
        let mut title: String = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(59)
            .collect();
        if let Some((sentence, _)) = title.split_once(". ") {
            title = sentence.to_string();
        } else if title.chars().count() > 58 {
            title.pop();
            if let Some((head, _)) = title.rsplit_once(' ')
                && head.len() > 25
            {
                title = head.to_string();
            }
            title.push('…');
        }
        let key = id.to_string();
        let chat_target_json = serde_json::to_string(target)?;
        let reply_target_json = match &assignment.worker_target {
            Some(wt) => serde_json::to_string(wt)?,
            None => chat_target_json.clone(),
        };
        ensure!(tx.execute("UPDATE chats SET updated_at=?,title=CASE WHEN title='' THEN ? ELSE title END WHERE id=? AND target=?",params![now,title,key,chat_target_json])?==1,"Agent changed on another device. Check the selection and resend.");
        let task = assignment.task_id.map(|t| t.to_string());
        let answer_task = (!assignment.new_task).then_some(task.as_deref()).flatten();
        if assignment.answers_input {
            if let Some(target_task) = answer_task {
                // Continuing an existing task supersedes all earlier open questions
                // on that same task. Verify answer_to (when present) belongs to it.
                let allowed = match assignment.answer_to {
                    Some(mid) => tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM messages m
                           JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                         WHERE m.chat_id=?1 AND m.id=?2 AND t.task_id=?3)",
                        params![key, mid, target_task],
                        |r| r.get::<_, bool>(0),
                    )?,
                    None => true,
                };
                if allowed {
                    tx.execute(
                        "DELETE FROM chat_attention
                         WHERE chat_id=?1 AND kind='needs_input'
                           AND message_id IN (
                             SELECT a.message_id FROM chat_attention a
                             JOIN messages m ON m.id=a.message_id
                             JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                             WHERE a.chat_id=?1 AND a.kind='needs_input' AND t.task_id=?2
                           )",
                        params![key, target_task],
                    )?;
                }
            } else if let Some(mid) = assignment.answer_to {
                // Answering a specific card in the main chat (or a timed clarification)
                // clears that message plus any earlier open questions on that message's task.
                tx.execute(
                    "DELETE FROM chat_attention
                     WHERE chat_id=?1 AND kind='needs_input'
                       AND (
                         message_id=?2
                         OR message_id IN (
                           SELECT a.message_id FROM chat_attention a
                           JOIN messages m ON m.id=a.message_id
                           JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                           WHERE a.chat_id=?1 AND a.kind='needs_input' AND a.message_id<=?2
                             AND t.task_id=(
                               SELECT t2.task_id FROM messages m2
                               JOIN chat_assignments t2 ON t2.chat_id=m2.chat_id AND t2.request_id=m2.request_id
                               WHERE m2.chat_id=?1 AND m2.id=?2 AND t2.task_id IS NOT NULL
                             )
                         )
                       )",
                    params![key, mid],
                )?;
            } else {
                // A free-text reply in the main chat addresses the most recent routine question,
                // even from a delegated task, and clears any older questions on that task.
                // Never silently clear an open `requires_approval` card on an untargeted free-text
                // message (e.g. a status check); approvals stay open until clicked, replied to on
                // that task, auto-approved, or explicitly dismissed.
                let latest: Option<(i64, Option<String>, bool)> = tx
                    .query_row(
                        "SELECT a.message_id, t.task_id, substr(m.body, -32768),
                                CASE WHEN length(m.body)>32768 THEN substr(m.body,1,32768) END
                         FROM chat_attention a
                         JOIN messages m ON m.id=a.message_id
                         LEFT JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                         WHERE a.chat_id=?1 AND a.kind='needs_input'
                         ORDER BY a.message_id DESC LIMIT 1",
                        [&key],
                        |r| {
                            let head = r.get_ref(3)?.as_str_or_null()?;
                            let tail = r.get_ref(2)?.as_str()?;
                            Ok((r.get(0)?, r.get(1)?, extract_pending_input_meta(head, tail).1))
                        },
                    )
                    .optional()?;
                if let Some((mid, latest_task, false)) = latest {
                    if let Some(lt) = latest_task {
                        tx.execute(
                            "DELETE FROM chat_attention
                             WHERE chat_id=?1 AND kind='needs_input'
                               AND message_id IN (
                                 SELECT a.message_id FROM chat_attention a
                                 JOIN messages m ON m.id=a.message_id
                                 JOIN chat_assignments t ON t.chat_id=m.chat_id AND t.request_id=m.request_id
                                 WHERE a.chat_id=?1 AND a.kind='needs_input' AND t.task_id=?2
                               )",
                            params![key, lt],
                        )?;
                    } else {
                        tx.execute(
                            "DELETE FROM chat_attention WHERE chat_id=?1 AND kind='needs_input' AND message_id=?2",
                            params![key, mid],
                        )?;
                    }
                }
            }
        }
        if let Some(old) = assignment.adjusts {
            ensure!(tx.execute(
                "UPDATE messages SET status='adjusted' WHERE id=?1 AND chat_id=?2 AND status='running'
                 AND request_id IN (SELECT request_id FROM chat_assignments WHERE chat_id=?2 AND task_id=?3)",
                params![old, key, task],
            )? == 1, "That task is no longer running");
        }
        // Main-chat replies are independent. Only a resumable worker has a
        // shared identity that must be limited to one running reply.
        let status = if let Some(active) = assignment.queue_after {
            ensure!(
                !assignment.answers_input
                    && assignment.adjusts.is_none()
                    && !assignment.new_task
                    && tx.query_row(
                        "SELECT count(*)=1 AND count(*) FILTER (WHERE m.id=?3 AND m.status='running')=1
                         FROM messages m JOIN chat_assignments t USING(chat_id,request_id)
                         WHERE m.chat_id=?1 AND t.task_id=?2 AND m.status IN ('running','queued')",
                        params![key, task, active],
                        |r| r.get::<_, bool>(0)
                    )?,
                "This task has changed. Review the latest reply before queuing an update."
            );
            "queued"
        } else {
            if let Some(ref task) = task {
                Self::prepare_task(&tx, &key, task, i64::MAX)?;
            }
            "running"
        };
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id) VALUES
            (?1,'user',?2,?3,'completed',?4,?5),(?1,'assistant',?6,'',?7,?4,?5)",
            params![
                key,
                chat_target_json,
                text,
                now,
                request.to_string(),
                reply_target_json,
                status
            ],
        )?;
        let reply = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated) VALUES(?,?,?,?,?)",
            params![key, request.to_string(), task, reply, assignment.dictated],
        )?;
        tx.commit()?;
        Ok(reply)
    }
    /// Finish one pass and start its queued follow-up as a single transition.
    /// The original answer remains available to the follow-up and to all clients.
    pub fn start_queued_turn(&self, active: i64, queued: i64) -> Result<()> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        ensure!(tx.execute(
            "UPDATE messages SET status='completed' WHERE id=?1 AND status='running'
             AND EXISTS (SELECT 1 FROM chat_assignments a JOIN chat_assignments q USING(chat_id,task_id)
                         WHERE a.chat_id=messages.chat_id AND a.request_id=messages.request_id AND q.reply_id=?2)",
            params![active, queued],
        )? == 1, "The original task changed");
        ensure!(
            tx.execute(
                "UPDATE messages SET status='running', created_at=? WHERE id=? AND status='queued'",
                params![Utc::now().to_rfc3339(), queued],
            )? == 1,
            "The queued update changed"
        );
        tx.commit()?;
        Ok(())
    }
    fn prepare_task(
        tx: &rusqlite::Transaction<'_>,
        chat: &str,
        task: &str,
        before: i64,
    ) -> Result<()> {
        let running: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages m JOIN chat_assignments t USING(chat_id,request_id)
             WHERE m.chat_id=? AND m.status='running' AND t.task_id=?)",
            params![chat, task], |r| r.get(0))?;
        ensure!(!running, "This task is already running");
        // Freeze the inherited context at dispatch. A running check belongs
        // to its assistant reply, even though that reply is already complete.
        tx.execute(
            "INSERT OR IGNORE INTO task_exclusions(task_id,reply_id)
             SELECT ?1,coalesce(t.reply_id,m.id) FROM messages m LEFT JOIN chat_assignments t USING(chat_id,request_id)
             WHERE m.chat_id=?2 AND m.status='running' AND coalesce(t.reply_id,m.id)<?3
             AND NOT EXISTS (SELECT 1 FROM chat_assignments WHERE chat_id=?2 AND task_id=?1)",
            params![task, chat, before],
        )?;
        Ok(())
    }

    /// Assign one user message atomically. Each worker needs its own internal
    /// request key for checks. The API always reports the original request ID.
    pub fn delegate_turn(
        &self,
        chat: Uuid,
        reply: i64,
        parts: &[(Uuid, &str)],
        adjusts: Option<i64>,
        worker_target: Option<&ChatTarget>,
    ) -> Result<Vec<i64>> {
        let with_targets: Vec<_> = parts
            .iter()
            .map(|&(task, scope)| (task, scope, worker_target))
            .collect();
        self.delegate_turn_with_targets(chat, reply, &with_targets, adjusts)
    }

    /// Assign one user message atomically with an optional distinct target per
    /// split subagent.
    pub fn delegate_turn_with_targets(
        &self,
        chat: Uuid,
        reply: i64,
        parts: &[(Uuid, &str, Option<&ChatTarget>)],
        adjusts: Option<i64>,
    ) -> Result<Vec<i64>> {
        ensure!(!parts.is_empty(), "Missing task");
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let chat = chat.to_string();
        if let Some(old) = adjusts {
            ensure!(parts.len() == 1 && tx.execute(
                "UPDATE messages SET status='adjusted' WHERE id=?1 AND chat_id=?2 AND status='running'
                 AND request_id IN (SELECT request_id FROM chat_assignments WHERE chat_id=?2 AND task_id=?3)",
                params![old, chat, parts[0].0.to_string()],
            )? == 1, "That task is no longer running");
        }
        let mut replies = Vec::new();
        let now = Utc::now().to_rfc3339();
        for (idx, (task, scope, worker_target)) in parts.iter().enumerate() {
            let task = task.to_string();
            let worker_json = worker_target.map(serde_json::to_string).transpose()?;
            Self::prepare_task(&tx, &chat, &task, reply)?;
            let pass = if idx == 0 {
                ensure!(tx.execute(
                    "UPDATE chat_assignments SET task_id=?1 WHERE chat_id=?2 AND reply_id=?3 AND task_id IS NULL
                     AND EXISTS (SELECT 1 FROM messages WHERE id=?3 AND chat_id=?2 AND status='running' AND body='')",
                    params![task,chat,reply],
                )? == 1, "This reply can no longer be delegated");
                if let Some(ref wt) = worker_json {
                    tx.execute(
                        "UPDATE messages SET target=?1 WHERE id=?2 AND chat_id=?3",
                        params![wt, reply, chat],
                    )?;
                }
                reply
            } else {
                let key = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO messages(chat_id,role,target,status,created_at,request_id)
                     SELECT chat_id,'assistant',coalesce(?1,target),'running',?2,?3 FROM messages WHERE id=?4",
                    params![worker_json, now, key, reply],
                )?;
                let pass = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated)
                     SELECT chat_id,?,?,?,dictated FROM chat_assignments WHERE reply_id=?",
                    params![key, task, pass, reply],
                )?;
                pass
            };
            if parts.len() > 1 {
                tx.execute(
                    "INSERT INTO chat_parts(reply_id,root_reply,scope) VALUES(?,?,?)",
                    params![pass, reply, scope],
                )?;
            }
            replies.push(pass);
        }
        tx.execute(
            "UPDATE chats SET updated_at=? WHERE id=?",
            params![now, chat],
        )?;
        tx.commit()?;
        Ok(replies)
    }
    pub fn set_task_progress(
        &self,
        id: i64,
        progress: &TaskProgress,
        output: Option<(usize, String)>,
    ) -> Result<()> {
        let json = serde_json::to_string(progress)?;
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO chat_progress(message_id, progress) VALUES(?,?)
             ON CONFLICT(message_id) DO UPDATE SET progress=excluded.progress",
            params![id, json],
        )?;
        if let Some((step, text)) = output {
            tx.execute(
                "INSERT INTO chat_tool_outputs(message_id,step,output) VALUES(?,?,?)",
                params![id, step, text],
            )?;
        }
        if progress.omitted > 0 {
            tx.execute(
                "DELETE FROM chat_tool_outputs WHERE message_id=? AND step<?",
                params![id, progress.omitted],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // Keep tool text out of message pages, broadcasts and agent context.
    pub fn tool_outputs(
        &self,
        chat: Uuid,
        message: i64,
        first: usize,
        last: usize,
    ) -> Result<Vec<(usize, String)>> {
        let db = self.conn.lock();
        let mut q = db.prepare(
            "SELECT o.step, o.output FROM chat_tool_outputs o
             JOIN messages m ON m.id=o.message_id
             WHERE m.chat_id=? AND o.message_id=? AND o.step BETWEEN ? AND ? ORDER BY o.step",
        )?;
        Ok(
            q.query_map(params![chat.to_string(), message, first, last], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?,
        )
    }
    pub fn set_reasoning_summary(&self, id: i64, summary: &str) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO chat_summaries(message_id, summary) VALUES(?,?)
             ON CONFLICT(message_id) DO UPDATE SET summary=excluded.summary",
            params![id, summary],
        )?;
        Ok(())
    }
    pub fn append_reply(&self, id: i64, text: &str) -> Result<()> {
        ensure!(
            self.conn.lock().execute(
                "UPDATE messages SET body=body||? WHERE id=? AND status='running'",
                params![text, id]
            )? == 1,
            "Reply already ended"
        );
        Ok(())
    }
    pub fn reply_tail(&self, id: i64) -> Result<String> {
        Ok(self.conn.lock().query_row(
            "SELECT substr(body,-32768) FROM messages WHERE id=?",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn finish_reply(&self, id: i64, status: ReplyStatus, error: Option<&str>) -> Result<()> {
        self.finish_reply_with_input(id, status, error, false)
    }
    pub fn finish_reply_with_input(
        &self,
        id: i64,
        status: ReplyStatus,
        error: Option<&str>,
        needs_input: bool,
    ) -> Result<()> {
        self.finish_reply_with_failure_verdict(id, status, error, needs_input, None)
    }

    pub fn finish_reply_with_failure_verdict(
        &self,
        id: i64,
        status: ReplyStatus,
        error: Option<&str>,
        needs_input: bool,
        failure_verdict: Option<FailureVerdict>,
    ) -> Result<()> {
        let finish = ReplyFinish {
            status,
            error: error.map(str::to_owned),
            needs_input,
            failure_verdict,
        };
        let mut db = self.conn.lock();
        let mut pending = self.pending_finishes.lock();
        ensure!(!pending.contains_key(&id), "Reply already ended");
        match finish.save(&mut db, id) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => anyhow::bail!("Reply already ended"),
            Err(error) => {
                // Even a full disk must not turn a finished reply back into a live
                // worker. Keep just its outcome until the transaction can commit.
                pending.insert(id, finish);
                Err(error)
            }
        }
    }

    /// Retry only the failed writes. Never replay an agent, or overwrite a
    /// pass already closed by another transition. Return chats to refresh.
    pub fn retry_pending_finishes(&self) -> HashSet<Uuid> {
        let mut saved = HashSet::new();
        let mut db = self.conn.lock();
        self.pending_finishes
            .lock()
            .retain(|&id, finish| match finish.save(&mut db, id) {
                Ok(Some(chat)) => {
                    saved.insert(chat);
                    false
                }
                Ok(None) => false,
                Err(_) => true,
            });
        saved
    }

    /// Only initialized for a host explicitly enrolled with the shared web app.
    /// This stays in the private database and never appears in a device row.
    pub fn web_link_seed(&self, fresh: &[u8; 32]) -> Result<[u8; 32]> {
        let db = self.conn.lock();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS web_link_identity(
            id INTEGER PRIMARY KEY CHECK(id=1), seed BLOB NOT NULL CHECK(length(seed)=32)
        );
        CREATE TABLE IF NOT EXISTS web_link_invites(
            room TEXT PRIMARY KEY, code TEXT NOT NULL, expires INTEGER NOT NULL, pending TEXT
        );
        DELETE FROM invitations WHERE token_hash GLOB 'web-link-v1:invite:*';",
        )?;
        db.execute(
            "INSERT OR IGNORE INTO web_link_identity VALUES (1,?)",
            [fresh],
        )?;
        Ok(
            db.query_row("SELECT seed FROM web_link_identity WHERE id=1", [], |r| {
                r.get(0)
            })?,
        )
    }

    /// One invitation per origin-specific room. Only the public identifier
    /// is stored. The caller verifies the invitation secret before use.
    pub fn issue_web_invite(&self, room: &str, code: &str, expires: i64) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO web_link_invites(room,code,expires) VALUES(?,?,?)
             ON CONFLICT(room) DO UPDATE SET code=excluded.code, expires=excluded.expires, pending=NULL",
            params![room, code, expires],
        )?;
        Ok(())
    }

    pub fn current_web_invite(&self, room: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT code FROM web_link_invites WHERE room=? AND expires>? AND pending IS NULL",
                params![room, Utc::now().timestamp()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The dashboard can also cancel a code spent by an open channel whose
    /// storage receipt has not arrived yet, even after the page was reloaded.
    pub fn cancellable_web_invite(&self, room: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT code FROM web_link_invites WHERE room=? AND expires>?",
                params![room, Utc::now().timestamp()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn cancel_web_invite(&self, room: &str, code: &str) -> Result<bool> {
        Ok(self.conn.lock().execute(
            "DELETE FROM web_link_invites WHERE room=? AND code=?",
            params![room, code],
        )? == 1)
    }

    /// Spend a code on the first open channel. A dropped channel or failed
    /// browser write can never make the code reusable or authorise a device.
    pub fn reserve_web_invite(&self, room: &str, code: &str, device: &str) -> Result<bool> {
        let now = Utc::now().timestamp();
        Ok(self.conn.lock().execute(
            "UPDATE web_link_invites SET pending=?, expires=min(expires,?)
             WHERE room=? AND code=? AND expires>? AND pending IS NULL",
            params![device, now + 15, room, code, now],
        )? == 1)
    }

    pub fn confirm_web_device(
        &self,
        room: &str,
        code: &str,
        hash: &str,
        label: &str,
    ) -> Result<bool> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        if tx.execute(
            "DELETE FROM web_link_invites WHERE room=? AND code=? AND pending=? AND expires>?",
            params![room, code, hash, Utc::now().timestamp()],
        )? != 1
        {
            return Ok(false);
        }
        Self::insert_device(&tx, hash, label)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn issue_invite(&self, hash: &str, expires: i64) -> Result<()> {
        let db = self.conn.lock();
        db.execute(
            "DELETE FROM invitations WHERE expires<=?",
            [Utc::now().timestamp()],
        )?;
        db.execute(
            "INSERT INTO invitations VALUES(?,?)",
            params![hash, expires],
        )?;
        Ok(())
    }
    pub fn redeem(&self, invite: &str, hash: &str, label: &str) -> Result<bool> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        if tx.execute(
            "DELETE FROM invitations WHERE token_hash=? AND expires>?",
            params![invite, Utc::now().timestamp()],
        )? != 1
        {
            return Ok(false);
        }
        Self::insert_device(&tx, hash, label)?;
        tx.commit()?;
        Ok(true)
    }

    fn insert_device(tx: &Connection, hash: &str, label: &str) -> Result<()> {
        tx.execute(
            "INSERT INTO devices VALUES(?,?,?,?)",
            params![
                Uuid::new_v4().to_string(),
                hash,
                label,
                Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }
    /// Internal pairing identity. Never serialize this value into device lists.
    pub fn device_hash(&self, id: Uuid) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT token_hash FROM devices WHERE id=?",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Look up the human-readable pairing label for an authenticated device hash.
    pub fn device_label_by_hash(&self, hash: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .query_row(
                "SELECT label FROM devices WHERE token_hash=?",
                [hash],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn device_valid(&self, hash: &str) -> bool {
        self.check_device(hash).unwrap_or(false)
    }

    /// Only a confirmed missing row should trigger remote credential erasure.
    /// Database errors still deny access, but allow a future retry.
    pub fn check_device(&self, hash: &str) -> Result<bool> {
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE token_hash=?)",
            [hash],
            |row| row.get(0),
        )?)
    }

    pub fn devices(&self) -> Result<Vec<PairedDevice>> {
        let db = self.conn.lock();
        let mut q =
            db.prepare("SELECT id,label,created_at FROM devices ORDER BY created_at DESC")?;
        Ok(q.query_map([], |r| {
            Ok(PairedDevice {
                id: r.get::<_, String>(0)?.parse().map_err(decode)?,
                label: r.get(1)?,
                created_at: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
    }
    pub fn revoke(&self, id: Uuid) -> Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM devices WHERE id=?", [id.to_string()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_protocol::AgentProviderKind as Provider;

    fn thread(db: &AceStore) -> Chat {
        let c = Chat {
            id: Uuid::new_v4(),
            title: String::new(),
            target: ChatTarget {
                options: Default::default(),
                provider: Provider::Codex,
                model: None,
            },
            subagent_target: None,
            workspace_path: "/tmp/ace".into(),
            worktree_path: Some("/tmp/ace/topic".into()),
            updated_at: Utc::now(),
            active_message: None,
            active_messages: Vec::new(),
            active_subagents: 0,
            active_from: None,
            completion_check: true,
            loop_config: None,
            assumed_intent: None,
            pending_clarification: None,
            pending_inputs: Vec::new(),
            subagent_approvals: Vec::new(),
            attention: None,
            unread: false,
            unread_marker: None,
            archived: false,
            last_message_id: None,
        };
        db.create_chat(&c).unwrap();
        c
    }
    #[test]
    fn attention_tracks_exact_replies_across_parallel_tasks_and_recovery() {
        use ace_protocol::ChatAttention::{Error, Unread};
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let other = thread(&db);
        let start = || {
            db.start_turn(c.id, &c.target, Uuid::new_v4(), "go")
                .unwrap()
        };
        let attention = || db.chat(c.id).unwrap().unwrap().attention;
        let slow = start();
        let fast = start();
        db.finish_reply(fast, ReplyStatus::Completed, None).unwrap();
        assert_eq!(attention(), Some(Unread));
        assert!(!db.mark_read(other.id, &[fast]).unwrap());
        assert!(db.mark_read(c.id, &[fast]).unwrap());
        assert_eq!(attention(), None);
        db.finish_reply(slow, ReplyStatus::Failed, Some("failed"))
            .unwrap();
        let check = db.begin_completion_check(start()).unwrap().0;
        db.finish_reply(check, ReplyStatus::Completed, None)
            .unwrap();
        assert!(!db.mark_read(c.id, &[fast]).unwrap());
        assert_eq!(attention(), Some(Error));
        let unread: Vec<_> = db
            .messages(c.id, None)
            .unwrap()
            .into_iter()
            .filter(|m| m.unread)
            .map(|m| m.id)
            .collect();
        assert_eq!(unread, vec![slow, check]);
        let updated = db.chat(c.id).unwrap().unwrap().updated_at;
        assert!(db.mark_read(c.id, &[slow]).unwrap());
        assert_eq!(attention(), Some(Unread));
        assert!(db.mark_read(c.id, &[check]).unwrap());
        assert_eq!(db.chat(c.id).unwrap().unwrap().updated_at, updated);
        db.finish_reply(start(), ReplyStatus::Stopped, None)
            .unwrap();
        assert_eq!(attention(), None);
        let interrupted = start();
        db.recover_chats().unwrap();
        db.recover_chats().unwrap();
        assert_eq!(attention(), Some(Error));
        assert!(db.mark_read(c.id, &[interrupted]).unwrap());
        assert_eq!(attention(), None);
    }

    #[test]
    fn workspace_unread_counts_distinct_active_chats_across_pages() {
        let db = AceStore::open_in_memory().unwrap();
        let root = db
            .register_workspace("/tmp/ace", "/tmp/ace", "main", None)
            .unwrap();
        let ws = db
            .register_workspace("/tmp/ace/topic", "/tmp/ace", "topic", Some("topic"))
            .unwrap();
        let check = |expected| {
            assert_eq!(db.workspace_unread(&ws.path).unwrap(), (ws.id, expected));
            assert_eq!(db.workspace(ws.id).unwrap().unwrap().unread_chats, expected);
            assert_eq!(db.workspace(root.id).unwrap().unwrap().unread_chats, 0);
        };
        let first = thread(&db);
        for status in [ReplyStatus::Completed, ReplyStatus::Failed] {
            let reply = db
                .start_turn(first.id, &first.target, Uuid::new_v4(), "go")
                .unwrap();
            db.finish_reply(reply, status, None).unwrap();
        }
        db.set_chat_unread(first.id, true).unwrap();
        for _ in 0..50 {
            thread(&db);
        }
        let last = thread(&db);
        assert!(!db.chats(0, Some(ws.id)).unwrap().iter().any(|c| c.unread));
        check(1);
        db.set_chat_unread(last.id, true).unwrap();
        check(2);
        db.set_chat_archived(first.id, true).unwrap();
        check(1);
        db.set_chat_unread(last.id, false).unwrap();
        check(0);
        db.set_chat_archived(first.id, false).unwrap();
        check(1);
    }

    #[test]
    fn manual_unread_survives_passive_reads_and_stale_opens() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let other = thread(&db);
        let chat = || db.chat(c.id).unwrap().unwrap();
        assert!(!chat().unread);
        assert!(db.set_chat_unread(c.id, true).unwrap());
        let marker = chat().unread_marker.unwrap();
        assert!(chat().unread);
        assert_eq!(chat().attention, Some(ChatAttention::Unread));
        assert!(!db.set_chat_unread(c.id, true).unwrap());
        assert!(!db.acknowledge_unread_marker(other.id, marker).unwrap());
        assert!(!db.chat(other.id).unwrap().unwrap().unread);
        assert_eq!(chat().updated_at, c.updated_at);
        assert!(db.messages(c.id, None).unwrap().is_empty());

        let reply = db
            .start_turn(c.id, &c.target, Uuid::new_v4(), "go")
            .unwrap();
        db.finish_reply(reply, ReplyStatus::Completed, None)
            .unwrap();
        assert!(db.mark_read(c.id, &[reply]).unwrap());
        assert_eq!(chat().unread_marker, Some(marker));
        assert!(db.set_chat_unread(c.id, false).unwrap());
        assert!(db.set_chat_unread(c.id, true).unwrap());
        assert!(!db.acknowledge_unread_marker(c.id, marker).unwrap());
        let fresh = chat().unread_marker.unwrap();
        assert!(db.acknowledge_unread_marker(c.id, fresh).unwrap());
        assert!(!chat().unread);
        assert_eq!(chat().attention, None);
    }

    #[test]
    fn manual_read_covers_the_whole_chat_without_answering_or_stopping_work() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let chat = || db.chat(c.id).unwrap().unwrap();
        let start = || {
            db.start_turn(c.id, &c.target, Uuid::new_v4(), "go")
                .unwrap()
        };
        let slow = start();
        db.finish_reply(start(), ReplyStatus::Failed, Some("failure"))
            .unwrap();
        for _ in 0..16 {
            db.finish_reply(start(), ReplyStatus::Completed, None)
                .unwrap();
        }
        let question = start();
        db.finish_reply_with_input(question, ReplyStatus::Completed, None, true)
            .unwrap();
        let before = chat();
        assert!(before.unread);
        assert_eq!(before.attention, Some(ChatAttention::NeedsInput));
        assert!(db.set_chat_unread(c.id, false).unwrap());
        assert!(!db.set_chat_unread(c.id, false).unwrap());
        assert!(!chat().unread);
        assert_eq!(chat().attention, Some(ChatAttention::NeedsInput));
        assert_eq!(chat().updated_at, before.updated_at);
        assert_eq!(chat().active_messages, vec![slow]);
        let newest = db.messages(c.id, None).unwrap();
        assert!(newest.last().unwrap().needs_input);
        assert!(!newest.iter().any(|m| m.unread));
        assert!(
            !db.messages(c.id, Some(newest[0].id))
                .unwrap()
                .iter()
                .any(|m| m.unread)
        );
        db.finish_reply(slow, ReplyStatus::Completed, None).unwrap();
        assert!(chat().unread);
    }

    #[test]
    fn questions_survive_reads_and_unrelated_turns() {
        use ace_protocol::ChatAttention::NeedsInput;
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let send = |task_id, answers_input, answer_to| {
            db.save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "answer",
                Assignment {
                    task_id,
                    answers_input,
                    answer_to,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let attention = || db.chat(c.id).unwrap().unwrap().attention;
        let task = Some(Uuid::new_v4());
        let first = send(None, false, None);
        let second = send(task, false, None);
        for id in [first, second] {
            db.finish_reply_with_input(id, ReplyStatus::Completed, None, true)
                .unwrap();
        }
        assert!(!db.mark_read(c.id, &[first, second]).unwrap());
        send(None, false, None);
        send(Some(Uuid::new_v4()), true, Some(second));
        assert_eq!(attention(), Some(NeedsInput));
        send(None, true, Some(first));
        assert_eq!(attention(), Some(NeedsInput));
        send(task, true, None);
        assert_eq!(attention(), None);
        // Plain-text approval questions are classified as requires_approval while routine questions are not.
        let plain_routine = send(Some(Uuid::new_v4()), false, None);
        db.append_reply(
            plain_routine,
            "Before I proceed, should we keep the dark palette?",
        )
        .unwrap();
        db.finish_reply_with_input(plain_routine, ReplyStatus::Completed, None, true)
            .unwrap();
        let plain_approval = send(Some(Uuid::new_v4()), false, None);
        db.append_reply(
            plain_approval,
            "Before I proceed, can I delete the legacy migration table?",
        )
        .unwrap();
        db.finish_reply_with_input(plain_approval, ReplyStatus::Completed, None, true)
            .unwrap();
        let snap = db.chat(c.id).unwrap().unwrap();
        assert_eq!(snap.pending_inputs.len(), 2);
        assert!(snap.pending_inputs[0].requires_approval);
        assert!(!snap.pending_inputs[1].requires_approval);
    }

    #[test]
    fn long_approval_survives_an_unrelated_chat_message() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let reply = db
            .start_turn(c.id, &c.target, Uuid::new_v4(), "Check release")
            .unwrap();
        db.append_reply(
            reply,
            r#"```ace-ui
{"kind":"decision","title":"Release?","options":[{"name":"Publish","requires_approval":true},{"name":"Wait"}]}
```
"#,
        )
        .unwrap();
        db.append_reply(reply, &"long report\n".repeat(4000))
            .unwrap();
        db.finish_reply_with_input(reply, ReplyStatus::Completed, None, true)
            .unwrap();
        let check = || {
            let chat = db.chat(c.id).unwrap().unwrap();
            assert_eq!(chat.pending_inputs.len(), 1);
            let card = &chat.pending_inputs[0];
            assert_eq!(card.message_id, reply);
            assert!(card.requires_approval);
            assert_eq!(card.title.as_deref(), Some("Release?"));
        };
        check();
        db.save_turn(
            c.id,
            &c.target,
            Uuid::new_v4(),
            "How is the other task going?",
            Assignment {
                answers_input: true,
                ..Default::default()
            },
        )
        .unwrap();
        check();
        db.dismiss_needs_input(c.id, Some(&[reply])).unwrap();
        db.mark_needs_input(c.id, reply).unwrap();
        check();
    }

    #[test]
    fn pending_inputs_track_metadata_superseded_same_task_clearing_and_dismiss() {
        use ace_protocol::ChatAttention::{NeedsInput, Unread};
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let task_a = Uuid::new_v4();
        let task_b = Uuid::new_v4();

        // Task A asks a decision question
        let a1 = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "start a",
                Assignment {
                    task_id: Some(task_a),
                    ..Default::default()
                },
            )
            .unwrap();
        db.append_reply(
            a1,
            "Done.\n```ace-ui\n{\"kind\":\"decision\",\"title\":\"Choose pilot step?\",\"options\":[{\"name\":\"A\"},{\"name\":\"B\"}]}\n```",
        )
        .unwrap();
        db.finish_reply_with_input(a1, ReplyStatus::Completed, None, true)
            .unwrap();

        let snap = db.chat(c.id).unwrap().unwrap();
        assert_eq!(snap.attention, Some(NeedsInput));
        assert_eq!(snap.pending_inputs.len(), 1);
        assert_eq!(snap.pending_inputs[0].message_id, a1);
        assert_eq!(snap.pending_inputs[0].task_id, Some(task_a));
        assert_eq!(
            snap.pending_inputs[0].title.as_deref(),
            Some("Choose pilot step?")
        );
        assert!(!snap.pending_inputs[0].requires_approval);
        assert!(!snap.pending_inputs[0].superseded);

        // Task A continues with a second question WITHOUT clearing a1 (simulate legacy row),
        // then continues again targeting the second card: BOTH a1 and a2 clear automatically!
        let a2 = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "continue a",
                Assignment {
                    task_id: Some(task_a),
                    answers_input: false,
                    ..Default::default()
                },
            )
            .unwrap();
        db.append_reply(
            a2,
            "```ace-ui\n{\"kind\":\"decision\",\"title\":\"Second step?\",\"options\":[{\"name\":\"Go\"}]}\n```",
        )
        .unwrap();
        db.finish_reply_with_input(a2, ReplyStatus::Completed, None, true)
            .unwrap();
        // Both a1 and a2 are currently open; a1 is marked superseded because user sent a2 after it.
        let both = db.chat(c.id).unwrap().unwrap();
        assert_eq!(both.pending_inputs.len(), 2);
        assert_eq!(both.pending_inputs[0].message_id, a2);
        assert!(!both.pending_inputs[0].superseded);
        assert_eq!(both.pending_inputs[1].message_id, a1);
        assert!(both.pending_inputs[1].superseded);

        // Answering a2 on task_a supersedes a1 on the same task too.
        let a3 = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Go with Go.",
                Assignment {
                    task_id: Some(task_a),
                    answers_input: true,
                    answer_to: Some(a2),
                    ..Default::default()
                },
            )
            .unwrap();
        db.finish_reply(a3, ReplyStatus::Completed, None).unwrap();
        assert!(db.chat(c.id).unwrap().unwrap().pending_inputs.is_empty());
        assert_eq!(db.chat(c.id).unwrap().unwrap().attention, Some(Unread));

        // Migration also cleans up already-orphaned same-task needs_input rows.
        db.conn
            .lock()
            .execute(
                "INSERT INTO chat_attention(message_id,chat_id,kind) VALUES(?1,?2,'needs_input')",
                params![a1, c.id.to_string()],
            )
            .unwrap();
        assert_eq!(db.chat(c.id).unwrap().unwrap().pending_inputs.len(), 1);
        migrate(&db.conn.lock()).unwrap();
        assert!(db.chat(c.id).unwrap().unwrap().pending_inputs.is_empty());

        // Swarm-mode free-text reply (new_task=true with freshly generated task_id, answers_input=true)
        // still clears the latest needs_input.
        let plain = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "check",
                Assignment::default(),
            )
            .unwrap();
        db.append_reply(plain, "Before I proceed, **which layout** do you prefer?")
            .unwrap();
        db.finish_reply_with_input(plain, ReplyStatus::Completed, None, true)
            .unwrap();
        let plain_snap = db.chat(c.id).unwrap().unwrap();
        assert_eq!(plain_snap.pending_inputs.len(), 1);
        assert_eq!(
            plain_snap.pending_inputs[0].title.as_deref(),
            Some("Before I proceed, which layout do you prefer?")
        );
        let swarm_reply = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Compact",
                Assignment {
                    task_id: Some(Uuid::new_v4()),
                    new_task: true,
                    answers_input: true,
                    ..Default::default()
                },
            )
            .unwrap();
        db.finish_reply(swarm_reply, ReplyStatus::Completed, None)
            .unwrap();
        assert!(db.chat(c.id).unwrap().unwrap().pending_inputs.is_empty());

        // Parallel tasks + Assumed Intent + selective dismiss preserves unread, updated_at, and unrelated countdowns.
        db.set_assumed_intent(
            c.id,
            &AssumedIntentConfig {
                enabled: true,
                timeout_minutes: 15,
            },
        )
        .unwrap();
        let old_approval = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "install",
                Assignment {
                    task_id: Some(task_a),
                    ..Default::default()
                },
            )
            .unwrap();
        db.append_reply(
            old_approval,
            "```ace-ui\n{\"kind\":\"decision\",\"requires_approval\":true,\"title\":\"Install on Fold?\",\"options\":[{\"name\":\"Install\"}]}\n```",
        )
        .unwrap();
        db.finish_reply_with_input(old_approval, ReplyStatus::Completed, None, true)
            .unwrap();

        let active_timer = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "other task",
                Assignment {
                    task_id: Some(task_b),
                    ..Default::default()
                },
            )
            .unwrap();
        db.finish_reply(active_timer, ReplyStatus::Completed, None)
            .unwrap();
        db.set_pending_clarification(
            c.id,
            Some(&PendingClarification {
                message_id: active_timer,
                approved: false,
                recommended_answer: "go with A".into(),
                summary: "Use A".into(),
                proceed_at: Utc::now() + chrono::Duration::minutes(15),
            }),
        )
        .unwrap();

        let before = db.chat(c.id).unwrap().unwrap();
        assert_eq!(before.pending_inputs.len(), 1);
        assert_eq!(before.pending_inputs[0].message_id, old_approval);
        assert!(before.pending_inputs[0].requires_approval);
        assert!(before.pending_inputs[0].superseded);
        assert!(before.pending_clarification.is_some());

        // Dismiss all open needs_input: clears old_approval, keeps active_timer (not in needs_input),
        // keeps unread attention and original updated_at.
        assert!(db.dismiss_needs_input(c.id, None).unwrap());
        assert!(!db.dismiss_needs_input(c.id, None).unwrap());
        let after = db.chat(c.id).unwrap().unwrap();
        assert!(after.pending_inputs.is_empty());
        assert_eq!(after.attention, Some(Unread));
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(
            after.pending_clarification.as_ref().map(|p| p.message_id),
            Some(active_timer)
        );

        // Dismissing a message with an active approval countdown clears BOTH needs_input and the countdown.
        let armed_approval = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "approve",
                Assignment {
                    task_id: Some(task_b),
                    ..Default::default()
                },
            )
            .unwrap();
        db.finish_reply_with_input(armed_approval, ReplyStatus::Completed, None, true)
            .unwrap();
        db.set_pending_clarification(c.id, None).unwrap();
        db.set_pending_clarification(
            c.id,
            Some(&PendingClarification {
                message_id: armed_approval,
                approved: true,
                recommended_answer: "approved".into(),
                summary: "Install".into(),
                proceed_at: Utc::now() + chrono::Duration::minutes(15),
            }),
        )
        .unwrap();
        assert!(
            db.dismiss_needs_input(c.id, Some(&[armed_approval]))
                .unwrap()
        );
        let cleared = db.chat(c.id).unwrap().unwrap();
        assert!(cleared.pending_inputs.is_empty());
        assert!(cleared.pending_clarification.is_none());

        // Untargeted free-text messages in the main chat must NOT silently wipe an
        // open `requires_approval` card (whether on a subagent task or in main chat),
        // while explicit card answers (`answer_to`) and same-task replies still clear it.
        let sub_approval = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "finish release",
                Assignment {
                    task_id: Some(task_a),
                    ..Default::default()
                },
            )
            .unwrap();
        db.append_reply(
            sub_approval,
            "Ready.\n```ace-ui\n{\"kind\":\"decision\",\"title\":\"How would you like to proceed?\",\"options\":[{\"name\":\"Commit\"},{\"name\":\"Build & install\",\"requires_approval\":true}]}\n```",
        )
        .unwrap();
        db.finish_reply_with_input(sub_approval, ReplyStatus::Completed, None, true)
            .unwrap();
        let status_check = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Where are we up to?",
                Assignment {
                    answers_input: true,
                    ..Default::default()
                },
            )
            .unwrap();
        db.finish_reply(status_check, ReplyStatus::Completed, None)
            .unwrap();
        let preserved = db.chat(c.id).unwrap().unwrap();
        assert_eq!(preserved.attention, Some(NeedsInput));
        assert_eq!(preserved.pending_inputs.len(), 1);
        assert_eq!(preserved.pending_inputs[0].message_id, sub_approval);
        assert!(preserved.pending_inputs[0].requires_approval);
        assert!(preserved.pending_inputs[0].superseded);
        // Explicit answer targeting the approval card still clears it cleanly.
        let answered = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Build & install",
                Assignment {
                    task_id: Some(task_a),
                    answers_input: true,
                    answer_to: Some(sub_approval),
                    ..Default::default()
                },
            )
            .unwrap();
        db.finish_reply(answered, ReplyStatus::Completed, None)
            .unwrap();
        assert!(db.chat(c.id).unwrap().unwrap().pending_inputs.is_empty());
    }

    #[test]
    fn retiring_standing_grants_preserves_chats_and_their_timeouts() {
        let db = AceStore::open_in_memory().unwrap();
        let chat = thread(&db);
        let ai = AssumedIntentConfig {
            enabled: true,
            timeout_minutes: 84,
        };
        db.set_assumed_intent(chat.id, &ai).unwrap();
        {
            let conn = db.conn.lock();
            conn.execute_batch("
                CREATE TABLE ace_update_permissions(revision TEXT PRIMARY KEY);
                CREATE TABLE ace_update_requests(revision TEXT REFERENCES ace_update_permissions(revision));
                INSERT INTO ace_update_permissions VALUES ('old');
                INSERT INTO ace_update_requests VALUES ('old');
            ").unwrap();
            migrate(&conn).unwrap();
            migrate(&conn).unwrap();
            for table in ["ace_update_requests", "ace_update_permissions"] {
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                        [table],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(!exists);
            }
        }
        assert_eq!(db.chat(chat.id).unwrap().unwrap().assumed_intent, Some(ai));
    }

    #[test]
    fn acp_choice_history_is_scoped_bounded_and_cleared_when_disabled() {
        let db = AceStore::open_in_memory().unwrap();
        let a = thread(&db);
        let b = thread(&db);
        let on = AssumedIntentConfig {
            enabled: true,
            timeout_minutes: 1,
        };
        db.remember_acp_choice(a.id, "key", true).unwrap();
        db.set_assumed_intent(a.id, &on).unwrap();
        db.set_assumed_intent(b.id, &on).unwrap();
        db.remember_acp_choice(a.id, "key", true).unwrap();
        assert_eq!(db.acp_preference(a.id, "key").unwrap(), None);
        db.remember_acp_choice(a.id, "key", true).unwrap();
        assert_eq!(db.acp_preference(a.id, "key").unwrap(), Some((true, 2)));
        assert_eq!(db.acp_preference(b.id, "key").unwrap(), None);
        assert_eq!(db.acp_preference(a.id, "other").unwrap(), None);
        db.remember_acp_choice(a.id, "key", false).unwrap();
        assert_eq!(db.acp_preference(a.id, "key").unwrap(), None);
        for _ in 0..50 {
            db.remember_acp_choice(a.id, "key", false).unwrap();
        }
        assert_eq!(db.acp_preference(a.id, "key").unwrap(), Some((false, 48)));
        db.set_assumed_intent(a.id, &AssumedIntentConfig::default())
            .unwrap();
        db.set_assumed_intent(a.id, &on).unwrap();
        assert_eq!(db.acp_preference(a.id, "key").unwrap(), None);
    }

    #[test]
    fn loop_context_keeps_launch_target_when_chat_settings_change() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let id = Uuid::new_v4();
        let t: ChatTarget = serde_json::from_str(
            r#"{"provider":"antigravity","model":"gemini-4-neon-high","mode":"plan"}"#,
        )
        .unwrap();
        assert!(db.loop_context(id).unwrap().is_none());
        db.bind_loop_context(id, c.id, &t).unwrap();
        assert!(db.bind_loop_context(id, c.id, &c.target).is_err());
        db.set_chat_target(c.id, &c.target).unwrap();
        assert_eq!(db.loop_context(id).unwrap(), Some((c.id, t)));
    }

    #[test]
    fn switch_during_turn_preserves_target_and_context() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let request = Uuid::new_v4();
        let reply = db
            .start_turn(c.id, &c.target, request, "code review")
            .unwrap();
        assert_eq!(db.reply_for(c.id, request).unwrap(), Some(reply));
        let next = ChatTarget {
            options: Default::default(),
            provider: Provider::ClaudeCode,
            model: Some("sonnet".into()),
        };
        db.set_chat_target(c.id, &next).unwrap();
        assert!(
            db.start_turn(c.id, &c.target, Uuid::new_v4(), "stale settings")
                .is_err()
        );
        let other = db
            .start_turn(c.id, &next, Uuid::new_v4(), "new turn")
            .unwrap();
        assert_eq!(
            db.chat(c.id).unwrap().unwrap().active_messages,
            vec![reply, other]
        );
        let answer = "🟢".repeat(700);
        db.append_reply(reply, &answer).unwrap();
        db.finish_reply(reply, ReplyStatus::Completed, None)
            .unwrap();
        let items = db.messages(c.id, None).unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[1].target, c.target);
        assert_eq!(items[1].text, answer);
        assert_eq!(items[3].target, next);
        assert_eq!(items[3].status, ReplyStatus::Running);
        let updated = db.chat(c.id).unwrap().unwrap();
        assert_eq!(updated.title, "code review");
        assert_eq!(updated.worktree_path, c.worktree_path);
        assert_eq!(updated.target, next);
        assert!(db.context(c.id).unwrap().contains(&answer));
        assert!(db.context(thread(&db).id).unwrap().is_empty());
    }
    #[test]
    fn subagent_count_tracks_handoff_and_check_but_excludes_main_replies() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let space = db
            .register_workspace(
                c.worktree_path.as_deref().unwrap(),
                &c.workspace_path,
                "test",
                None,
            )
            .unwrap();
        let start = || {
            db.start_turn(c.id, &c.target, Uuid::new_v4(), "test")
                .unwrap()
        };
        let count = || db.chats(0, Some(space.id)).unwrap()[0].active_subagents;
        let first = start();
        let second = start();
        assert_eq!(count(), 0);
        db.delegate_turn(c.id, first, &[(Uuid::new_v4(), "test")], None, None)
            .unwrap();
        assert_eq!(count(), 1);
        db.append_reply(first, "answer").unwrap();
        let (check, _) = db.begin_completion_check(first).unwrap();
        assert_eq!(count(), 1);
        db.delegate_turn(c.id, second, &[(Uuid::new_v4(), "test")], None, None)
            .unwrap();
        assert_eq!(count(), 2);
        db.finish_reply(check, ReplyStatus::Stopped, None).unwrap();
        assert_eq!(count(), 1);
        db.finish_reply(second, ReplyStatus::Failed, Some("failed"))
            .unwrap();
        assert_eq!(count(), 0);
    }
    #[test]
    fn disk_full_during_check_finish_preserves_the_verdict_until_retry() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let task = Uuid::new_v4();
        let reply = db
            .start_turn(c.id, &c.target, Uuid::new_v4(), "build")
            .unwrap();
        db.delegate_turn(c.id, reply, &[(task, "build")], None, None)
            .unwrap();
        let (check, _) = db
            .begin_failure_check_with_target(reply, "timeout", None)
            .unwrap();
        db.append_reply(check, "Build verified").unwrap();

        // Cap only this SQLite connection. Force a real SQLITE_FULL after
        // the message and verdict updates, inside the same transaction.
        db.conn
            .lock()
            .execute_batch(
                "CREATE TABLE filler(data BLOB);
                 CREATE TRIGGER fill_disk BEFORE INSERT ON chat_attention BEGIN
                    INSERT INTO filler VALUES(zeroblob(262144));
                 END;
                 PRAGMA max_page_count=1;",
            )
            .unwrap();
        let verdict = Some(FailureVerdict::FalseNegative);
        let err = db
            .finish_reply_with_failure_verdict(check, ReplyStatus::Completed, None, false, verdict)
            .unwrap_err();
        assert_eq!(
            err.downcast_ref::<rusqlite::Error>()
                .unwrap()
                .sqlite_error_code(),
            Some(rusqlite::ErrorCode::DiskFull)
        );
        assert!(db.retry_pending_finishes().is_empty());
        assert!(db.finish_reply(check, ReplyStatus::Stopped, None).is_err());
        let check_result = || {
            let chat = db.chat(c.id).unwrap().unwrap();
            assert_eq!(chat.active_subagents, 0);
            assert!(chat.active_messages.is_empty());
            assert!(chat.active_from.is_none());
            let t = db
                .context_tasks(c.id, None, Some(task), 1)
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(
                (t.id, t.status, t.failure_verdict),
                (check, ReplyStatus::Completed, verdict)
            );
            let m = db.messages(c.id, None).unwrap().pop().unwrap();
            assert_eq!(
                (m.id, m.status, m.failure_verdict),
                (check, ReplyStatus::Completed, verdict)
            );
            assert_eq!(m.text, "Build verified");
        };
        check_result();
        db.conn
            .lock()
            .execute_batch("PRAGMA max_page_count=10000;")
            .unwrap();
        assert_eq!(db.retry_pending_finishes(), HashSet::from([c.id]));
        assert!(db.retry_pending_finishes().is_empty());
        check_result();
        assert!(db.mark_read(c.id, &[check]).unwrap());
    }

    #[test]
    fn deferred_finishes_keep_errors_and_questions_and_respect_later_repairs() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let start = || {
            db.start_turn(c.id, &c.target, Uuid::new_v4(), "go")
                .unwrap()
        };
        let (failed, question, repaired) = (start(), start(), start());
        db.append_reply(question, "Which device?").unwrap();
        db.conn
            .lock()
            .execute_batch("PRAGMA query_only=ON;")
            .unwrap();
        assert!(
            db.finish_reply(failed, ReplyStatus::Failed, Some("no space"))
                .is_err()
        );
        assert!(
            db.finish_reply_with_input(question, ReplyStatus::Completed, None, true)
                .is_err()
        );
        assert!(
            db.finish_reply(repaired, ReplyStatus::Completed, None)
                .is_err()
        );
        assert_eq!(
            db.messages(c.id, None).unwrap()[1].error.as_deref(),
            Some("no space")
        );
        {
            let conn = db.conn.lock();
            conn.execute_batch("PRAGMA query_only=OFF;").unwrap();
            conn.execute(
                "UPDATE messages SET status='interrupted' WHERE id=?",
                [repaired],
            )
            .unwrap();
        }
        assert_eq!(db.retry_pending_finishes(), HashSet::from([c.id]));
        let rows = db.messages(c.id, None).unwrap();
        assert_eq!(rows[1].status, ReplyStatus::Failed);
        assert_eq!(rows[1].error.as_deref(), Some("no space"));
        assert!(rows[3].needs_input);
        assert_eq!(rows[5].status, ReplyStatus::Interrupted);
        assert!(!rows[5].unread);
        assert!(db.pending_finishes.lock().is_empty());
    }

    #[test]
    fn repeated_skill_openers_stay_in_the_transcript_but_do_not_prime_new_turns() {
        let db = AceStore::open_in_memory().unwrap();
        let chat = thread(&db);
        let request = Uuid::new_v4();
        let user = "I'll use the ACE controller skill to illustrate the problem.";
        let answer = "I’ll use the `ace-controller` skill to check.\n\nApproval needed.";
        let check = "I'll use the ACE controller skill.\n\nStill waiting.";
        let id = db.start_turn(chat.id, &chat.target, request, user).unwrap();
        db.append_reply(id, answer).unwrap();
        let (id, tail) = db.begin_completion_check(id).unwrap();
        assert_eq!(tail, "I’ll check.\n\nApproval needed.");
        db.append_reply(id, check).unwrap();
        db.finish_reply(id, ReplyStatus::Completed, None).unwrap();
        let context = db.context(chat.id).unwrap();
        assert!(context.contains(user) && context.contains(&tail));
        assert!(context.contains("Completion check: Still waiting."));
        let rows = db.message_page(chat.id, None, Some(request)).unwrap();
        assert_eq!(rows[1].text, answer);
        assert_eq!(rows[2].text, check);
        for text in [
            "I’ll use the ACE controller skill because you asked.",
            "I’ll use the ACE controller skill.",
            "I’ll use the other skill to check.",
            "> I’ll use the ace-controller skill to check.",
            "Example\n\nI’ll use the ace-controller skill to check.",
        ] {
            assert_eq!(concise_reply(text), text);
        }
    }

    #[test]
    fn progress_survives_recovery_but_never_enters_the_answer_or_prompt() {
        let db = AceStore::open_in_memory().unwrap();
        let chat = thread(&db);
        let request = Uuid::new_v4();
        let task = Uuid::new_v4();
        let reply = db
            .save_turn(
                chat.id,
                &chat.target,
                request,
                "inspect",
                Assignment {
                    task_id: Some(task),
                    ..Default::default()
                },
            )
            .unwrap();
        let progress = serde_json::from_value(serde_json::json!({
            "revision": 2, "omitted": 0,
            "steps": [{"action":"tool", "at":Utc::now(), "finished":true, "name":"test_tool"}]
        }))
        .unwrap();
        db.set_task_progress(reply, &progress, Some((0, "tool result".into())))
            .unwrap();
        db.set_reasoning_summary(reply, "public summary").unwrap();
        db.append_reply(reply, "answer").unwrap();
        let (_, tail) = db.begin_completion_check(reply).unwrap();
        assert_eq!(tail, "answer");
        db.recover_chats().unwrap();
        let rows = db.message_page(chat.id, None, Some(request)).unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].progress.is_none() && rows[2].progress.is_none());
        assert_eq!(rows[1].text, "answer");
        let saved = rows[1].progress.as_ref().unwrap();
        assert_eq!(saved.steps[0].name.as_deref(), Some("test_tool"));
        for scope in [None, Some(task)] {
            let prompt = db.task_context(chat.id, scope).unwrap();
            assert!(prompt.contains("answer"));
            assert!(!prompt.contains("test_tool") && !prompt.contains("public summary"));
            assert!(!prompt.contains("tool result"));
        }
        assert!(
            !serde_json::to_string(&rows)
                .unwrap()
                .contains("tool result")
        );
        assert_eq!(
            db.tool_outputs(chat.id, reply, 0, 0).unwrap(),
            vec![(0, "tool result".into())]
        );
        assert!(
            db.tool_outputs(Uuid::new_v4(), reply, 0, 0)
                .unwrap()
                .is_empty()
        );
        assert!(db.tool_outputs(chat.id, reply, 1, 2).unwrap().is_empty());
        let mut next = progress;
        next.omitted = 1;
        db.set_task_progress(reply, &next, Some((1, "next".into())))
            .unwrap();
        assert_eq!(
            db.tool_outputs(chat.id, reply, 0, 1).unwrap(),
            vec![(1, "next".into())]
        );
    }
    #[test]
    fn queued_follow_up_is_scoped_to_one_pass_and_never_replayed_after_recovery() {
        let db = AceStore::open_in_memory().unwrap();
        let chat = thread(&db);
        let task = Uuid::new_v4();
        let send = |task, queue_after, text: &str| {
            db.save_turn(
                chat.id,
                &chat.target,
                Uuid::new_v4(),
                text,
                Assignment {
                    task_id: Some(task),
                    queue_after,
                    ..Default::default()
                },
            )
        };
        let active = send(task, None, "Original task").unwrap();
        let sibling = send(Uuid::new_v4(), None, "Independent work").unwrap();
        assert!(send(task, Some(sibling), "Wrong pass").is_err());
        let queued = send(task, Some(active), "Unsent correction").unwrap();
        assert!(db.start_queued_turn(sibling, queued).is_err());
        assert!(db.start_queued_turn(active, sibling).is_err());
        assert_eq!(
            db.chat(chat.id).unwrap().unwrap().active_messages,
            [active, sibling]
        );
        db.recover_chats().unwrap();
        let history = db.messages(chat.id, None).unwrap();
        assert_eq!(history[1].status, ReplyStatus::Interrupted);
        assert_eq!(history[5].status, ReplyStatus::Skipped);
        assert!(
            !db.task_context(chat.id, Some(task))
                .unwrap()
                .contains("Unsent correction")
        );
        assert!(db.start_queued_turn(active, queued).is_err());
        assert!(
            db.chat(chat.id)
                .unwrap()
                .unwrap()
                .active_messages
                .is_empty()
        );
    }

    #[test]
    fn parallel_turns_are_scoped_atomic_and_interrupted_on_restart() {
        let db = AceStore::open_in_memory().unwrap();
        let a = thread(&db);
        let b = thread(&db);
        let submit = |c: &Chat, task, adjusts, text: &str| {
            db.save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                text,
                Assignment {
                    task_id: Some(task),
                    adjusts,
                    ..Default::default()
                },
            )
        };
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let one = submit(&a, first, None, "one").unwrap();
        let two = submit(&a, second, None, "two").unwrap();
        assert_eq!(
            db.chat(a.id).unwrap().unwrap().active_messages,
            vec![one, two]
        );
        assert!(submit(&a, first, None, "duplicate").is_err());
        assert!(submit(&a, first, Some(two), "wrong task").is_err());
        assert!(submit(&b, first, Some(one), "wrong chat").is_err());
        db.append_reply(one, "progress").unwrap();
        let revised = submit(&a, first, Some(one), "change").unwrap();
        assert_eq!(db.chat(a.id).unwrap().unwrap().active_subagents, 2);
        assert_eq!(db.chat(b.id).unwrap().unwrap().active_subagents, 0);
        assert!(db.append_reply(one, "too late").is_err());
        assert!(
            db.task_context(a.id, Some(first))
                .unwrap()
                .contains("progress")
        );
        db.finish_reply(revised, ReplyStatus::Completed, None)
            .unwrap();
        assert_eq!(db.chat(a.id).unwrap().unwrap().active_message, Some(two));
        db.recover_chats().unwrap();
        assert_eq!(db.chat(a.id).unwrap().unwrap().active_message, None);
        assert_eq!(db.chat(a.id).unwrap().unwrap().active_subagents, 0);
        assert_eq!(
            db.messages(a.id, None).unwrap()[3].status,
            ReplyStatus::Interrupted
        );
    }
    #[test]
    fn long_task_history_keeps_the_scoped_goal_and_newest_correction() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let first = db
            .start_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Audit logs. Sort contacts.",
            )
            .unwrap();
        let task = Uuid::new_v4();
        let replies = db
            .delegate_turn(
                c.id,
                first,
                &[(Uuid::new_v4(), "Audit logs."), (task, "Sort contacts.")],
                None,
                None,
            )
            .unwrap();
        let mut last = replies[1];
        for i in 0..13 {
            db.append_reply(last, &"🟢".repeat(5000)).unwrap();
            let correction = format!("Change {i} {} Do not publish.", "🌐".repeat(3000));
            last = db
                .save_turn(
                    c.id,
                    &c.target,
                    Uuid::new_v4(),
                    &correction,
                    Assignment {
                        task_id: Some(task),
                        adjusts: Some(last),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        db.recover_chats().unwrap();
        let ctx = db.task_context(c.id, Some(task)).unwrap();
        assert!(ctx.len() <= 32768);
        assert!(ctx.contains("Sort contacts.") && !ctx.contains("Audit logs."));
        assert!(ctx.contains("Change 12 ") && ctx.contains("Do not publish."));
        assert!(ctx.contains("interrupted"));
        assert!(!db.context(c.id).unwrap().contains("Change 12 "));
        let tasks = db.context_tasks(c.id, None, None, 10).unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, last);
        assert_eq!(tasks[0].goal, "Sort contacts.");
        assert_eq!(tasks[1].goal, "Audit logs.");
        assert_eq!(tasks[0].goal_message_id, tasks[1].goal_message_id);
        let history = db.filtered_messages(c.id, None, None, Some(task)).unwrap();
        assert_eq!(history.len(), 27);
        assert!(history.iter().all(|m| m.task_id == Some(task)));
        assert!(history.iter().all(|m| !m.text.contains("Audit logs.")));
        let other = thread(&db);
        assert!(
            db.context_tasks(other.id, None, Some(task), 10)
                .unwrap()
                .is_empty()
        );
        assert!(
            db.filtered_messages(other.id, None, None, Some(task))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn tasks_include_old_blockers_and_running_work_outside_the_recent_page() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let start = |goal| {
            db.save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                goal,
                Assignment {
                    task_id: Some(Uuid::new_v4()),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let question = start("Which colour?");
        db.finish_reply_with_input(question, ReplyStatus::Completed, None, true)
            .unwrap();
        let running = start("Deploy");
        for _ in 0..42 {
            let last = start("Check");
            db.finish_reply(last, ReplyStatus::Completed, None).unwrap();
        }
        let tasks = db.context_tasks(c.id, None, None, 40).unwrap();
        assert_eq!(tasks.len(), 42);
        assert_eq!(tasks[40].id, running);
        assert_eq!(tasks[41].id, question);
        assert!(tasks[41].needs_input);
        let older = db
            .context_tasks(c.id, Some(tasks[39].id), None, 40)
            .unwrap();
        assert_eq!(older.len(), 4);
        assert!(older.iter().all(|t| t.id < tasks[39].id));
    }

    #[test]
    fn older_worker_continuation_does_not_displace_newer_instructions() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let task = Uuid::new_v4();
        let first = db
            .save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Original scope",
                Assignment {
                    task_id: Some(task),
                    ..Default::default()
                },
            )
            .unwrap();
        let newer = db
            .start_turn(c.id, &c.target, Uuid::new_v4(), "Do not publish")
            .unwrap();
        db.append_reply(newer, &"x".repeat(17000)).unwrap();
        db.finish_reply(newer, ReplyStatus::Completed, None)
            .unwrap();
        let (check, _) = db.begin_completion_check(first).unwrap();
        let last = db
            .continue_task_after_check(c.id, check, task, &c.target, "Test first")
            .unwrap();
        db.append_reply(last, &"y".repeat(17000)).unwrap();
        db.finish_reply(last, ReplyStatus::Completed, None).unwrap();

        let ctx = db.context(c.id).unwrap();
        assert!(ctx.contains("Do not publish"));
        assert!(ctx.len() <= 32768);
        let choices = db.intent_history(c.id, None, i64::MAX).unwrap();
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0].request, "Do not publish");
        assert_eq!(choices[1].request, "Original scope");
        assert!(choices[1].reply_tail.starts_with('y'));
    }

    #[test]
    fn sibling_tasks_never_inherit_late_check_results_or_stale_card_answers() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let start = |task| {
            db.save_turn(
                c.id,
                &c.target,
                Uuid::new_v4(),
                "Analyze",
                Assignment {
                    task_id: Some(task),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let (check, _) = db.begin_completion_check(start(a)).unwrap();
        start(b);
        db.append_reply(check, "Choose a layout?").unwrap();
        db.finish_reply_with_input(check, ReplyStatus::Completed, None, true)
            .unwrap();
        assert!(
            !db.task_context(c.id, Some(b))
                .unwrap()
                .contains("Choose a layout?")
        );
        assert!(
            db.intent_history(c.id, Some(b), i64::MAX)
                .unwrap()
                .is_empty()
        );
        assert_eq!(db.task_for_reply(c.id, check).unwrap(), Some(a));
        assert!(db.card_reply(c.id, check, Some(a)).unwrap().unwrap().1);
        start(a);
        assert!(db.card_reply(c.id, check, Some(a)).unwrap().is_none());
    }

    #[test]
    fn split_request_retries_include_all_workers_and_their_checks() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let request = Uuid::new_v4();
        let first = db.start_turn(c.id, &c.target, request, "a b c d").unwrap();
        let parts = ["a", "b", "c", "d"].map(|scope| (Uuid::new_v4(), scope));
        let replies = db.delegate_turn(c.id, first, &parts, None, None).unwrap();
        for ((task, _), mut reply) in parts.into_iter().zip(replies) {
            for _ in 0..3 {
                let (check, _) = db.begin_completion_check(reply).unwrap();
                reply = db
                    .continue_task_after_check(c.id, check, task, &c.target, "Keep going.")
                    .unwrap();
            }
            let (check, _) = db.begin_completion_check(reply).unwrap();
            db.finish_reply(check, ReplyStatus::Completed, None)
                .unwrap();
        }
        let page = db.message_page(c.id, None, Some(request)).unwrap();
        assert_eq!(page.len(), 33);
        assert_eq!(page[0].role, "user");
        assert_eq!(db.messages(c.id, None).unwrap().len(), 30);
        assert_eq!(db.intent_history(c.id, None, i64::MAX).unwrap().len(), 4);
    }

    #[test]
    fn completion_check_stays_with_original_turn_and_cannot_repeat() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let request = Uuid::new_v4();
        let reply = db.start_turn(c.id, &c.target, request, "test").unwrap();
        db.append_reply(reply, &"🟢".repeat(5000)).unwrap();
        let mut next = c.target.clone();
        next.provider = Provider::ClaudeCode;
        db.set_chat_target(c.id, &next).unwrap();
        let (check, tail) = db.begin_completion_check(reply).unwrap();
        assert_eq!(tail.chars().count(), 4096);
        assert!(db.begin_completion_check(reply).is_err());
        assert!(db.begin_completion_check(check).is_err());
        let current = db.chat(c.id).unwrap().unwrap();
        assert_eq!(current.active_message, Some(check));
        assert_eq!(current.target, next);
        let messages = db.messages(c.id, None).unwrap();
        assert_eq!(messages[2].target, c.target);
        assert_eq!(messages[2].request_id, request);
        db.append_reply(check, "verification complete").unwrap();
        db.finish_reply(check, ReplyStatus::Completed, None)
            .unwrap();
        assert!(db.context(c.id).unwrap().contains("verification complete"));
        db.set_completion_check(c.id, false).unwrap();
        assert!(!db.chat(c.id).unwrap().unwrap().completion_check);
        assert!(thread(&db).completion_check);
    }
    #[test]
    fn recovery_pagination_and_history_budget() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        for i in 0..50 {
            let reply = db
                .start_turn(c.id, &c.target, Uuid::new_v4(), &format!("test {i}"))
                .unwrap();
            db.append_reply(reply, &"🌐".repeat(5000)).unwrap();
            db.finish_reply(reply, ReplyStatus::Completed, None)
                .unwrap();
        }
        db.start_turn(c.id, &c.target, Uuid::new_v4(), "interrupted")
            .unwrap();
        let intent = db.intent_history(c.id, None, i64::MAX).unwrap();
        assert_eq!(intent.len(), 48);
        assert_eq!(intent[0].request, "test 49");
        assert_eq!(intent.last().unwrap().request, "test 2");
        assert_eq!(intent[0].reply_tail.chars().count(), 4096);
        assert!(
            db.intent_history(thread(&db).id, None, i64::MAX)
                .unwrap()
                .is_empty()
        );
        assert_eq!(db.intent_history(c.id, None, 6).unwrap().len(), 2);
        assert_eq!(db.chat(c.id).unwrap().unwrap().active_message, Some(102));
        db.recover_chats().unwrap();
        let page = db.messages(c.id, None).unwrap();
        assert_eq!(page.len(), 30);
        assert_eq!(page.last().unwrap().status, ReplyStatus::Interrupted);
        assert_eq!(
            db.messages(c.id, Some(page[0].id))
                .unwrap()
                .last()
                .unwrap()
                .id,
            page[0].id - 1
        );
        let context = db.context(c.id).unwrap();
        assert!(
            context.len() <= 32768
                && context.contains("test 49")
                && !context.contains("interrupted")
        );
    }
    #[test]
    fn web_reservation_expires_without_authorising_a_device() -> Result<()> {
        let db = AceStore::open_in_memory()?;
        db.web_link_seed(&[3; 32])?;
        let now = Utc::now().timestamp();
        db.issue_web_invite("room", "code", now + 300)?;
        assert!(db.reserve_web_invite("room", "code", "pending")?);
        assert_eq!(db.cancellable_web_invite("room")?.as_deref(), Some("code"));
        let expires: i64 =
            db.conn
                .lock()
                .query_row("SELECT expires FROM web_link_invites", [], |r| r.get(0))?;
        assert!(expires <= Utc::now().timestamp() + 15);
        db.conn
            .lock()
            .execute("UPDATE web_link_invites SET expires=?", [now - 1])?;
        assert!(db.cancellable_web_invite("room")?.is_none());
        assert!(!db.confirm_web_device("room", "code", "pending", "Late")?);
        assert!(!db.reserve_web_invite("room", "code", "retry")?);
        assert!(db.devices()?.is_empty());
        Ok(())
    }

    #[test]
    fn device_lookup_distinguishes_unavailable_storage_from_revocation() -> Result<()> {
        let db = AceStore::open_in_memory()?;
        assert!(!db.check_device("missing")?);
        db.conn.lock().execute("DROP TABLE devices", [])?;
        assert!(db.check_device("unavailable").is_err());
        assert!(!db.device_valid("unavailable"));
        Ok(())
    }

    #[test]
    fn pairing_is_single_use_expiring_and_revocable() {
        let db = AceStore::open_in_memory().unwrap();
        db.issue_invite("expired", 0).unwrap();
        assert!(!db.redeem("expired", "one", "device").unwrap());
        db.issue_invite("valid", Utc::now().timestamp() + 900)
            .unwrap();
        assert!(db.redeem("valid", "two", "tablet").unwrap());
        assert!(!db.redeem("valid", "three", "copy").unwrap());
        assert!(db.device_valid("two"));
        db.revoke(db.devices().unwrap()[0].id).unwrap();
        assert!(!db.device_valid("two"));
    }

    #[test]
    fn per_context_loop_config_persists_and_clears() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        assert!(db.chat(c.id).unwrap().unwrap().loop_config.is_none());
        let cfg = ChatLoopConfig {
            methodology: ace_protocol::MethodologyPreset::RalphPerpetual,
            verify_command: Some("cargo test".into()),
            infinite: false,
            max_iterations: Some(6),
            iteration_timeout_minutes: Some(30),
            breaker_threshold: 3,
            cooldown_secs: 3,
            adversarial_review: true,
            isolate_worktree: false,
            clarify_before_run: true,
            active_loop_id: None,
        };
        db.set_chat_loop(c.id, Some(&cfg)).unwrap();
        assert_eq!(
            db.chat(c.id).unwrap().unwrap().loop_config.as_ref(),
            Some(&cfg)
        );
        db.set_chat_loop(c.id, None).unwrap();
        assert!(db.chat(c.id).unwrap().unwrap().loop_config.is_none());
    }

    #[test]
    fn approval_countdown_cannot_replace_a_timer_or_survive_disabling_intent() {
        let db = AceStore::open_in_memory().unwrap();
        let chat = thread(&db);
        let other = thread(&db);
        let on = AssumedIntentConfig {
            enabled: true,
            timeout_minutes: 15,
        };
        db.set_assumed_intent(chat.id, &on).unwrap();
        let now = Utc::now();
        let question = || {
            let id = db
                .start_turn(chat.id, &chat.target, Uuid::new_v4(), "Review")
                .unwrap();
            db.append_reply(id, "Send?").unwrap();
            db.finish_reply_with_input(id, ReplyStatus::Completed, None, true)
                .unwrap();
            PendingClarification {
                message_id: id,
                approved: true,
                recommended_answer: "Send".into(),
                summary: "Send".into(),
                proceed_at: now + chrono::Duration::minutes(15),
            }
        };
        let first = question();
        let second = question();
        assert!(
            db.set_pending_clarification(other.id, Some(&first))
                .is_err()
        );
        db.set_pending_clarification(chat.id, Some(&first)).unwrap();
        assert_eq!(
            db.chat(chat.id)
                .unwrap()
                .unwrap()
                .pending_clarification
                .as_ref()
                .map(|p| (p.message_id, p.approved)),
            Some((first.message_id, true))
        );
        assert!(
            db.set_pending_clarification(chat.id, Some(&second))
                .is_err()
        );
        // Card stays open to direct immediate taps while the timer counts down.
        assert_eq!(
            db.card_reply(chat.id, first.message_id, None).unwrap(),
            Some(("Send?".into(), true))
        );
        let rem = db
            .take_due_reminders(
                now + chrono::Duration::minutes(11),
                chrono::Duration::minutes(5),
            )
            .unwrap();
        assert!(rem[0].1.approved);
        let snoozed = db
            .snooze_pending_clarification(
                chat.id,
                chrono::Duration::minutes(15),
                now,
                chrono::Duration::hours(24),
            )
            .unwrap()
            .unwrap();
        assert!(snoozed.approved);
        db.set_assumed_intent(chat.id, &AssumedIntentConfig::default())
            .unwrap();
        db.set_assumed_intent(chat.id, &on).unwrap();
        assert!(
            db.take_due_clarifications(now + chrono::Duration::hours(1))
                .unwrap()
                .is_empty()
        );
        db.set_pending_clarification(chat.id, Some(&second))
            .unwrap();
        let due = db
            .take_due_clarifications(now + chrono::Duration::hours(1))
            .unwrap();
        assert_eq!(due.len(), 1);
        assert!(due[0].1.approved);
        assert_eq!(due[0].1.message_id, second.message_id);
        assert!(
            db.chat(chat.id)
                .unwrap()
                .unwrap()
                .pending_clarification
                .is_none()
        );
    }

    #[test]
    fn assumed_intent_persists_arms_and_claims_due_once() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        assert!(db.chat(c.id).unwrap().unwrap().assumed_intent.is_none());

        let cfg = AssumedIntentConfig {
            enabled: true,
            timeout_minutes: 30,
        };
        db.set_assumed_intent(c.id, &cfg).unwrap();
        let loaded = db.chat(c.id).unwrap().unwrap();
        assert_eq!(loaded.assumed_intent.as_ref(), Some(&cfg));

        let now = Utc::now();
        let due_at = now + chrono::Duration::seconds(10);
        let pending = PendingClarification {
            approved: false,
            message_id: 42,
            recommended_answer: "Proceed with PostgreSQL".into(),
            summary: "Use PostgreSQL".into(),
            proceed_at: due_at,
        };
        db.set_pending_clarification(c.id, Some(&pending)).unwrap();
        assert!(
            db.chat(c.id)
                .unwrap()
                .unwrap()
                .pending_clarification
                .is_some()
        );

        // Not due yet
        assert!(db.take_due_clarifications(now).unwrap().is_empty());

        // Due at deadline — claimed atomically once
        let claimed = db
            .take_due_clarifications(due_at + chrono::Duration::seconds(1))
            .unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].0, c.id);
        assert_eq!(claimed[0].1.recommended_answer, "Proceed with PostgreSQL");
        assert!(
            db.take_due_clarifications(due_at + chrono::Duration::seconds(2))
                .unwrap()
                .is_empty()
        );
        assert!(
            db.chat(c.id)
                .unwrap()
                .unwrap()
                .pending_clarification
                .is_none()
        );

        // Disabling clears any armed pending clarification
        db.set_pending_clarification(c.id, Some(&pending)).unwrap();
        db.set_assumed_intent(
            c.id,
            &AssumedIntentConfig {
                enabled: false,
                timeout_minutes: 15,
            },
        )
        .unwrap();
        let disabled = db.chat(c.id).unwrap().unwrap();
        assert!(!disabled.assumed_intent.unwrap().enabled);
        assert!(disabled.pending_clarification.is_none());
    }

    #[test]
    fn host_default_assumed_intent_and_five_minute_reminder_work_once() {
        let db = AceStore::open_in_memory().unwrap();
        let initial = db.default_assumed_intent().unwrap();
        assert!(!initial.enabled);
        assert_eq!(initial.timeout_minutes, 30);

        let updated = AssumedIntentConfig {
            enabled: true,
            timeout_minutes: 45,
        };
        db.set_default_assumed_intent(&updated).unwrap();
        assert_eq!(db.default_assumed_intent().unwrap(), updated);

        // 30-min context gets a 5-min reminder once when entering the 5-min lead window
        let c = thread(&db);
        db.set_assumed_intent(
            c.id,
            &AssumedIntentConfig {
                enabled: true,
                timeout_minutes: 30,
            },
        )
        .unwrap();
        let start = Utc::now();
        let proceed_at = start + chrono::Duration::minutes(30);
        let pending = PendingClarification {
            approved: false,
            message_id: 99,
            recommended_answer: "Proceed with option A".into(),
            summary: "Use Option A".into(),
            proceed_at,
        };
        db.set_pending_clarification(c.id, Some(&pending)).unwrap();

        let lead = chrono::Duration::minutes(5);
        // 10 minutes before deadline -> not due yet
        assert!(
            db.take_due_reminders(proceed_at - chrono::Duration::minutes(10), lead)
                .unwrap()
                .is_empty()
        );
        // 4 minutes before deadline -> fires once!
        let rem = db
            .take_due_reminders(proceed_at - chrono::Duration::minutes(4), lead)
            .unwrap();
        assert_eq!(rem.len(), 1);
        assert_eq!(rem[0].0, c.id);
        // Second call in same window -> already sent!
        assert!(
            db.take_due_reminders(proceed_at - chrono::Duration::minutes(2), lead)
                .unwrap()
                .is_empty()
        );

        // Short <= 5 min context must NOT emit duplicate reminder
        let short = thread(&db);
        db.set_assumed_intent(
            short.id,
            &AssumedIntentConfig {
                enabled: true,
                timeout_minutes: 5,
            },
        )
        .unwrap();
        let short_pending = PendingClarification {
            approved: false,
            message_id: 100,
            recommended_answer: "Proceed".into(),
            summary: "Proceed".into(),
            proceed_at: start + chrono::Duration::minutes(5),
        };
        db.set_pending_clarification(short.id, Some(&short_pending))
            .unwrap();
        assert!(
            db.take_due_reminders(start + chrono::Duration::minutes(1), lead)
                .unwrap()
                .is_empty()
        );

        // Snoozing +15m extends deadline and re-arms the 5-minute reminder
        let snoozed = db
            .snooze_pending_clarification(
                short.id,
                chrono::Duration::minutes(15),
                start + chrono::Duration::minutes(2),
                chrono::Duration::hours(24),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            snoozed.proceed_at.timestamp_millis(),
            (start + chrono::Duration::minutes(20)).timestamp_millis()
        );
        let snoozed_rem = db
            .take_due_reminders(snoozed.proceed_at - chrono::Duration::minutes(3), lead)
            .unwrap();
        assert_eq!(snoozed_rem.len(), 1);
        assert_eq!(snoozed_rem[0].0, short.id);
    }

    #[test]
    fn subagent_target_persists_resets_and_orchestrator_continuations_preserve_request_identity() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        assert!(c.subagent_target.is_none());
        assert_eq!(c.effective_subagent_target(), &c.target);

        let worker = ChatTarget {
            provider: Provider::ClaudeCode,
            model: Some("sonnet".into()),
            options: ace_protocol::ChatOptions {
                mode: Some("acceptEdits".into()),
                effort: Some("medium".into()),
                ..Default::default()
            },
        };
        db.set_chat_subagent_target(c.id, Some(&worker)).unwrap();
        let loaded = db.chat(c.id).unwrap().unwrap();
        assert_eq!(loaded.subagent_target.as_ref(), Some(&worker));
        assert_eq!(loaded.effective_subagent_target(), &worker);

        let req = Uuid::new_v4();
        let task = Uuid::new_v4();
        let r1 = db
            .save_turn(
                c.id,
                &c.target,
                req,
                "Build storage layer",
                Assignment {
                    task_id: Some(task),
                    new_task: true,
                    worker_target: Some(worker.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        db.append_reply(r1, "Should I use SQLite WAL mode?")
            .unwrap();
        let (orch_id, r2) = db
            .continue_task_with_orchestrator(
                c.id,
                r1,
                task,
                &c.target,
                &worker,
                "Yes, enable WAL mode and continue.",
            )
            .unwrap();
        db.append_reply(r2, "Implemented WAL mode.").unwrap();
        let (check_id, _) = db
            .begin_completion_check_with_target(r2, Some(&c.target))
            .unwrap();
        let r3 = db
            .continue_task_after_check(
                c.id,
                check_id,
                task,
                &worker,
                "Orchestrator sent subagent back to continue:\n\nAdd unit test for WAL.",
            )
            .unwrap();
        db.append_reply(r3, "Added WAL unit test and verified.")
            .unwrap();
        db.finish_reply(r3, ReplyStatus::Completed, None).unwrap();

        let page = db.message_page(c.id, None, Some(req)).unwrap();
        assert_eq!(page.len(), 6);
        assert_eq!(page[0].role, "user");
        assert_eq!(page[0].target, c.target);
        assert_eq!(page[1].id, r1);
        assert_eq!(page[1].target, worker);
        assert_eq!(page[2].id, orch_id);
        assert_eq!(page[2].role, "orchestrator");
        assert_eq!(page[2].target, c.target);
        assert_eq!(page[2].task_id, Some(task));
        assert_eq!(page[2].request_id, req);
        assert!(page[2].task_scope.is_none());
        assert_eq!(page[3].id, r2);
        assert_eq!(page[3].target, worker);
        assert_eq!(page[3].request_id, req);
        assert!(page[3].task_scope.is_none());
        assert_eq!(page[4].id, check_id);
        assert_eq!(page[4].role, "check");
        assert_eq!(page[4].target, c.target);
        assert_eq!(page[5].id, r3);
        assert_eq!(page[5].target, worker);
        assert_eq!(page[5].request_id, req);

        let ctx = db.context(c.id).unwrap();
        assert!(ctx.contains("Orchestrator: Yes, enable WAL mode and continue."));
        assert!(ctx.contains("Added WAL unit test and verified."));
        assert_eq!(ctx.matches("Build storage layer").count(), 1);
        let choices = db.intent_history(c.id, Some(task), i64::MAX).unwrap();
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].reply_tail, page[5].text);

        db.set_chat_subagent_target(c.id, None).unwrap();
        let reset = db.chat(c.id).unwrap().unwrap();
        assert!(reset.subagent_target.is_none());
        assert_eq!(reset.effective_subagent_target(), &reset.target);
    }

    #[test]
    fn archive_context_preserves_history_pauses_schedules_and_clears_countdowns() {
        let db = AceStore::open_in_memory().unwrap();
        let ws = db
            .register_workspace("/tmp/ace/topic", "/tmp/ace", "topic", Some("topic"))
            .unwrap();
        let c1 = thread(&db);
        let c2 = thread(&db);
        let reply = db
            .start_turn(c1.id, &c1.target, Uuid::new_v4(), "keep this message")
            .unwrap();
        // Archiving must fail while a turn is still running.
        assert!(db.set_chat_archived(c1.id, true).is_err());

        db.append_reply(reply, "preserved answer").unwrap();
        db.finish_reply(reply, ReplyStatus::Completed, None)
            .unwrap();
        db.set_assumed_intent(
            c1.id,
            &AssumedIntentConfig {
                enabled: true,
                timeout_minutes: 15,
            },
        )
        .unwrap();
        let soon = Utc::now() + chrono::Duration::minutes(2);
        db.set_pending_clarification(
            c1.id,
            Some(&PendingClarification {
                message_id: reply,
                approved: false,
                recommended_answer: "Proceed".into(),
                summary: "Recommended action".into(),
                proceed_at: soon,
            }),
        )
        .unwrap();
        let job: super::super::Schedule = serde_json::from_value(serde_json::json!({
            "id": Uuid::new_v4(),
            "revision": 1,
            "chat_id": c1.id,
            "kind": "subagent",
            "workspace_id": ws.id,
            "target": c1.target,
            "name": "Nightly check",
            "prompt": "Check build",
            "cron": "0 9 * * *",
            "timezone": "UTC",
            "next_run": soon,
            "paused": false,
            "run_now": true,
            "request_id": Uuid::new_v4()
        }))
        .unwrap();
        db.create_schedule(&job, None).unwrap();

        let outcome = db.set_chat_archived(c1.id, true).unwrap();
        assert!(outcome.changed);
        assert!(outcome.schedules_paused);
        assert!(!outcome.schedule_run_restored);

        let archived = db.chat(c1.id).unwrap().unwrap();
        assert!(archived.archived);
        assert!(archived.pending_clarification.is_none());
        assert_eq!(db.chats(0, Some(ws.id)).unwrap().len(), 1);
        assert_eq!(db.chats(0, Some(ws.id)).unwrap()[0].id, c2.id);
        let archived_list = db
            .chats_filtered(0, Some(ws.id), ChatArchiveFilter::Archived)
            .unwrap();
        assert_eq!(archived_list.len(), 1);
        assert_eq!(archived_list[0].id, c1.id);
        assert_eq!(
            db.chats_filtered(0, Some(ws.id), ChatArchiveFilter::All)
                .unwrap()
                .len(),
            2
        );
        let ws_after = db.workspace(ws.id).unwrap().unwrap();
        assert_eq!(ws_after.chats, 1);
        assert_eq!(ws_after.archived_chats, 1);
        assert_eq!(db.messages(c1.id, None).unwrap().len(), 2);

        let paused_job = db.schedule(job.id).unwrap().unwrap();
        assert!(paused_job.paused);
        assert!(!paused_job.run_now);
        assert_eq!(paused_job.revision, 2);
        let scheduled = db.scheduled_contexts().unwrap();
        assert!(
            scheduled[0].2,
            "scheduled_contexts must report chat_archived=true"
        );

        // Archiving again is a clean no-op.
        let repeat = db.set_chat_archived(c1.id, true).unwrap();
        assert!(!repeat.changed);
        assert!(!repeat.schedules_paused);

        // Restoring returns the context while keeping paused schedules paused.
        let restored = db.set_chat_archived(c1.id, false).unwrap();
        assert!(restored.changed);
        assert!(!restored.schedules_paused);
        assert!(!db.chat(c1.id).unwrap().unwrap().archived);
        assert_eq!(db.chats(0, Some(ws.id)).unwrap().len(), 2);
        assert!(
            db.chats_filtered(0, Some(ws.id), ChatArchiveFilter::Archived)
                .unwrap()
                .is_empty()
        );
        let ws_restored = db.workspace(ws.id).unwrap().unwrap();
        assert_eq!(ws_restored.chats, 2);
        assert_eq!(ws_restored.archived_chats, 0);
        assert!(db.schedule(job.id).unwrap().unwrap().paused);
        assert!(!db.scheduled_contexts().unwrap()[0].2);
    }

    #[test]
    fn incremental_after_window_and_last_message_id_stay_exact() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        assert_eq!(db.chat(c.id).unwrap().unwrap().last_message_id, None);
        let target = c.target.clone();

        let mut reply_ids = Vec::new();
        for i in 0..35 {
            let reply = db
                .start_turn(c.id, &target, Uuid::new_v4(), &format!("turn {i}"))
                .unwrap();
            db.append_reply(reply, &format!("answer {i}")).unwrap();
            db.finish_reply(reply, ReplyStatus::Completed, None)
                .unwrap();
            reply_ids.push(reply);
        }

        let latest = *reply_ids.last().unwrap();
        assert_eq!(
            db.chat(c.id).unwrap().unwrap().last_message_id,
            Some(latest)
        );

        // Asking strictly after the newest message yields empty delta.
        let empty = db
            .filtered_messages_window(c.id, None, Some(latest), None, None)
            .unwrap();
        assert!(empty.is_empty());

        // Asking after an older turn returns only the newer messages in ascending order.
        let anchor = reply_ids[32];
        let delta = db
            .filtered_messages_window(c.id, None, Some(anchor), None, None)
            .unwrap();
        assert_eq!(delta.len(), 4); // user+assistant for turns 33 and 34
        assert!(delta.iter().all(|m| m.id > anchor));
        assert!(delta.windows(2).all(|w| w[0].id < w[1].id));

        // Asking after a far-back message caps at the 30 newest rows.
        let capped = db
            .filtered_messages_window(c.id, None, Some(reply_ids[0]), None, None)
            .unwrap();
        assert_eq!(capped.len(), 30);
        assert_eq!(capped.last().unwrap().id, latest);
    }

    #[test]
    fn history_omits_raw_target_json_compacts_ace_ui_and_avoids_midword_truncation() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        // Turn 1: older exchange with a large ace-ui decision card + hidden prompt.
        let r1 = db
            .start_turn(c.id, &c.target, Uuid::new_v4(), "First decision")
            .unwrap();
        let old_card = "Pick a layout.\n\n```ace-ui\n{\"kind\":\"decision\",\"title\":\"Old Layout\",\"options\":[{\"name\":\"Compact\",\"summary\":\"Dense view\",\"prompt\":\"SECRET_OLD_PROMPT\"},{\"name\":\"Wide\"}]}\n```";
        db.append_reply(r1, old_card).unwrap();
        let (check1, _) = db.begin_completion_check(r1).unwrap();
        let long_check = format!(
            "{} All configuration files preserved cleanly.",
            "checking item ".repeat(90)
        );
        db.append_reply(check1, &long_check).unwrap();
        db.finish_reply(check1, ReplyStatus::Completed, None)
            .unwrap();

        // Turn 2: newest exchange with a decision card the user may answer next.
        let r2 = db
            .start_turn(c.id, &c.target, Uuid::new_v4(), "Deploy now?")
            .unwrap();
        let new_card = "Build ready.\n\n```ace-ui\n{\"kind\":\"decision\",\"requires_approval\":true,\"title\":\"Install on Fold?\",\"options\":[{\"name\":\"Install now\",\"recommended\":true,\"recommended_summary\":\"Fold only\",\"prompt\":\"SECRET_NEW_PROMPT\"},{\"name\":\"Skip\"}]}\n```";
        db.append_reply(r2, new_card).unwrap();
        db.finish_reply(r2, ReplyStatus::Completed, None).unwrap();

        let ctx = db.context(c.id).unwrap();
        // Raw ChatTarget JSON is never emitted in history lines.
        assert!(!ctx.contains("{\"provider\":"));
        assert!(ctx.contains("Assistant: Pick a layout."));
        // Older ace-ui card collapses to header only; hidden prompt never leaks.
        assert!(ctx.contains("[UI decision: Old Layout]"));
        assert!(!ctx.contains("Dense view"));
        assert!(!ctx.contains("SECRET_OLD_PROMPT"));
        // Newest ace-ui card retains compact visible options without hidden prompt or raw JSON.
        assert!(
            ctx.contains(
                "[UI decision: Install on Fold? — options: Install now (Fold only); Skip]"
            )
        );
        // Decision alias fields (`label`, `description`, card-level `recommended_summary`) also compact cleanly.
        let alias_summary = summarize_ace_ui_block(
            r#"{"kind":"decision","title":"Next step","recommended_summary":"Lease GPU briefly","options":[{"label":"Screen now","description":"Run 8 calls","recommended":true},{"label":"Skip","description":"Stay on CPU"}]}"#,
            true,
        )
        .unwrap();
        assert_eq!(
            alias_summary,
            "[UI decision: Next step — options: Screen now (Lease GPU briefly); Skip (Stay on CPU)]"
        );
        assert!(!ctx.contains("SECRET_NEW_PROMPT"));
        assert!(!ctx.contains("```ace-ui"));
        // Stored transcript remains 100% verbatim.
        let msgs = db.messages(c.id, None).unwrap();
        assert_eq!(msgs[1].text, old_card);
        assert_eq!(msgs[4].text, new_card);
        // Oversized completion check snaps cleanly to a word boundary with leading ellipsis.
        let check_line = ctx
            .lines()
            .find(|l| l.starts_with("Completion check: "))
            .expect("missing check line");
        assert!(check_line.starts_with("Completion check: … "));
        let after_ellipsis = check_line.trim_start_matches("Completion check: … ");
        assert!(
            after_ellipsis.starts_with("checking ") || after_ellipsis.starts_with("item "),
            "sliced mid-word: {after_ellipsis}"
        );
        // Budgeted context stays strictly within requested cap.
        let small = db
            .context_before_budget(c.id, None, i64::MAX, 4096)
            .unwrap();
        assert!(small.len() <= 4096);
        // Temporal bound excludes check1 when `before == check1`.
        let before_check = db.context_before(c.id, None, check1).unwrap();
        assert!(before_check.contains("First decision"));
        assert!(!before_check.contains("Completion check:"));
    }

    #[test]
    fn delegate_turn_with_targets_and_failure_handoff_persist_distinct_targets() {
        use ace_protocol::{AgentProviderKind, ChatOptions};
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let orch = c.target.clone();
        let cheap = ChatTarget {
            provider: AgentProviderKind::Custom,
            model: Some("mini".into()),
            options: ChatOptions {
                launcher: Some("cheap".into()),
                effort: Some("low".into()),
                ..Default::default()
            },
        };
        let strong = ChatTarget {
            provider: AgentProviderKind::Custom,
            model: Some("pro".into()),
            options: ChatOptions {
                launcher: Some("strong".into()),
                effort: Some("high".into()),
                ..Default::default()
            },
        };

        let root = db
            .start_turn(c.id, &orch, Uuid::new_v4(), "Sort contacts. Audit logs.")
            .unwrap();
        let task_a = Uuid::new_v4();
        let task_b = Uuid::new_v4();
        let replies = db
            .delegate_turn_with_targets(
                c.id,
                root,
                &[
                    (task_a, "Sort contacts.", Some(&cheap)),
                    (task_b, "Audit logs.", Some(&strong)),
                ],
                None,
            )
            .unwrap();
        assert_eq!(replies.len(), 2);

        let msgs = db.messages(c.id, None).unwrap();
        let msg_a = msgs.iter().find(|m| m.id == replies[0]).unwrap();
        let msg_b = msgs.iter().find(|m| m.id == replies[1]).unwrap();
        assert_eq!(msg_a.target, cheap);
        assert_eq!(msg_b.target, strong);

        // Simulate failure handoff on task_a from cheap -> strong.
        db.append_reply(replies[0], "partial progress").unwrap();
        let (orch_msg, next_reply) = db
            .continue_task_after_failure(
                c.id,
                replies[0],
                task_a,
                "HTTP 429 rate limit exceeded",
                &orch,
                &strong,
                "Switching from @cheap/mini to @strong/pro.",
            )
            .unwrap();
        let msgs = db.messages(c.id, None).unwrap();
        let failed = msgs.iter().find(|m| m.id == replies[0]).unwrap();
        assert_eq!(failed.status, ReplyStatus::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("HTTP 429 rate limit exceeded")
        );
        let handoff = msgs.iter().find(|m| m.id == orch_msg).unwrap();
        assert_eq!(handoff.role, "orchestrator");
        assert_eq!(handoff.target, orch);
        let continued = msgs.iter().find(|m| m.id == next_reply).unwrap();
        assert_eq!(continued.role, "assistant");
        assert_eq!(continued.status, ReplyStatus::Running);
        assert_eq!(continued.target, strong);
        assert_eq!(continued.task_id, Some(task_a));
        // No unresolved error attention while recovery pass is still running.
        assert_ne!(
            db.chat(c.id).unwrap().unwrap().attention,
            Some(ace_protocol::ChatAttention::Error)
        );
        // Context before orch_msg includes the failed pass status without duplicating orch_msg.
        let ctx = db.context_before(c.id, Some(task_a), orch_msg).unwrap();
        assert!(ctx.contains("Sort contacts."));
        assert!(ctx.contains("[Work failed."));
        assert!(!ctx.contains("Switching from @cheap/mini"));

        // Live handoff on task_b from strong -> cheap marks prior pass adjusted.
        let (orch_live, live_next) = db
            .handoff_running_task_with_orchestrator(
                c.id,
                replies[1],
                task_b,
                &orch,
                &cheap,
                "Handing off live task.",
            )
            .unwrap();
        let msgs = db.messages(c.id, None).unwrap();
        assert_eq!(
            msgs.iter().find(|m| m.id == replies[1]).unwrap().status,
            ReplyStatus::Adjusted
        );
        assert_eq!(
            msgs.iter().find(|m| m.id == orch_live).unwrap().role,
            "orchestrator"
        );
        let switched = msgs.iter().find(|m| m.id == live_next).unwrap();
        assert_eq!(switched.target, cheap);
        assert_eq!(switched.task_id, Some(task_b));
        assert_eq!(switched.status, ReplyStatus::Running);
    }

    #[test]
    fn failure_check_records_failed_pass_keeps_attention_clean_and_supports_report_or_continue() {
        let db = AceStore::open_in_memory().unwrap();
        let c = thread(&db);
        let orch = c.target.clone();
        let worker = ChatTarget {
            provider: Provider::Antigravity,
            model: Some("gemini-4-neon-xhigh".into()),
            options: ace_protocol::ChatOptions {
                mode: Some("full-access".into()),
                ..Default::default()
            },
        };

        // 1. Failed pass -> post-failure check confirms work actually succeeded on disk.
        let req1 = Uuid::new_v4();
        let root1 = db.start_turn(c.id, &orch, req1, "Build 11 crates").unwrap();
        let task1 = Uuid::new_v4();
        let [reply1] = db
            .delegate_turn_with_targets(
                c.id,
                root1,
                &[(task1, "Build 11 crates", Some(&worker))],
                None,
            )
            .unwrap()
            .try_into()
            .unwrap();
        let (check1, tail1) = db
            .begin_failure_check_with_target(
                reply1,
                "ACE could not verify the target of this Antigravity tool request.",
                Some(&orch),
            )
            .unwrap();
        assert!(tail1.is_empty());
        // Cannot launch a duplicate check on the same failed reply.
        assert!(
            db.begin_failure_check_with_target(reply1, "again", Some(&orch))
                .is_err()
        );
        // No unresolved Error attention while recovery check is running.
        assert_ne!(
            db.chat(c.id).unwrap().unwrap().attention,
            Some(ace_protocol::ChatAttention::Error)
        );
        db.append_reply(
            check1,
            "Verified complete — all 11 crates exist and pass tests.",
        )
        .unwrap();
        db.finish_reply(check1, ReplyStatus::Completed, None)
            .unwrap();
        assert_eq!(
            db.chat(c.id).unwrap().unwrap().attention,
            Some(ace_protocol::ChatAttention::Unread)
        );
        let msgs = db.messages(c.id, None).unwrap();
        let failed = msgs.iter().find(|m| m.id == reply1).unwrap();
        assert_eq!(failed.status, ReplyStatus::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("ACE could not verify the target of this Antigravity tool request.")
        );
        let checked = msgs.iter().find(|m| m.id == check1).unwrap();
        assert_eq!(checked.role, "check");
        assert_eq!(checked.status, ReplyStatus::Completed);
        // Main-chat history sees the completed check even though the worker pass failed.
        let main_ctx = db.context(c.id).unwrap();
        assert!(main_ctx.contains("Build 11 crates"), "{main_ctx}");
        assert!(
            main_ctx.contains("Verified complete — all 11 crates exist and pass tests."),
            "{main_ctx}"
        );

        // 2. Failed pass -> post-failure check sends worker back to continue cleanly.
        let req2 = Uuid::new_v4();
        let root2 = db.start_turn(c.id, &orch, req2, "Run Wave 2").unwrap();
        let task2 = Uuid::new_v4();
        let [reply2] = db
            .delegate_turn_with_targets(c.id, root2, &[(task2, "Run Wave 2", Some(&worker))], None)
            .unwrap()
            .try_into()
            .unwrap();
        db.append_reply(reply2, "Wrote 10 crates").unwrap();
        let (check2, tail2) = db
            .begin_failure_check_with_target(
                reply2,
                "Antigravity timed out after 300s of silence",
                Some(&orch),
            )
            .unwrap();
        assert_eq!(tail2, "Wrote 10 crates");
        let cont_reply = db
            .continue_task_after_check(
                c.id,
                check2,
                task2,
                &worker,
                "Orchestrator sent subagent back to continue:\n\nWrite crate 11 and verify.",
            )
            .unwrap();
        let msgs = db.messages(c.id, None).unwrap();
        let resumed = msgs.iter().find(|m| m.id == cont_reply).unwrap();
        assert_eq!(resumed.role, "assistant");
        assert_eq!(resumed.status, ReplyStatus::Running);
        assert_eq!(resumed.task_id, Some(task2));
        let task_ctx = db.context_before(c.id, Some(task2), check2).unwrap();
        assert!(task_ctx.contains("Wrote 10 crates"), "{task_ctx}");
        assert!(task_ctx.contains("[Work failed."), "{task_ctx}");
        assert_eq!(
            msgs.iter()
                .find(|m| m.id == check2)
                .unwrap()
                .failure_verdict,
            Some(FailureVerdict::Retrying)
        );

        // 3. Confirmed failure verdict sets Error attention and exposes verdict on both messages and tasks.
        let req3 = Uuid::new_v4();
        let root3 = db
            .start_turn(c.id, &orch, req3, "Run broken deploy")
            .unwrap();
        let task3 = Uuid::new_v4();
        let [reply3] = db
            .delegate_turn_with_targets(
                c.id,
                root3,
                &[(task3, "Run broken deploy", Some(&worker))],
                None,
            )
            .unwrap()
            .try_into()
            .unwrap();
        let (check3, _) = db
            .begin_failure_check_with_target(reply3, "API timed out after 300 seconds", Some(&orch))
            .unwrap();
        assert_eq!(
            db.messages(c.id, None)
                .unwrap()
                .iter()
                .find(|m| m.id == check3)
                .unwrap()
                .failure_verdict,
            Some(FailureVerdict::Checking)
        );
        db.append_reply(
            check3,
            "Confirmed legitimate failure: remote endpoint returned 500.",
        )
        .unwrap();
        db.finish_reply_with_failure_verdict(
            check3,
            ReplyStatus::Completed,
            None,
            false,
            Some(FailureVerdict::ConfirmedFailure),
        )
        .unwrap();
        assert_eq!(
            db.chat(c.id).unwrap().unwrap().attention,
            Some(ace_protocol::ChatAttention::Error)
        );
        let tasks = db.context_tasks(c.id, None, Some(task3), 10).unwrap();
        assert_eq!(
            tasks[0].failure_verdict,
            Some(FailureVerdict::ConfirmedFailure)
        );

        // 4. Direct main-chat failure check supports false negative and main-chat continuation.
        let req4 = Uuid::new_v4();
        let main_reply = db.start_turn(c.id, &orch, req4, "Direct API task").unwrap();
        let (main_check, _) = db
            .begin_failure_check_with_target(
                main_reply,
                "Agent timed out after 300s of silence",
                Some(&orch),
            )
            .unwrap();
        let main_cont = db
            .continue_after_check(
                c.id,
                main_check,
                None,
                &orch,
                "ACE checked the failure and prompted the agent to continue (retry 1/2):\n\nFinish.",
            )
            .unwrap();
        db.append_reply(main_cont, "Completed on retry.").unwrap();
        db.finish_reply(main_cont, ReplyStatus::Completed, None)
            .unwrap();
        let page = db.message_page(c.id, None, Some(req4)).unwrap();
        assert_eq!(
            page.iter()
                .find(|m| m.id == main_check)
                .unwrap()
                .failure_verdict,
            Some(FailureVerdict::Retrying)
        );
        let cont_msg = page.iter().find(|m| m.id == main_cont).unwrap();
        assert_eq!(cont_msg.request_id, req4);
        assert_eq!(cont_msg.task_id, None);
        assert_eq!(cont_msg.status, ReplyStatus::Completed);
    }
}
