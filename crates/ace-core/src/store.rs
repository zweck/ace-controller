use ace_protocol::{
    AgentProviderKind, AgentSession, AgentStatus, LoopIterationRecord, LoopStage, LoopStatus,
    MemoryEntry, PerpetualLoop, PerpetualLoopConfig,
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use std::path::Path;
use uuid::Uuid;

/// Ultra-lean SQLite WAL store tuned specifically for low daemon RSS (< 4 MB page cache).
pub struct AceStore {
    conn: Mutex<Connection>,
    // Lock after conn so reads see either the committed result or its in-memory copy.
    pending_finishes: Mutex<std::collections::HashMap<i64, chats::ReplyFinish>>,
}

mod catalog;
mod chats;
mod loop_configs;
mod schedules;
mod stats;
pub use chats::{ArchiveChatOutcome, Assignment, ChatArchiveFilter, IntentTurn, concise_reply};
pub use schedules::{Schedule, ScheduleKind, ScheduleRun};
pub use stats::UsageStats;

impl AceStore {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = crate::storage::open_database(path)
            .with_context(|| format!("failed to open sqlite db at {}", path.display()))?;
        let store = Self {
            conn: Mutex::new(conn),
            pending_finishes: Mutex::default(),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Mutex::new(conn),
            pending_finishes: Mutex::default(),
        };
        store.configure_and_migrate()?;
        Ok(store)
    }

    fn configure_and_migrate(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -2048;
            PRAGMA temp_store = MEMORY;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS agents (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                provider TEXT NOT NULL,
                status TEXT NOT NULL,
                workspace_path TEXT NOT NULL,
                worktree_path TEXT,
                branch TEXT,
                prompt TEXT NOT NULL,
                loop_id TEXT,
                context_pressure_pct INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS loop_configs (
                id TEXT PRIMARY KEY,
                name_key TEXT NOT NULL UNIQUE,
                revision INTEGER NOT NULL,
                config_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS perpetual_loops (
                id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL,
                status TEXT NOT NULL,
                stage TEXT NOT NULL,
                iteration INTEGER NOT NULL DEFAULT 0,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                last_summary TEXT,
                handoff_digest TEXT,
                active_agent_id TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS loop_iterations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                loop_id TEXT NOT NULL,
                iteration INTEGER NOT NULL,
                stage TEXT NOT NULL,
                passed INTEGER NOT NULL,
                summary TEXT NOT NULL,
                duration_ms INTEGER NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS repo_memory (
                id TEXT PRIMARY KEY,
                workspace_path TEXT NOT NULL,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                lesson TEXT NOT NULL,
                source_loop_id TEXT,
                created_at TEXT NOT NULL
            );

            "#,
        )?;
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('agents') WHERE name='mode')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            conn.execute("ALTER TABLE agents ADD COLUMN mode TEXT", [])?;
        }
        chats::migrate(&conn)?;
        schedules::migrate(&conn)?;
        stats::migrate(&conn)
    }

    pub fn upsert_agent(&self, agent: &AgentSession) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO agents (
                id, name, provider, status, workspace_path, worktree_path,
                branch, prompt, loop_id, context_pressure_pct, created_at, updated_at, mode
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                context_pressure_pct = excluded.context_pressure_pct,
                updated_at = excluded.updated_at
            "#,
            params![
                agent.id.to_string(),
                agent.name,
                serde_json::to_string(&agent.provider)?,
                serde_json::to_string(&agent.status)?,
                agent.workspace_path,
                agent.worktree_path,
                agent.branch,
                agent.prompt,
                agent.loop_id.map(|u| u.to_string()),
                agent.context_pressure_pct as i64,
                agent.created_at.to_rfc3339(),
                agent.updated_at.to_rfc3339(),
                agent.mode,
            ],
        )?;
        Ok(())
    }

    pub fn list_agents(&self) -> Result<Vec<AgentSession>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, provider, status, workspace_path, worktree_path, branch, prompt, loop_id, context_pressure_pct, created_at, updated_at, mode FROM agents ORDER BY updated_at DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([], |row| {
            let id_str: String = row.get(0)?;
            let provider_str: String = row.get(2)?;
            let status_str: String = row.get(3)?;
            let loop_str: Option<String> = row.get(8)?;
            let created_str: String = row.get(10)?;
            let updated_str: String = row.get(11)?;
            Ok(AgentSession {
                id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::nil()),
                name: row.get(1)?,
                provider: serde_json::from_str(&provider_str)
                    .unwrap_or(AgentProviderKind::ClaudeCode),
                mode: row.get(12)?,
                status: serde_json::from_str(&status_str).unwrap_or(AgentStatus::Stopped),
                workspace_path: row.get(4)?,
                worktree_path: row.get(5)?,
                branch: row.get(6)?,
                prompt: row.get(7)?,
                loop_id: loop_str.and_then(|s| Uuid::parse_str(&s).ok()),
                context_pressure_pct: row.get::<_, i64>(9)? as u8,
                stall_timeout_secs: 90,
                auto_recover: true,
                last_activity_at: DateTime::parse_from_rfc3339(&updated_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                created_at: DateTime::parse_from_rfc3339(&created_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                updated_at: DateTime::parse_from_rfc3339(&updated_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn upsert_loop(&self, lp: &PerpetualLoop) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            r#"
            INSERT INTO perpetual_loops (
                id, config_json, status, stage, iteration, consecutive_failures,
                last_summary, handoff_digest, active_agent_id, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(id) DO UPDATE SET
                config_json = excluded.config_json,
                status = excluded.status,
                stage = excluded.stage,
                iteration = excluded.iteration,
                consecutive_failures = excluded.consecutive_failures,
                last_summary = excluded.last_summary,
                handoff_digest = excluded.handoff_digest,
                active_agent_id = excluded.active_agent_id,
                updated_at = excluded.updated_at
            "#,
            params![
                lp.id.to_string(),
                serde_json::to_string(&lp.config)?,
                serde_json::to_string(&lp.status)?,
                serde_json::to_string(&lp.stage)?,
                lp.iteration as i64,
                lp.consecutive_failures as i64,
                lp.last_summary,
                lp.handoff_digest,
                lp.active_agent_id.map(|u| u.to_string()),
                lp.created_at.to_rfc3339(),
                lp.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_loops(&self) -> Result<Vec<PerpetualLoop>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, config_json, status, stage, iteration, consecutive_failures, last_summary, handoff_digest, active_agent_id, created_at, updated_at FROM perpetual_loops ORDER BY updated_at DESC LIMIT 100",
        )?;
        let rows = stmt.query_map([], |row| {
            let id_str: String = row.get(0)?;
            let cfg_json: String = row.get(1)?;
            let status_str: String = row.get(2)?;
            let stage_str: String = row.get(3)?;
            let active_str: Option<String> = row.get(8)?;
            let created_str: String = row.get(9)?;
            let updated_str: String = row.get(10)?;
            // A damaged permission snapshot must never launch a fallback agent.
            let config: PerpetualLoopConfig = serde_json::from_str(&cfg_json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    1,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(PerpetualLoop {
                id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::nil()),
                config,
                status: serde_json::from_str(&status_str).unwrap_or(LoopStatus::Stopped),
                stage: serde_json::from_str(&stage_str).unwrap_or(LoopStage::Plan),
                iteration: row.get::<_, i64>(4)? as u32,
                consecutive_failures: row.get::<_, i64>(5)? as u32,
                last_summary: row.get(6)?,
                handoff_digest: row.get(7)?,
                active_agent_id: active_str.and_then(|s| Uuid::parse_str(&s).ok()),
                created_at: DateTime::parse_from_rfc3339(&created_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                updated_at: DateTime::parse_from_rfc3339(&updated_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn record_iteration(
        &self,
        loop_id: Uuid,
        iteration: u32,
        stage: LoopStage,
        passed: bool,
        summary: &str,
        duration_ms: u64,
    ) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO loop_iterations (loop_id, iteration, stage, passed, summary, duration_ms, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                loop_id.to_string(),
                iteration as i64,
                serde_json::to_string(&stage)?,
                if passed { 1 } else { 0 },
                summary,
                duration_ms as i64,
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_iterations(&self, loop_id: Uuid) -> Result<Vec<LoopIterationRecord>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, loop_id, iteration, stage, passed, summary, duration_ms, created_at FROM loop_iterations WHERE loop_id = ?1 ORDER BY id DESC LIMIT 50",
        )?;
        let rows = stmt.query_map(params![loop_id.to_string()], |row| {
            let lid: String = row.get(1)?;
            let stage_str: String = row.get(3)?;
            let passed: i64 = row.get(4)?;
            let created_str: String = row.get(7)?;
            Ok(LoopIterationRecord {
                id: row.get(0)?,
                loop_id: Uuid::parse_str(&lid).unwrap_or_else(|_| Uuid::nil()),
                iteration: row.get::<_, i64>(2)? as u32,
                stage: serde_json::from_str(&stage_str).unwrap_or(LoopStage::Execute),
                passed: passed != 0,
                summary: row.get(5)?,
                duration_ms: row.get::<_, i64>(6)? as u64,
                created_at: DateTime::parse_from_rfc3339(&created_str)
                    .map(|d| d.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn add_memory(&self, entry: &MemoryEntry) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO repo_memory (id, workspace_path, category, title, lesson, source_loop_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                entry.id.to_string(),
                entry.workspace_path,
                entry.category,
                entry.title,
                entry.lesson,
                entry.source_loop_id.map(|u| u.to_string()),
                entry.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_memory(&self, workspace_path: Option<&str>) -> Result<Vec<MemoryEntry>> {
        let conn = self.conn.lock();
        let mut out = Vec::new();
        if let Some(ws) = workspace_path {
            let mut stmt = conn.prepare(
                "SELECT id, workspace_path, category, title, lesson, source_loop_id, created_at FROM repo_memory WHERE workspace_path = ?1 ORDER BY created_at DESC LIMIT 50",
            )?;
            let rows = stmt.query_map(params![ws], map_memory_row)?;
            out.extend(rows.filter_map(|r| r.ok()));
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, workspace_path, category, title, lesson, source_loop_id, created_at FROM repo_memory ORDER BY created_at DESC LIMIT 100",
            )?;
            let rows = stmt.query_map([], map_memory_row)?;
            out.extend(rows.filter_map(|r| r.ok()));
        }
        Ok(out)
    }
}

fn map_memory_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntry> {
    let id_str: String = row.get(0)?;
    let loop_str: Option<String> = row.get(5)?;
    let created_str: String = row.get(6)?;
    Ok(MemoryEntry {
        id: Uuid::parse_str(&id_str).unwrap_or_else(|_| Uuid::nil()),
        workspace_path: row.get(1)?,
        category: row.get(2)?,
        title: row.get(3)?,
        lesson: row.get(4)?,
        source_loop_id: loop_str.and_then(|s| Uuid::parse_str(&s).ok()),
        created_at: DateTime::parse_from_rfc3339(&created_str)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_wal_roundtrip() {
        let store = AceStore::open_in_memory().unwrap();
        let entry = MemoryEntry {
            id: Uuid::new_v4(),
            workspace_path: "/tmp/demo".into(),
            category: "pattern".into(),
            title: "Use fresh context".into(),
            lesson: "Always run cargo test between loop iterations.".into(),
            source_loop_id: None,
            created_at: Utc::now(),
        };
        store.add_memory(&entry).unwrap();
        let items = store.list_memory(Some("/tmp/demo")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Use fresh context");
    }
}
