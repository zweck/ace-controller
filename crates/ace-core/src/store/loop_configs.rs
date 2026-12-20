use super::AceStore;
use ace_protocol::{PerpetualLoopConfig, SavedLoopConfig};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

impl AceStore {
    pub fn loop_configs(&self) -> Result<Vec<SavedLoopConfig>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT id, revision, config_json FROM loop_configs ORDER BY name_key")?;
        let mut rows = stmt.query([])?;
        let mut configs = Vec::new();
        while let Some(row) = rows.next()? {
            configs.push(SavedLoopConfig {
                id: row.get::<_, String>(0)?.parse()?,
                revision: row.get(1)?,
                config: serde_json::from_str(&row.get::<_, String>(2)?)?,
            });
        }
        Ok(configs)
    }

    pub fn loop_config(&self, id: Uuid, revision: u32) -> Result<Option<PerpetualLoopConfig>> {
        let json = self
            .conn
            .lock()
            .query_row(
                "SELECT config_json FROM loop_configs WHERE id=? AND revision=?",
                params![id.to_string(), revision],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(json.as_deref().map(serde_json::from_str).transpose()?)
    }

    // Check the revision in the write itself. An editor left open on another
    // device must never overwrite newer settings or recreate a deleted row.
    pub fn save_loop_config(
        &self,
        previous: Option<(Uuid, u32)>,
        config: PerpetualLoopConfig,
    ) -> Result<Option<SavedLoopConfig>> {
        let conn = self.conn.lock();
        let key = config.name.to_lowercase();
        let json = serde_json::to_string(&config)?;
        let (id, revision) = if let Some((id, revision)) = previous {
            let changed = conn.execute(
                "UPDATE OR IGNORE loop_configs SET name_key=?, config_json=?, revision=revision+1
                 WHERE id=? AND revision=?",
                params![key, json, id.to_string(), revision],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            (id, revision + 1)
        } else {
            let id = Uuid::new_v4();
            let changed = conn.execute(
                "INSERT INTO loop_configs(id,name_key,revision,config_json) VALUES(?,?,1,?)
                 ON CONFLICT(name_key) DO NOTHING",
                params![id.to_string(), key, json],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            (id, 1)
        };
        Ok(Some(SavedLoopConfig {
            id,
            revision,
            config,
        }))
    }

    pub fn delete_loop_config(&self, id: Uuid, revision: u32) -> Result<bool> {
        Ok(self.conn.lock().execute(
            "DELETE FROM loop_configs WHERE id=? AND revision=?",
            params![id.to_string(), revision],
        )? == 1)
    }
}
