//! Host-local calendar days. Only aggregate counts and provider names leave the store.
use super::AceStore;
use ace_protocol::AgentProviderKind;
use anyhow::Result;
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;

pub(super) fn migrate(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS message_activity ON messages(created_at)
             WHERE role IN ('assistant','check');
         CREATE TABLE IF NOT EXISTS chat_token_usage(
             message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
             provider TEXT NOT NULL, tokens INTEGER NOT NULL, reports INTEGER NOT NULL DEFAULT 1,
             PRIMARY KEY(message_id,provider)
         );",
    )?;
    Ok(())
}

#[derive(Serialize)]
pub struct UsageStats {
    from: String,
    through: String,
    contexts: u64,
    workspaces: u64,
    tasks: u64,
    task_replies: u64,
    prompts: u64,
    dictated: u64,
    scheduled: u64,
    checks: u64,
    agents: u64,
    iterations: u64,
    history: Vec<ProviderDay>,
}

#[derive(Serialize)]
struct ProviderDay {
    date: String,
    provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    launcher: Option<String>,
    runs: u64,
    completed: u64,
    tokens: Option<u64>,
    reports: u64,
}

impl AceStore {
    // One cumulative report per CLI invocation. Routing and retries can make
    // several invocations for a single saved reply, even on different providers.
    pub fn record_chat_tokens(
        &self,
        message: i64,
        provider: &AgentProviderKind,
        tokens: u64,
    ) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO chat_token_usage(message_id,provider,tokens) VALUES(?1,?2,?3)
             ON CONFLICT(message_id,provider) DO UPDATE SET tokens=tokens+excluded.tokens,reports=reports+1",
            params![message, serde_json::to_string(provider)?, tokens],
        )?;
        Ok(())
    }

    pub fn usage_stats(&self, days: u32) -> Result<UsageStats> {
        // Read a WAL snapshot on demand. A long all-time scan must not hold
        // the main store mutex while providers are streaming their replies.
        let db = self.conn.lock();
        let Some(path) = db.path().filter(|p| !p.is_empty()).map(str::to_owned) else {
            return aggregate(&db, days);
        };
        drop(db);
        let reader = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        aggregate(&reader, days)
    }
}

fn aggregate(db: &Connection, days: u32) -> Result<UsageStats> {
    let tx = db.unchecked_transaction()?;
    // ACE writes RFC3339 UTC. Convert the two local midnights independently
    // for DST, and keep the predicate indexable. Zero selects all history.
    let (start, end, through): (String, String, String) = tx.query_row(
        "SELECT CASE WHEN ?1=0 THEN '' ELSE strftime('%Y-%m-%dT%H:%M:%S',
                    date('now','localtime',(1-?1)||' days'),'utc') END,
                strftime('%Y-%m-%dT%H:%M:%S',date('now','localtime','+1 day'),'utc'),
                date('now','localtime')",
        [days],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;

    // A split request and its continuations can all inherit 'dictated'.
    // Count only real prompt rows, and deduplicate tasks across passes.
    let mut stats = tx.query_row(
        "SELECT count(DISTINCT c.id), count(DISTINCT coalesce(c.worktree_path,c.workspace_path)),
                count(DISTINCT a.task_id), count(u.id), count(u.id) FILTER(WHERE a.dictated),
                count(s.request_id), count(*) FILTER(WHERE m.role='check'),
                count(a.task_id) FILTER(WHERE m.role='assistant')
         FROM messages m JOIN chats c ON c.id=m.chat_id
         LEFT JOIN chat_assignments a USING(chat_id,request_id)
         LEFT JOIN messages u ON m.role='assistant' AND u.chat_id=m.chat_id
                  AND u.request_id=m.request_id AND u.role='user'
         LEFT JOIN schedule_runs s ON s.request_id=u.request_id AND s.chat_id=u.chat_id
         WHERE m.role IN ('assistant','check') AND m.status NOT IN ('queued','skipped')
               AND m.created_at>=?1 AND m.created_at<?2",
        params![start, end],
        |r| {
            Ok(UsageStats {
                from: String::new(),
                through,
                contexts: r.get(0)?,
                workspaces: r.get(1)?,
                tasks: r.get(2)?,
                prompts: r.get(3)?,
                dictated: r.get(4)?,
                scheduled: r.get(5)?,
                checks: r.get(6)?,
                task_replies: r.get(7)?,
                agents: 0,
                iterations: 0,
                history: Vec::new(),
            })
        },
    )?;

    // Keep token attribution independent of the final worker target. No
    // transcript bodies, tool outputs, prompts or paths enter the result.
    let mut query = tx.prepare(
        "WITH activity(stamp,provider,launcher,kind,completed,tokens,reports) AS (
           SELECT created_at,json_extract(target,'$.provider'),json_extract(target,'$.launcher'),
                  'reply',status='completed',NULL,0 FROM messages
           WHERE role IN ('assistant','check') AND status NOT IN ('queued','skipped')
                 AND created_at>=?1 AND created_at<?2
           UNION ALL
           SELECT m.created_at,json_extract(t.provider,'$'),NULL,'tokens',0,t.tokens,t.reports
           FROM chat_token_usage t JOIN messages m ON m.id=t.message_id
           WHERE m.created_at>=?1 AND m.created_at<?2
           UNION ALL
           SELECT created_at,json_extract(provider,'$'),NULL,'agent',json_extract(status,'$')='completed',NULL,0
           FROM agents WHERE loop_id IS NULL AND created_at>=?1 AND created_at<?2
           UNION ALL
           SELECT i.created_at,json_extract(l.config_json,'$.provider'),json_extract(l.config_json,'$.launcher'),
                  'iteration',i.passed,NULL,0 FROM loop_iterations i JOIN perpetual_loops l ON l.id=i.loop_id
           WHERE i.created_at>=?1 AND i.created_at<?2
         )
         SELECT date(substr(stamp,1,19),'localtime'),coalesce(provider,'unknown'),
                CASE WHEN provider='custom' THEN launcher END,
                count(*)-count(tokens),sum(completed),sum(tokens),sum(reports),
                sum(kind='agent'),sum(kind='iteration')
         FROM activity GROUP BY 1,2,3 ORDER BY 1,2,3",
    )?;
    let mut rows = query.query(params![start, end])?;
    while let Some(r) = rows.next()? {
        stats.history.push(ProviderDay {
            date: r.get(0)?,
            provider: r.get(1)?,
            launcher: r.get(2)?,
            runs: r.get(3)?,
            completed: r.get(4)?,
            tokens: r.get(5)?,
            reports: r.get(6)?,
        });
        stats.agents += r.get::<_, u64>(7)?;
        stats.iterations += r.get::<_, u64>(8)?;
    }
    stats.from = if days == 0 {
        stats
            .history
            .first()
            .map(|d| &d.date)
            .unwrap_or(&stats.through)
            .clone()
    } else {
        tx.query_row(
            "SELECT date(?1,(1-?2)||' days')",
            params![stats.through, days],
            |r| r.get(0),
        )?
    };
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_midnight_and_standalone_activity() -> Result<()> {
        let store = AceStore::open_in_memory()?;
        // Midnight six days ago is included. The preceding second isn't.
        store.conn.lock().execute_batch(r#"
          INSERT INTO agents(id,name,provider,status,workspace_path,prompt,created_at,updated_at)
            VALUES('a','private','"codex"','"completed"','private','private',
                   strftime('%Y-%m-%dT%H:%M:%S.000Z',date('now','localtime','-6 days'),'utc'),'');
          INSERT INTO agents(id,name,provider,status,workspace_path,prompt,created_at,updated_at)
            VALUES('b','private','"codex"','"failed"','private','private',
                   strftime('%Y-%m-%dT%H:%M:%S.999Z',date('now','localtime','-6 days'),'utc','-1 second'),'');
          INSERT INTO perpetual_loops(id,config_json,status,stage,created_at,updated_at)
            VALUES('l','{"provider":"pi","goal":"private"}','','','','');
          INSERT INTO loop_iterations(loop_id,iteration,stage,passed,summary,duration_ms,created_at)
            VALUES('l',1,'verify',1,'private',15,strftime('%Y-%m-%dT%H:%M:%SZ')),
                  ('l',2,'verify',0,'private',15,strftime('%Y-%m-%dT%H:%M:%SZ'));
        "#)?;
        let week = store.usage_stats(7)?;
        assert_eq!((week.agents, week.iterations, week.prompts), (1, 2, 0));
        assert_eq!(week.history[0].date, week.from);
        assert_eq!(week.history[1].date, week.through);
        assert_eq!(week.history[1].provider, "pi");
        assert_eq!((week.history[1].runs, week.history[1].completed), (2, 1));
        assert!(week.history.iter().all(|row| row.tokens.is_none()));
        assert_eq!(store.usage_stats(30)?.agents, 2);
        assert!(!serde_json::to_string(&week)?.contains("private"));
        Ok(())
    }

    #[test]
    fn archived_split_tasks_and_checks_use_their_own_targets() -> Result<()> {
        let store = AceStore::open_in_memory()?;
        assert!(store.usage_stats(0)?.history.is_empty());
        store.conn.lock().execute_batch(r#"
          INSERT INTO chats(id,title,target,workspace_path,updated_at,archived)
            VALUES('c','private title','{"provider":"pi"}','private path','',1);
          INSERT INTO messages(id,chat_id,role,target,body,status,created_at,request_id) VALUES
            (1,'c','user','{"provider":"pi"}','private prompt','completed',strftime('%Y-%m-%dT%H:%M:%SZ'),'r'),
            (2,'c','assistant','{"provider":"codex"}','private reply','completed',strftime('%Y-%m-%dT%H:%M:%SZ'),'r'),
            (3,'c','assistant','{"provider":"claude_code"}','','failed',strftime('%Y-%m-%dT%H:%M:%SZ'),'part'),
            (4,'c','check','{"provider":"pi"}','','completed',strftime('%Y-%m-%dT%H:%M:%SZ'),'part'),
            (5,'c','assistant','{"provider":"claude_code"}','','running',strftime('%Y-%m-%dT%H:%M:%SZ'),'retry'),
            (6,'c','orchestrator','{"provider":"pi"}','','completed',strftime('%Y-%m-%dT%H:%M:%SZ'),'r'),
            (7,'c','assistant','{"provider":"custom","launcher":"old"}','','completed','2020-01-01T12:00:00+00:00','old'),
            (8,'c','assistant','{"provider":"pi"}','','queued',strftime('%Y-%m-%dT%H:%M:%SZ'),'later'),
            (9,'c','assistant','{"provider":"pi"}','','skipped',strftime('%Y-%m-%dT%H:%M:%SZ'),'cancelled');
          INSERT INTO chat_assignments VALUES('c','r','one',2,1),('c','part','two',3,1),('c','retry','two',5,1),
            ('c','later','two',8,0),('c','cancelled','two',9,0);
          INSERT INTO schedules VALUES('job','c',1,NULL,'{}');
          INSERT INTO schedule_runs VALUES('r','job','c',0,0);
        "#)?;
        store.record_chat_tokens(2, &AgentProviderKind::Codex, 200)?;
        store.record_chat_tokens(2, &AgentProviderKind::Codex, 80)?;
        store.record_chat_tokens(2, &AgentProviderKind::GeminiCli, 90)?;
        let stats = store.usage_stats(7)?;
        assert_eq!((stats.contexts, stats.workspaces, stats.tasks), (1, 1, 2));
        assert_eq!(
            (stats.prompts, stats.dictated, stats.scheduled, stats.checks),
            (1, 1, 1, 1)
        );
        let rows = &stats.history;
        assert_eq!(rows.len(), 4);
        assert_eq!(stats.task_replies, 3);
        assert_eq!(rows[1].reports, 2);
        assert_eq!(
            (rows[0].runs, rows[0].completed, rows[0].tokens),
            (2, 0, None)
        );
        assert_eq!((rows[1].runs, rows[1].tokens), (1, Some(280)));
        assert_eq!((rows[2].runs, rows[2].tokens), (0, Some(90)));
        assert_eq!((rows[3].runs, rows[3].completed), (1, 1));
        assert!(!serde_json::to_string(&stats)?.contains("private"));
        let all = store.usage_stats(0)?;
        assert_eq!(all.history[0].launcher.as_deref(), Some("old"));
        assert_eq!(all.from, all.history[0].date);
        Ok(())
    }
}
