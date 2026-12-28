use super::AceStore;
use ace_protocol::{AgentProfile, Workspace};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Row, params};
use std::path::Path;

const ACTIVE_CHATS: &str = "FROM chats WHERE coalesce(worktree_path,workspace_path)=w.path
    AND archived=0 AND id NOT IN (SELECT chat_id FROM archived_schedule_chats)";
// Match Chat.unread even when a higher-priority status hides the unread dot.
const UNREAD: &str = "AND (EXISTS(SELECT 1 FROM chat_unread_markers WHERE chat_id=chats.id)
    OR EXISTS(SELECT 1 FROM chat_attention WHERE chat_id=chats.id AND kind IN ('unread','error')))";

fn spaces(suffix: &str) -> String {
    format!(
        "SELECT w.id,w.path,w.root,w.name,w.branch,w.pinned,w.archived,
 (SELECT count(*) {ACTIVE_CHATS}),
 (SELECT count(*) FROM chats WHERE coalesce(worktree_path,workspace_path)=w.path
    AND archived=1),
 w.branch IS NOT NULL AND EXISTS(
    SELECT 1 FROM chats c JOIN schedule_runs r ON c.id=r.chat_id
    JOIN schedules s ON s.id=r.schedule_id
    WHERE c.worktree_path=w.path AND r.archive AND json_extract(s.data,'$.workspace_id')<>w.id),
 (SELECT count(*) {ACTIVE_CHATS} {UNREAD})
 FROM workspaces w {suffix}"
    )
}

fn workspace(r: &Row<'_>) -> rusqlite::Result<Workspace> {
    let path: String = r.get(1)?;
    let mut name: String = r.get(3)?;
    if name.is_empty() {
        name = default_name(&path);
    }
    Ok(Workspace {
        id: r.get(0)?,
        path,
        root: r.get(2)?,
        name,
        branch: r.get(4)?,
        pinned: r.get(5)?,
        archived: r.get(6)?,
        chats: r.get(7)?,
        unread_chats: r.get(10)?,
        archived_chats: r.get(8)?,
        archived_runs_only: r.get::<_, u32>(7)? == 0 && r.get::<_, u32>(8)? == 0 && r.get(9)?,
    })
}
fn default_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned()
}
impl AceStore {
    /// Re-registration is idempotent, including on upgrades. Never unarchive implicitly.
    pub fn register_workspace(
        &self,
        path: &str,
        root: &str,
        name: &str,
        branch: Option<&str>,
    ) -> Result<Workspace> {
        let db = self.conn.lock();
        let name = if name.is_empty() {
            default_name(path)
        } else {
            name.into()
        };
        db.execute(
            "INSERT OR IGNORE INTO workspaces(path,root,name,branch) VALUES (?,?,?,?)",
            params![path, root, name, branch],
        )?;
        Ok(db.query_row(&spaces("WHERE path=?"), [path], workspace)?)
    }
    pub fn workspaces(&self) -> Result<Vec<Workspace>> {
        let db = self.conn.lock();
        let mut q = db.prepare(&spaces(
            "ORDER BY archived,pinned DESC,name COLLATE NOCASE,id",
        ))?;
        Ok(q.query_map([], workspace)?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn workspace(&self, id: i64) -> Result<Option<Workspace>> {
        Ok(self
            .conn
            .lock()
            .query_row(&spaces("WHERE id=?"), [id], workspace)
            .optional()?)
    }
    pub fn workspace_unread(&self, path: &str) -> Result<(i64, u32)> {
        Ok(self.conn.lock().query_row(
            &format!("SELECT w.id,(SELECT count(*) {ACTIVE_CHATS} {UNREAD}) FROM workspaces w WHERE w.path=?"),
            [path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }
    pub fn workspace_active(&self, path: &str) -> Result<bool> {
        Ok(self.conn.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM workspaces WHERE path=? AND archived=0)",
            [path],
            |r| r.get(0),
        )?)
    }
    pub fn update_workspace(&self, w: &Workspace) -> Result<()> {
        let db = self.conn.lock();
        if w.archived {
            let running: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM chats c JOIN messages m ON m.chat_id=c.id
                 WHERE m.status='running' AND coalesce(c.worktree_path,c.workspace_path)=?)",
                [&w.path],
                |r| r.get(0),
            )?;
            ensure!(!running, "Finish or stop running chats before archiving");
        }
        db.execute(
            "UPDATE workspaces SET name=?,pinned=?,archived=? WHERE id=?",
            params![w.name, w.pinned, w.archived, w.id],
        )?;
        Ok(())
    }
    pub fn disabled_providers(&self) -> Result<Vec<String>> {
        let db = self.conn.lock();
        let mut q = db.prepare("SELECT id FROM hidden_chat_providers")?;
        Ok(q.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn set_provider_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        self.conn.lock().execute(
            if enabled {
                "DELETE FROM hidden_chat_providers WHERE id=?"
            } else {
                "INSERT OR IGNORE INTO hidden_chat_providers VALUES(?)"
            },
            [id],
        )?;
        Ok(())
    }
    pub fn profiles(&self) -> Result<Vec<AgentProfile>> {
        let db = self.conn.lock();
        let mut q = db.prepare(
            "SELECT name,target,is_default FROM agent_profiles ORDER BY is_default DESC,name",
        )?;
        let mut profiles = vec![];
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            profiles.push(AgentProfile {
                name: r.get(0)?,
                target: serde_json::from_str(r.get_ref(1)?.as_str()?)?,
                is_default: r.get(2)?,
            });
        }
        Ok(profiles)
    }
    pub fn save_profile(&self, p: &AgentProfile) -> Result<()> {
        let mut db = self.conn.lock();
        let tx = db.transaction()?;
        if p.is_default {
            tx.execute(
                "UPDATE agent_profiles SET is_default=0 WHERE is_default=1",
                [],
            )?;
        }
        tx.execute(
            "INSERT INTO agent_profiles(name,target,is_default) VALUES (?,?,?)
        ON CONFLICT(name) DO UPDATE SET target=excluded.target,is_default=excluded.is_default",
            params![p.name, serde_json::to_string(&p.target)?, p.is_default],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub fn remove_profile(&self, name: &str) -> Result<()> {
        self.conn
            .lock()
            .execute("DELETE FROM agent_profiles WHERE name=?", [name])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_protocol::{Chat, ChatTarget};
    use uuid::Uuid;
    #[test]
    fn existing_chats_import_once_and_archive_keeps_history() {
        let db = AceStore::open_in_memory().unwrap();
        let target: ChatTarget =
            serde_json::from_str(r#"{"provider":"codex","model":null}"#).unwrap();
        let c = Chat {
            id: Uuid::new_v4(),
            target: target.clone(),
            subagent_target: None,
            title: "old".into(),
            workspace_path: "/project".into(),
            worktree_path: Some("/project-branch".into()),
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
            updated_at: chrono::Utc::now(),
        };
        db.create_chat(&c).unwrap();
        db.configure_and_migrate().unwrap();
        let mut w = db.workspaces().unwrap().pop().unwrap();
        assert_eq!(w.name, "project-branch");
        assert_eq!(w.root, "/project");
        assert_eq!(w.chats, 1);
        assert_eq!(db.chats(0, Some(w.id)).unwrap()[0].id, c.id);
        let reply = db
            .start_turn(c.id, &target, Uuid::new_v4(), "test")
            .unwrap();
        w.archived = true;
        assert!(db.update_workspace(&w).is_err());
        db.recover_chats().unwrap();
        db.update_workspace(&w).unwrap();
        db.configure_and_migrate().unwrap();
        assert_eq!(db.workspaces().unwrap().len(), 1);
        assert!(db.chats(0, None).unwrap().is_empty());
        assert_eq!(db.messages(c.id, None).unwrap()[1].id, reply);
        w.name = "Release".into();
        w.archived = false;
        db.update_workspace(&w).unwrap();
        assert_eq!(db.workspace(w.id).unwrap().unwrap().name, "Release");
        assert_eq!(db.chats(0, None).unwrap().len(), 1);
    }

    #[test]
    fn profiles_have_one_default_and_disabled_launchers_are_independent() {
        let db = AceStore::open_in_memory().unwrap();
        let mut profile:AgentProfile=serde_json::from_value(serde_json::json!({"name":"Plan","is_default":true,"provider":"codex","launcher":"work","mode":"read-only","effort":"high"})).unwrap();
        db.save_profile(&profile).unwrap();
        profile.name = "Review".into();
        db.save_profile(&profile).unwrap();
        let rows = db.profiles().unwrap();
        assert_eq!(rows[0].target, profile.target);
        assert!(rows[0].is_default && !rows[1].is_default);
        db.remove_profile("review").unwrap();
        assert_eq!(db.profiles().unwrap().len(), 1);
        db.set_provider_enabled("@work", false).unwrap();
        assert_eq!(db.disabled_providers().unwrap(), vec!["@work"]);
        db.set_provider_enabled("@work", true).unwrap();
        assert!(db.disabled_providers().unwrap().is_empty());
    }
}
