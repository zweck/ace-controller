use super::AceStore;
use ace_protocol::{
    AssumedIntentConfig, Chat, ChatLoopConfig, ChatMessage, ChatTarget, PairedDevice,
    PendingClarification, ReplyStatus, TaskProgress,
};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use std::borrow::Cow;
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

#[derive(Default)]
pub struct Assignment {
    pub task_id: Option<Uuid>,
    pub adjusts: Option<i64>,
    pub dictated: bool,
}

/// Short, task-visible exchanges for matching user selections to their cards.
/// Several replies to a split request share a single user_id.
pub struct IntentTurn {
    pub user_id: i64,
    pub task: Option<String>,
    pub request: String,
    pub reply_tail: String,
}

/// Explicit consent belongs to one pairing in one chat. Rotating the revision
/// invalidates earlier decisions, including jobs waiting for an idle computer.
#[derive(Clone, Default)]
pub struct UpdatePermissions {
    pub revision: Uuid,
    pub android_hash: Option<String>,
    pub computer: bool,
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS chats(
            id TEXT PRIMARY KEY, title TEXT NOT NULL, target TEXT NOT NULL,
            workspace_path TEXT NOT NULL, worktree_path TEXT, updated_at TEXT NOT NULL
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
            reminder_sent INTEGER NOT NULL DEFAULT 0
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
        CREATE INDEX IF NOT EXISTS chat_page ON messages(chat_id,id);
        CREATE TABLE IF NOT EXISTS chat_summaries(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            summary TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS chat_progress(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            progress TEXT NOT NULL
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
        CREATE TABLE IF NOT EXISTS ace_update_permissions(
            chat_id TEXT NOT NULL REFERENCES chat_assumed_intent(chat_id) ON DELETE CASCADE,
            device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
            revision TEXT NOT NULL UNIQUE, android_hash TEXT, computer INTEGER NOT NULL,
            PRIMARY KEY(chat_id, device_id)
        );
        CREATE TABLE IF NOT EXISTS ace_update_requests(
            message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            revision TEXT NOT NULL REFERENCES ace_update_permissions(revision) ON DELETE CASCADE,
            ticket TEXT UNIQUE NOT NULL
        );
        CREATE TABLE IF NOT EXISTS invitations(token_hash TEXT PRIMARY KEY, expires INTEGER NOT NULL);
    ")?;
    let has_reminder_col = {
        let mut stmt = db.prepare("PRAGMA table_info(chat_assumed_intent)")?;
        let cols = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        cols.iter().any(|c| c == "reminder_sent")
    };
    if !has_reminder_col {
        db.execute(
            "ALTER TABLE chat_assumed_intent ADD COLUMN reminder_sent INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}
const CHATS: &str = "SELECT chats.id,chats.title,chats.target,chats.workspace_path,chats.worktree_path,chats.updated_at,
    (SELECT json_group_array(id ORDER BY id) FROM messages WHERE chat_id=chats.id AND status='running'),
    NOT EXISTS(SELECT 1 FROM disabled_completion_checks WHERE chat_id=chats.id),
    (SELECT config_json FROM chat_loops WHERE chat_id=chats.id),
    ai.enabled,ai.timeout_minutes,ai.pending_message_id,ai.pending_answer,ai.pending_summary,ai.proceed_at,
    (SELECT min(u.id) FROM messages a
       LEFT JOIN chat_assignments t USING(chat_id,request_id)
       LEFT JOIN chat_parts p ON p.reply_id=t.reply_id
       LEFT JOIN chat_assignments root ON root.reply_id=p.root_reply
       JOIN messages u ON u.chat_id=a.chat_id AND u.request_id=coalesce(root.request_id,a.request_id)
       WHERE a.chat_id=chats.id AND a.status='running' AND u.role='user'),
    (SELECT count(t.task_id) FROM messages m JOIN chat_assignments t USING(chat_id,request_id)
       WHERE m.chat_id=chats.id AND m.status='running')
    FROM chats LEFT JOIN chat_assumed_intent ai ON ai.chat_id=chats.id";

fn decode<E: std::error::Error + Send + Sync + 'static>(e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e))
}
fn chat(r: &Row<'_>) -> rusqlite::Result<Chat> {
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
            proceed_raw
                .parse::<DateTime<Utc>>()
                .ok()
                .map(|proceed_at| PendingClarification {
                    message_id,
                    recommended_answer,
                    summary,
                    proceed_at,
                })
        }
        _ => None,
    };
    let active_messages: Vec<i64> =
        serde_json::from_str(&r.get::<_, String>(6)?).map_err(decode)?;
    Ok(Chat {
        id: r.get::<_, String>(0)?.parse().map_err(decode)?,
        title: r.get(1)?,
        target: serde_json::from_str(&r.get::<_, String>(2)?).map_err(decode)?,
        workspace_path: r.get(3)?,
        worktree_path: r.get(4)?,
        updated_at: r.get::<_, String>(5)?.parse().map_err(decode)?,
        active_message: active_messages.first().copied(),
        active_messages,
        active_subagents: r.get(16)?,
        active_from: r.get(15)?,
        completion_check: r.get(7)?,
        loop_config,
        assumed_intent,
        pending_clarification,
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
        activity: None,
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
    })
}
impl AceStore {
    pub fn recover_chats(&self) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE messages SET status='interrupted',error='Daemon restarted'
             WHERE status IN ('running','queued')",
            [],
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
        tx.execute(
            "INSERT INTO chats VALUES(?,?,?,?,?,?)",
            params![
                c.id.to_string(),
                c.title,
                serde_json::to_string(&c.target)?,
                c.workspace_path,
                c.worktree_path,
                c.updated_at.to_rfc3339()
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
            conn.execute(
                "DELETE FROM ace_update_permissions WHERE chat_id=?",
                [id.to_string()],
            )?;
            conn.execute("DELETE FROM acp_choices WHERE chat_id=?", [id.to_string()])?;
            conn.execute(
                "INSERT INTO chat_assumed_intent(chat_id,enabled,timeout_minutes,pending_message_id,pending_answer,pending_summary,proceed_at,reminder_sent)
                 VALUES(?,0,?,NULL,NULL,NULL,NULL,0)
                 ON CONFLICT(chat_id) DO UPDATE SET enabled=0, timeout_minutes=excluded.timeout_minutes,
                 pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL, proceed_at=NULL, reminder_sent=0",
                params![id.to_string(), minutes],
            )?;
        }
        Ok(())
    }
    pub fn set_pending_clarification(
        &self,
        id: Uuid,
        pending: Option<&PendingClarification>,
    ) -> Result<()> {
        let conn = self.conn.lock();
        if let Some(p) = pending {
            conn.execute(
                "UPDATE chat_assumed_intent
                 SET pending_message_id=?, pending_answer=?, pending_summary=?, proceed_at=?,
                     reminder_sent=CASE WHEN timeout_minutes <= 5 THEN 1 ELSE 0 END
                 WHERE chat_id=? AND enabled=1",
                params![
                    p.message_id,
                    p.recommended_answer,
                    p.summary,
                    p.proceed_at
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                    id.to_string()
                ],
            )?;
        } else {
            conn.execute(
                "UPDATE chat_assumed_intent
                 SET pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL, proceed_at=NULL, reminder_sent=0
                 WHERE chat_id=?",
                [id.to_string()],
            )?;
        }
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
        let row: Option<(i64, String, String, String)> = tx
            .query_row(
                "SELECT pending_message_id, pending_answer, pending_summary, proceed_at
                 FROM chat_assumed_intent
                 WHERE chat_id=? AND enabled=1 AND pending_message_id IS NOT NULL AND proceed_at IS NOT NULL",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((message_id, recommended_answer, summary, proceed_raw)) = row else {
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
                "SELECT chat_id, pending_message_id, pending_answer, pending_summary, proceed_at
                 FROM chat_assumed_intent
                 WHERE enabled=1 AND reminder_sent=0
                   AND pending_message_id IS NOT NULL AND proceed_at IS NOT NULL
                   AND proceed_at > ?1 AND proceed_at <= ?2",
            )?;
            let mut rows = q.query(params![&now_str, &cutoff_str])?;
            while let Some(r) = rows.next()? {
                let chat_id: Uuid = r.get::<_, String>(0)?.parse()?;
                let proceed_at: DateTime<Utc> = r.get::<_, String>(4)?.parse()?;
                due.push((
                    chat_id,
                    PendingClarification {
                        message_id: r.get(1)?,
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
                "SELECT chat_id, pending_message_id, pending_answer, pending_summary, proceed_at
                 FROM chat_assumed_intent
                 WHERE enabled=1 AND pending_message_id IS NOT NULL AND proceed_at IS NOT NULL AND proceed_at <= ?",
            )?;
            let mut rows = q.query([&now_str])?;
            while let Some(r) = rows.next()? {
                let chat_id: Uuid = r.get::<_, String>(0)?.parse()?;
                let proceed_at: DateTime<Utc> = r.get::<_, String>(4)?.parse()?;
                due.push((
                    chat_id,
                    PendingClarification {
                        message_id: r.get(1)?,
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
                 SET pending_message_id=NULL, pending_answer=NULL, pending_summary=NULL, proceed_at=NULL, reminder_sent=0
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
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let (tail, truncated): (String, bool) = tx.query_row(
            "UPDATE messages SET status='completed' WHERE id=? AND status='running' AND role='assistant'
             RETURNING substr(body,-4096), length(body)>4096",
            [reply], |row| Ok((row.get(0)?, row.get(1)?)))?;
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,status,created_at,request_id)
            SELECT chat_id,'check',target,'running',?,request_id FROM messages WHERE id=?",
            params![Utc::now().to_rfc3339(), reply],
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
    pub fn chats(&self, offset: u32, workspace_id: Option<i64>) -> Result<Vec<Chat>> {
        let db = self.conn.lock();
        let mut q = db.prepare(&format!(
            "{CHATS} WHERE coalesce(chats.worktree_path,chats.workspace_path) IN
            (SELECT path FROM workspaces WHERE archived=0 AND (?1 IS NULL OR id=?1))
             AND chats.id NOT IN (SELECT chat_id FROM archived_schedule_chats)
             ORDER BY chats.updated_at DESC,chats.id LIMIT 50 OFFSET ?2"
        ))?;
        Ok(q.query_map(params![workspace_id, offset], chat)?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn chat(&self, id: Uuid) -> Result<Option<Chat>> {
        Ok(self
            .conn
            .lock()
            .query_row(&format!("{CHATS} WHERE chats.id=?"), [id.to_string()], chat)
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
             WHERE chats.id=?2 AND chats.workspace_path=?3 AND chats.worktree_path IS NULL
               AND w.path=?4 AND w.path<>?3 AND w.archived=0
               AND NOT EXISTS(SELECT 1 FROM messages WHERE chat_id=?2 AND status IN ('running','queued'))
               AND NOT EXISTS(SELECT 1 FROM chat_assumed_intent WHERE chat_id=?2 AND pending_message_id IS NOT NULL)",
            params![Utc::now().to_rfc3339(), key, scratch, destination],
        )?;
        if changed != 1 {
            return Ok(None);
        }
        tx.execute("DELETE FROM ace_update_permissions WHERE chat_id=?", [&key])?;
        let moved = tx.query_row(&format!("{CHATS} WHERE chats.id=?"), [key], chat)?;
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
    pub fn messages(&self, id: Uuid, before: Option<i64>) -> Result<Vec<ChatMessage>> {
        self.message_page(id, before, None)
    }
    pub fn message_page(
        &self,
        id: Uuid,
        before: Option<i64>,
        request: Option<Uuid>,
    ) -> Result<Vec<ChatMessage>> {
        let db = self.conn.lock();
        let mut q = db.prepare(
            "SELECT m.id,m.chat_id,m.role,m.target,m.body,m.status,m.error,m.created_at,
                      coalesce(root.request_id,m.request_id),
                      CASE WHEN m.role!='user' OR p.reply_id IS NULL THEN t.task_id END,
                      m.role='user' AND coalesce(t.dictated,0), s.summary,
                      CASE WHEN m.role!='user' THEN p.scope END, progress.progress
                      FROM messages m LEFT JOIN chat_assignments t USING(chat_id,request_id)
                      LEFT JOIN chat_parts p ON p.reply_id=t.reply_id
                      LEFT JOIN chat_assignments root ON root.reply_id=p.root_reply
                      LEFT JOIN chat_summaries s ON s.message_id=m.id
                      LEFT JOIN chat_progress progress ON progress.message_id=m.id
                      WHERE m.chat_id=?1 AND m.id<?2 AND (?3 IS NULL OR coalesce(root.request_id,m.request_id)=?3) ORDER BY m.id DESC LIMIT 30",
        )?;
        let mut rows = q
            .query_map(
                params![
                    id.to_string(),
                    before.unwrap_or(i64::MAX),
                    request.map(|r| r.to_string())
                ],
                message,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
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
            LEFT JOIN messages c ON c.chat_id=a.chat_id AND c.request_id=a.request_id AND c.role='check' AND c.status='completed'
            LEFT JOIN chat_assignments t ON t.reply_id=a.id
            WHERE a.chat_id=?1 AND a.id<?3 AND a.role='assistant' AND (a.status='completed' OR (a.status='adjusted' AND t.task_id=?2))
            AND (?2 IS NULL OR t.task_id=?2 OR (a.id < (
                SELECT min(coalesce(part.root_reply,own.reply_id)) FROM chat_assignments own
                LEFT JOIN chat_parts part ON part.reply_id=own.reply_id WHERE own.chat_id=?1 AND own.task_id=?2
            ) AND NOT EXISTS (SELECT 1 FROM task_exclusions e WHERE e.task_id=?2 AND e.reply_id=a.id)))
            ";

    /// Newest first. Skip oversized inputs rather than acting on a partial
    /// instruction. Never include tool output, checks, or an unsplit sibling scope.
    pub fn intent_history(
        &self,
        id: Uuid,
        task: Option<Uuid>,
        before: i64,
    ) -> Result<Vec<IntentTurn>> {
        let db = self.conn.lock();
        let mut q = db.prepare(&format!(
            "SELECT u.id,t.task_id,
             CASE WHEN length(coalesce(p.scope,u.body))<=1024 THEN coalesce(p.scope,u.body) ELSE '' END,
             substr(a.body,-4096)
             {} AND a.status='completed' ORDER BY a.id DESC LIMIT 48",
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
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn context_before(&self, id: Uuid, task: Option<Uuid>, before: i64) -> Result<String> {
        let db = self.conn.lock();
        let mut q = db.prepare(&format!(
            "SELECT coalesce(p.scope,u.body),a.target,a.body,substr(c.body,-1024),coalesce(t.dictated,0),a.status,length(c.body)>1024
             {} ORDER BY a.id DESC LIMIT 12", Self::VISIBLE_EXCHANGES
        ))?;
        let mut rows = q.query(params![id.to_string(), task.map(|t| t.to_string()), before])?;
        let mut history = Vec::new();
        let mut left: usize = 32768;
        while let Some(r) = rows.next()? {
            let user = r.get_ref(0)?.as_str()?;
            let reply = r.get_ref(2)?.as_str()?;
            let user = &user[..user.floor_char_boundary(user.len().min(8192))];
            let reply = if reply.len() > 16384 {
                Cow::Borrowed(&reply[reply.ceil_char_boundary(reply.len() - 16384)..])
            } else {
                concise_reply(reply)
            };
            let source = if r.get::<_, bool>(4)? {
                " (dictated)"
            } else {
                ""
            };
            let mut pair = format!(
                "User{source}: {user}\nAssistant {}: {reply}\n",
                r.get_ref(1)?.as_str()?
            );
            if r.get_ref(5)?.as_str()? == "adjusted" {
                pair.push_str("[Work in progress when adjusted. Check existing changes and avoid repeating actions.]\n");
            }
            if let Some(summary) = r.get::<_, Option<String>>(3)? {
                let summary = if r.get::<_, bool>(6)? {
                    Cow::Borrowed(summary.as_str())
                } else {
                    concise_reply(&summary)
                };
                pair.push_str(&format!("Completion check: {summary}\n"));
            }
            if pair.len() > left {
                break;
            }
            left -= pair.len();
            history.push(pair);
        }
        history.reverse();
        Ok(history.concat())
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
                "SELECT task_id FROM chat_assignments WHERE chat_id=? AND reply_id=?",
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
        let target = serde_json::to_string(target)?;
        ensure!(tx.execute("UPDATE chats SET updated_at=?,title=CASE WHEN title='' THEN ? ELSE title END WHERE id=? AND target=?",params![now,title,key,target])?==1,"Agent changed on another device. Check the selection and resend.");
        let task = assignment.task_id.map(|t| t.to_string());
        if let Some(old) = assignment.adjusts {
            ensure!(tx.execute(
                "UPDATE messages SET status='adjusted' WHERE id=?1 AND chat_id=?2 AND status='running'
                 AND request_id IN (SELECT request_id FROM chat_assignments WHERE chat_id=?2 AND task_id=?3)",
                params![old, key, task],
            )? == 1, "That task is no longer running");
        }
        // Main-chat replies are independent. Only a resumable worker has a
        // shared identity that must be limited to one running reply.
        if let Some(ref task) = task {
            let running: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages m JOIN chat_assignments t USING(chat_id,request_id)
                 WHERE m.chat_id=? AND m.status='running' AND t.task_id=?)",
                params![key, task], |r| r.get(0))?;
            ensure!(!running, "This task is already running");
            // Exclude older siblings that finish after this worker starts.
            Self::freeze_context(&tx, &key, task, i64::MAX)?;
        }
        tx.execute(
            "INSERT INTO messages(chat_id,role,target,body,status,created_at,request_id) VALUES
            (?1,'user',?2,?3,'completed',?4,?5),(?1,'assistant',?2,'','running',?4,?5)",
            params![key, target, text, now, request.to_string()],
        )?;
        let reply = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chat_assignments(chat_id,request_id,task_id,reply_id,dictated) VALUES(?,?,?,?,?)",
            params![key, request.to_string(), task, reply, assignment.dictated],
        )?;
        tx.commit()?;
        Ok(reply)
    }
    fn freeze_context(
        tx: &rusqlite::Transaction<'_>,
        chat: &str,
        task: &str,
        before: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT OR IGNORE INTO task_exclusions(task_id,reply_id)
             SELECT ?1,id FROM messages WHERE chat_id=?2 AND role='assistant' AND status='running' AND id<?3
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
        for (idx, (task, scope)) in parts.iter().enumerate() {
            let task = task.to_string();
            Self::freeze_context(&tx, &chat, &task, reply)?;
            let pass = if idx == 0 {
                ensure!(tx.execute(
                    "UPDATE chat_assignments SET task_id=?1 WHERE chat_id=?2 AND reply_id=?3 AND task_id IS NULL
                     AND EXISTS (SELECT 1 FROM messages WHERE id=?3 AND chat_id=?2 AND status='running' AND body='')",
                    params![task,chat,reply],
                )? == 1, "This reply can no longer be delegated");
                reply
            } else {
                let key = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO messages(chat_id,role,target,status,created_at,request_id)
                     SELECT chat_id,'assistant',target,'running',?,? FROM messages WHERE id=?",
                    params![now, key, reply],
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
    pub fn set_task_progress(&self, id: i64, progress: &TaskProgress) -> Result<()> {
        let json = serde_json::to_string(progress)?;
        self.conn.lock().execute(
            "INSERT INTO chat_progress(message_id, progress) VALUES(?,?)
             ON CONFLICT(message_id) DO UPDATE SET progress=excluded.progress",
            params![id, json],
        )?;
        Ok(())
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
    pub fn finish_reply(&self, id: i64, status: ReplyStatus, error: Option<&str>) -> Result<()> {
        let value = serde_json::to_value(status)?;
        ensure!(
            self.conn.lock().execute(
                "UPDATE messages SET status=?,error=? WHERE id=? AND status='running'",
                params![value.as_str(), error, id],
            )? == 1,
            "Reply already ended"
        );
        Ok(())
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
        tx.execute(
            "INSERT INTO devices VALUES(?,?,?,?)",
            params![
                Uuid::new_v4().to_string(),
                hash,
                label,
                Utc::now().to_rfc3339()
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }
    pub fn device_valid(&self, hash: &str) -> bool {
        self.conn
            .lock()
            .query_row("SELECT 1 FROM devices WHERE token_hash=?", [hash], |_| {
                Ok(())
            })
            .is_ok()
    }

    pub fn update_permissions(&self, chat: Uuid, device_hash: &str) -> Result<UpdatePermissions> {
        let row = self
            .conn
            .lock()
            .query_row(
                "SELECT revision,android_hash,computer FROM ace_update_permissions p
             JOIN devices d ON d.id=p.device_id JOIN chat_assumed_intent USING(chat_id)
             WHERE chat_id=? AND d.token_hash=? AND enabled=1",
                params![chat.to_string(), device_hash],
                |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((id, android_hash, computer)) => Ok(UpdatePermissions {
                revision: id.parse()?,
                android_hash,
                computer,
            }),
            None => Ok(UpdatePermissions::default()),
        }
    }

    pub fn save_update_permissions(
        &self,
        chat: Uuid,
        device_hash: &str,
        expected: Uuid,
        next: &UpdatePermissions,
    ) -> Result<bool> {
        // Re-check the pairing, chat setting and revision in the write itself.
        // REPLACE deletes the previous revision and cascades to all tickets
        // issued for it. A stale screen cannot restore an old grant.
        Ok(self.conn.lock().execute(
            "INSERT OR REPLACE INTO ace_update_permissions(chat_id,device_id,revision,android_hash,computer)
             SELECT ai.chat_id,d.id,?3,?4,?5 FROM chat_assumed_intent ai CROSS JOIN devices d
             LEFT JOIN ace_update_permissions p ON p.chat_id=ai.chat_id AND p.device_id=d.id
             WHERE ai.chat_id=?1 AND ai.enabled=1 AND d.token_hash=?2 AND coalesce(p.revision,?6)=?7",
            params![chat.to_string(), device_hash, Uuid::new_v4().to_string(),
                    next.android_hash, next.computer, Uuid::nil().to_string(), expected.to_string()],
        )? == 1)
    }

    // The provider receives only this random request reference. Neither a
    // transcript, a settings revision nor a different message can be used.
    pub fn register_update_request(&self, message: i64, revision: Uuid) -> Result<Option<Uuid>> {
        let ticket = Uuid::new_v4();
        let inserted = self.conn.lock().execute(
            "INSERT INTO ace_update_requests(message_id,revision,ticket)
             SELECT m.id,p.revision,?3 FROM messages m JOIN ace_update_permissions p USING(chat_id)
             WHERE m.id=?1 AND p.revision=?2 AND m.role='assistant' AND m.status='running'
               AND (p.computer=1 OR p.android_hash IS NOT NULL)",
            params![message, revision.to_string(), ticket.to_string()],
        )?;
        Ok((inserted == 1).then_some(ticket))
    }

    pub fn allows_update(
        &self,
        chat: Uuid,
        ticket: Uuid,
        android_hash: Option<&str>,
    ) -> Result<bool> {
        // Completed work may have queued an idle restart. A stop, interruption,
        // adjustment or split assignment must never continue that job.
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM ace_update_requests r
             JOIN ace_update_permissions p USING(revision) JOIN chat_assumed_intent ai USING(chat_id)
             JOIN messages m ON m.id=r.message_id AND m.chat_id=p.chat_id
             WHERE p.chat_id=?1 AND ai.enabled=1 AND r.ticket=?2
               AND m.status IN ('running','completed')
               AND NOT EXISTS(SELECT 1 FROM chat_parts WHERE reply_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM messages c WHERE c.chat_id=m.chat_id AND c.request_id=m.request_id
                              AND c.role='check' AND c.status NOT IN ('running','completed'))
               AND CASE WHEN ?3 IS NULL THEN p.computer=1 ELSE p.android_hash=?3 END)",
            params![chat.to_string(), ticket.to_string(), android_hash],
            |r| r.get(0),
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
        };
        db.create_chat(&c).unwrap();
        c
    }
    #[test]
    fn standing_updates_follow_one_pairing_chat_and_request() {
        let db = AceStore::open_in_memory().unwrap();
        let a = thread(&db);
        let b = thread(&db);
        for device in ["fold", "other"] {
            db.issue_invite(device, Utc::now().timestamp() + 60)
                .unwrap();
            assert!(db.redeem(device, device, device).unwrap());
        }
        let consent = UpdatePermissions {
            android_hash: Some("installation".into()),
            computer: true,
            ..Default::default()
        };
        let grant = || {
            db.save_update_permissions(a.id, "fold", Uuid::nil(), &consent)
                .unwrap()
        };
        assert!(!grant());
        let ai = AssumedIntentConfig {
            enabled: true,
            timeout_minutes: 15,
        };
        db.set_assumed_intent(a.id, &ai).unwrap();
        db.set_assumed_intent(b.id, &ai).unwrap();
        assert!(grant());
        assert!(!grant());
        assert!(
            db.update_permissions(b.id, "fold")
                .unwrap()
                .revision
                .is_nil()
        );
        assert!(
            db.update_permissions(a.id, "other")
                .unwrap()
                .revision
                .is_nil()
        );
        let rev = db.update_permissions(a.id, "fold").unwrap().revision;
        assert!(!db.allows_update(a.id, rev, None).unwrap());
        let start = || {
            let message = db
                .start_turn(a.id, &a.target, Uuid::new_v4(), "Build ACE")
                .unwrap();
            let ticket = db.register_update_request(message, rev).unwrap().unwrap();
            assert!(db.allows_update(a.id, ticket, None).unwrap());
            assert!(!db.allows_update(b.id, ticket, None).unwrap());
            assert!(
                db.allows_update(a.id, ticket, Some("installation"))
                    .unwrap()
            );
            assert!(!db.allows_update(a.id, ticket, Some("wrong phone")).unwrap());
            (message, ticket)
        };
        for status in [
            ReplyStatus::Stopped,
            ReplyStatus::Failed,
            ReplyStatus::Interrupted,
            ReplyStatus::Adjusted,
        ] {
            let (msg, ticket) = start();
            db.finish_reply(msg, status, None).unwrap();
            assert!(!db.allows_update(a.id, ticket, None).unwrap());
        }
        let (msg, ticket) = start();
        let (check, _) = db.begin_completion_check(msg).unwrap();
        db.finish_reply(check, ReplyStatus::Stopped, None).unwrap();
        assert!(!db.allows_update(a.id, ticket, None).unwrap());
        let (msg, queued) = start();
        db.finish_reply(msg, ReplyStatus::Completed, None).unwrap();
        assert!(db.allows_update(a.id, queued, None).unwrap());
        assert!(
            db.save_update_permissions(a.id, "fold", rev, &consent)
                .unwrap()
        );
        assert!(!db.allows_update(a.id, queued, None).unwrap());
        let rev = db.update_permissions(a.id, "fold").unwrap().revision;
        let msg = db
            .start_turn(a.id, &a.target, Uuid::new_v4(), "Next build")
            .unwrap();
        let ticket = db.register_update_request(msg, rev).unwrap().unwrap();
        db.revoke(
            db.devices()
                .unwrap()
                .iter()
                .find(|d| d.label == "fold")
                .unwrap()
                .id,
        )
        .unwrap();
        assert!(!db.allows_update(a.id, ticket, None).unwrap());
        assert!(
            db.update_permissions(a.id, "fold")
                .unwrap()
                .revision
                .is_nil()
        );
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
        db.delegate_turn(c.id, first, &[(Uuid::new_v4(), "test")], None)
            .unwrap();
        assert_eq!(count(), 1);
        db.append_reply(first, "answer").unwrap();
        let (check, _) = db.begin_completion_check(first).unwrap();
        assert_eq!(count(), 1);
        db.delegate_turn(c.id, second, &[(Uuid::new_v4(), "test")], None)
            .unwrap();
        assert_eq!(count(), 2);
        db.finish_reply(check, ReplyStatus::Stopped, None).unwrap();
        assert_eq!(count(), 1);
        db.finish_reply(second, ReplyStatus::Failed, Some("failed"))
            .unwrap();
        assert_eq!(count(), 0);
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
        db.set_task_progress(reply, &progress).unwrap();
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
        }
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
                    dictated: false,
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
    fn pairing_is_single_use_expiring_and_revocable() {
        let db = AceStore::open_in_memory().unwrap();
        db.issue_invite("expired", 0).unwrap();
        assert!(!db.redeem("expired", "one", "device").unwrap());
        db.issue_invite("valid", Utc::now().timestamp() + 900)
            .unwrap();
        assert!(db.redeem("valid", "two", "fold").unwrap());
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
        assert_eq!(disabled.assumed_intent.unwrap().enabled, false);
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
}
