//! Persist the next occurrence (including its chat request ID) across restarts.
use super::AceStore;
use ace_protocol::{Chat, ChatTarget};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleKind {
    #[default]
    Subagent,
    Fresh,
    Heartbeat,
}

#[derive(Serialize)]
pub struct ScheduleRun {
    pub chat_id: Uuid,
    pub request_id: Uuid,
    pub started_at: String,
    pub status: String,
    pub manual: bool,
    pub archived: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Schedule {
    pub id: Uuid,
    pub revision: u64,
    pub chat_id: Option<Uuid>,
    #[serde(default)]
    pub kind: ScheduleKind,
    #[serde(default)]
    pub archive_on_finish: bool,
    #[serde(default)]
    pub isolate: bool,
    #[serde(default)]
    pub max_runs: Option<u32>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub run_count: u32,
    #[serde(default)]
    pub run_now: bool,
    pub workspace_id: i64,
    /// Settings of the parent chat (or the new chat for fresh schedules).
    pub target: ChatTarget,
    /// Optional per-schedule agent. Older attached jobs inherit the chat's routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_target: Option<ChatTarget>,
    pub name: String,
    pub prompt: String,
    pub cron: Option<String>,
    pub timezone: String,
    pub next_run: Option<DateTime<Utc>>,
    pub last_run: Option<DateTime<Utc>>,
    pub paused: bool,
    pub error: Option<String>,
    pub request_id: Uuid,
}

pub(super) fn migrate(db: &Connection) -> Result<()> {
    // Earlier releases required a chat at creation. Fresh schedules do not
    // create any chat until they actually fire. Preserve IDs and pending keys.
    let tx = db.unchecked_transaction()?;
    let legacy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('schedules') WHERE name='chat_id' AND [notnull]=1)",
        [], |row| row.get(0))?;
    if legacy {
        tx.execute_batch("ALTER TABLE schedules RENAME TO schedules_v1;")?;
    }
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS schedules(
            id TEXT PRIMARY KEY, chat_id TEXT REFERENCES chats(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL, due_ms INTEGER, data TEXT NOT NULL
        );
        ",
    )?;
    if legacy {
        tx.execute_batch(
            "INSERT INTO schedules SELECT * FROM schedules_v1; DROP TABLE schedules_v1;",
        )?;
    }
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS schedule_runs(
            request_id TEXT PRIMARY KEY,
            schedule_id TEXT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
            chat_id TEXT NOT NULL REFERENCES chats(id),
            manual INTEGER NOT NULL, archive INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS runs_by_schedule ON schedule_runs(schedule_id);
        CREATE INDEX IF NOT EXISTS runs_by_chat ON schedule_runs(chat_id);
        CREATE VIEW IF NOT EXISTS archived_schedule_chats AS
            SELECT r.chat_id FROM schedule_runs r WHERE r.archive=1
            AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.chat_id=r.chat_id
                AND (m.status='running' OR (m.role='user' AND m.request_id<>r.request_id)));
        CREATE INDEX IF NOT EXISTS schedule_due ON schedules(due_ms) WHERE due_ms IS NOT NULL;
    ",
    )?;
    tx.commit()?;
    Ok(())
}

impl Schedule {
    pub(super) fn due_ms(&self) -> Option<i64> {
        if self.run_now {
            return Some(0);
        }
        let due = self.next_run?;
        if self.paused {
            return self.expires_at.map(|d| d.timestamp_millis());
        }
        Some(
            self.expires_at
                .map_or(due, |end| end.min(due))
                .timestamp_millis(),
        )
    }
}

type ScheduledContext = (Schedule, String, bool, Option<ChatTarget>);

impl AceStore {
    pub fn create_schedule(&self, job: &Schedule, new_chat: Option<&Chat>) -> Result<()> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        if let Some(chat) = new_chat {
            Self::insert_chat(&tx, chat)?;
        }
        tx.execute(
            "INSERT INTO schedules(id,chat_id,revision,due_ms,data) VALUES(?,?,?,?,?)",
            params![
                job.id.to_string(),
                job.chat_id.map(|id| id.to_string()),
                job.revision,
                job.due_ms(),
                serde_json::to_string(job)?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn scheduled_contexts(&self) -> Result<Vec<ScheduledContext>> {
        let db = self.conn.lock();
        let mut stmt = db.prepare_cached(
            "SELECT s.data, coalesce(c.title,''), coalesce(c.archived,0) != 0, c.subagent_target
             FROM schedules s LEFT JOIN chats c ON c.id=s.chat_id
             ORDER BY s.due_ms IS NULL, s.due_ms, s.rowid DESC",
        )?;
        let mut rows = stmt.query([])?;
        let mut items = vec![];
        while let Some(row) = rows.next()? {
            items.push((
                serde_json::from_str(&row.get::<_, String>(0)?)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, Option<String>>(3)?
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?,
            ));
        }
        Ok(items)
    }

    pub fn due_schedules(&self, now: DateTime<Utc>) -> Result<Vec<Schedule>> {
        let db = self.conn.lock();
        let mut stmt =
            db.prepare_cached("SELECT data FROM schedules WHERE due_ms<=?1 ORDER BY due_ms")?;
        let mut rows = stmt.query([now.timestamp_millis()])?;
        let mut items = vec![];
        while let Some(row) = rows.next()? {
            items.push(serde_json::from_str(&row.get::<_, String>(0)?)?);
        }
        Ok(items)
    }

    pub fn schedule(&self, id: Uuid) -> Result<Option<Schedule>> {
        let data = self
            .conn
            .lock()
            .query_row(
                "SELECT data FROM schedules WHERE id=?",
                [id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(data.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub fn update_schedule(&self, job: &mut Schedule) -> Result<bool> {
        self.advance_schedule(job, None)
    }

    pub fn advance_schedule(
        &self,
        job: &mut Schedule,
        run: Option<(Uuid, Uuid, bool)>,
    ) -> Result<bool> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        let previous = job.revision;
        job.revision += 1;
        let changed = tx.execute(
            "UPDATE schedules SET revision=?,due_ms=?,data=? WHERE id=? AND revision=?",
            params![
                job.revision,
                job.due_ms(),
                serde_json::to_string(job)?,
                job.id.to_string(),
                previous
            ],
        )? == 1;
        if changed && let Some((chat, request, manual)) = run {
            tx.execute(
                "INSERT INTO schedule_runs VALUES(?,?,?,?,?)",
                params![
                    request.to_string(),
                    job.id.to_string(),
                    chat.to_string(),
                    manual,
                    job.archive_on_finish
                ],
            )?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn schedule_runs(&self, id: Uuid) -> Result<Vec<ScheduleRun>> {
        let db = self.conn.lock();
        let mut stmt = db.prepare_cached(
            "SELECT r.chat_id,r.request_id,u.created_at,m.status,r.manual,
                (c.archived != 0) OR (r.archive AND EXISTS(SELECT 1 FROM archived_schedule_chats a WHERE a.chat_id=r.chat_id)),m.error
             FROM schedule_runs r
             JOIN chats c ON c.id=r.chat_id
             JOIN messages u ON u.chat_id=r.chat_id AND u.request_id=r.request_id AND u.role='user'
             JOIN messages m ON m.id=(SELECT max(x.id) FROM messages x WHERE x.chat_id=r.chat_id AND x.request_id=r.request_id)
             WHERE r.schedule_id=?1 ORDER BY u.id DESC LIMIT 50")?;
        let mut rows = stmt.query([id.to_string()])?;
        let mut runs = vec![];
        while let Some(row) = rows.next()? {
            runs.push(ScheduleRun {
                chat_id: row.get::<_, String>(0)?.parse()?,
                request_id: row.get::<_, String>(1)?.parse()?,
                started_at: row.get(2)?,
                status: row.get(3)?,
                manual: row.get(4)?,
                archived: row.get(5)?,
                error: row.get(6)?,
            });
        }
        Ok(runs)
    }

    pub fn delete_schedule(&self, id: Uuid, revision: u64) -> Result<bool> {
        Ok(self.conn.lock().execute(
            "DELETE FROM schedules WHERE id=? AND revision=?",
            params![id.to_string(), revision],
        )? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn migration_preserves_pending_subagent_ids_and_timing() {
        let db = AceStore::open_in_memory().unwrap();
        let chat = Uuid::new_v4();
        let id = Uuid::new_v4();
        let request = Uuid::new_v4();
        let now = Utc::now();
        let data = json!({
            "id":id, "revision":7, "chat_id":chat, "workspace_id":1,
            "target":{"provider":"codex"}, "name":"Morning", "prompt":"Check",
            "timezone":"Europe/London", "next_run":now, "paused":false, "request_id":request
        });
        {
            let conn = db.conn.lock();
            conn.execute_batch("DROP VIEW archived_schedule_chats; DROP TABLE schedule_runs;
                DROP TABLE schedules;
                CREATE TABLE schedules(id TEXT PRIMARY KEY, chat_id TEXT NOT NULL REFERENCES chats(id),
                    revision INTEGER NOT NULL, due_ms INTEGER, data TEXT NOT NULL);
                CREATE INDEX schedule_due ON schedules(due_ms);").unwrap();
            conn.execute(
                "INSERT INTO chats(id, title, target, workspace_path, worktree_path, updated_at) VALUES(?, 'Old chat', ?, '/tmp', NULL, ?)",
                params![
                    chat.to_string(),
                    data["target"].to_string(),
                    now.to_rfc3339()
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO schedules VALUES(?,?,7,?,?)",
                params![
                    id.to_string(),
                    chat.to_string(),
                    now.timestamp_millis(),
                    data.to_string()
                ],
            )
            .unwrap();
            migrate(&conn).unwrap();
            migrate(&conn).unwrap();
        }
        let jobs = db.due_schedules(now).unwrap();
        assert_eq!(jobs.len(), 1);
        let job = &jobs[0];
        assert_eq!(job.kind, ScheduleKind::Subagent);
        assert!(job.run_target.is_none());
        assert_eq!(
            (job.chat_id, job.id, job.request_id, job.revision),
            (Some(chat), id, request, 7)
        );
        assert_eq!(job.next_run, Some(now));
        assert_eq!(db.scheduled_contexts().unwrap()[0].1, "Old chat");
    }
}
