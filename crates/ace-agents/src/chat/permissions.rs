//! Short-lived ACP requests. Only the provider task owns the ticket. Dropping
//! it on Stop, replacement, timeout, disconnect from agy or completion revokes it.
use ace_protocol::ServerEvent;
use anyhow::{Result, ensure};
use parking_lot::Mutex;
use serde::Serialize;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast, mpsc},
    time::Instant,
};
use uuid::Uuid;

const REVIEW_LIMIT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum Source {
    Chat {
        chat_id: Uuid,
        message_id: i64,
        task_id: Option<Uuid>,
        title: String,
    },
    Loop {
        chat_id: Option<Uuid>,
        loop_id: Uuid,
        title: String,
        iteration: u32,
    },
    Agent {
        agent_id: Uuid,
        title: String,
    },
}

impl Source {
    pub fn chat_id(&self) -> Option<Uuid> {
        match self {
            Self::Chat { chat_id, .. } => Some(*chat_id),
            Self::Loop { chat_id, .. } => *chat_id,
            Self::Agent { .. } => None,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Request {
    pub id: Uuid,
    #[serde(flatten)]
    pub source: Source,
    pub workspace: String,
    pub action: String,
    pub target: String,
    #[serde(skip)]
    pub tool_digest: String,
}

struct Pending {
    request: Request,
    deadline: Instant,
    answer: mpsc::UnboundedSender<(Uuid, bool)>,
}

pub struct Permissions {
    #[cfg(unix)]
    pub browser: std::sync::OnceLock<mpsc::Sender<super::browser::Task>>,
    entries: Mutex<Vec<Pending>>,
    events: broadcast::Sender<ServerEvent>,
    deny_all: bool,
}

pub(super) struct Ticket {
    pub id: Uuid,
    pub deadline: Instant,
    owner: Arc<Permissions>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.owner.remove(self.id);
    }
}

impl Permissions {
    pub fn new(events: broadcast::Sender<ServerEvent>) -> Arc<Self> {
        Arc::new(Self {
            #[cfg(unix)]
            browser: Default::default(),
            entries: Mutex::new(Vec::new()),
            events,
            deny_all: false,
        })
    }

    /// Non-interactive broker that rejects every ACP tool permission request
    /// without surfacing banners or blocking on user approval.
    pub fn deny_all() -> Arc<Self> {
        let (events, _) = broadcast::channel(1);
        Arc::new(Self {
            #[cfg(unix)]
            browser: Default::default(),
            entries: Mutex::new(Vec::new()),
            events,
            deny_all: true,
        })
    }

    pub fn is_deny_all(&self) -> bool {
        self.deny_all
    }

    // Never put a capability, path or command on the public event bus.
    fn changed(&self, requested: bool, source: &Source) {
        let chat_id = source.chat_id();
        let _ = self
            .events
            .send(ServerEvent::ChatPermissionsChanged { requested, chat_id });
    }

    pub(super) fn ask(
        self: &Arc<Self>,
        request: Request,
        answer: mpsc::UnboundedSender<(Uuid, bool)>,
    ) -> Result<Ticket> {
        let mut entries = self.entries.lock();
        ensure!(entries.len() < 64, "Too many pending Antigravity requests");
        let id = request.id;
        let deadline = Instant::now() + REVIEW_LIMIT;
        entries.push(Pending {
            request,
            deadline,
            answer,
        });
        self.changed(true, &entries.last().unwrap().request.source);
        Ok(Ticket {
            id,
            deadline,
            owner: self.clone(),
        })
    }

    pub fn list(&self) -> Vec<Request> {
        self.entries
            .lock()
            .iter()
            .filter(|p| p.deadline > Instant::now())
            .map(|p| p.request.clone())
            .collect()
    }

    fn remove(&self, id: Uuid) -> Option<Pending> {
        let mut entries = self.entries.lock();
        let i = entries.iter().position(|p| p.request.id == id)?;
        let entry = entries.remove(i);
        self.changed(false, &entry.request.source);
        Some(entry)
    }

    pub fn decide(&self, id: Uuid, allow: bool) -> Option<Request> {
        let p = self.remove(id)?;
        (p.deadline > Instant::now() && p.answer.send((id, allow)).is_ok()).then_some(p.request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requests_are_single_use_ephemeral_and_isolated() {
        let (events, mut changes) = broadcast::channel(32);
        let queue = Permissions::new(events);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let add = || {
            queue
                .ask(
                    Request {
                        id: Uuid::new_v4(),
                        source: Source::Agent {
                            agent_id: Uuid::new_v4(),
                            title: "test".into(),
                        },
                        workspace: "/private".into(),
                        action: "Read".into(),
                        target: "secret".into(),
                        tool_digest: "secret".into(),
                    },
                    tx.clone(),
                )
                .unwrap()
        };
        let a = add();
        let b = add();
        let event = serde_json::to_string(&changes.recv().await.unwrap()).unwrap();
        assert!(
            !event.contains("private")
                && !event.contains("secret")
                && !event.contains(&a.id.to_string())
        );
        assert_eq!(queue.list().len(), 2);
        assert!(queue.decide(b.id, false).is_some());
        assert!(queue.decide(b.id, true).is_none());
        assert_eq!(rx.recv().await, Some((b.id, false)));
        let stale = a.id;
        drop(a);
        assert!(queue.decide(stale, true).is_none());
        assert!(queue.list().is_empty());
        let expired = add();
        queue.entries.lock()[0].deadline = Instant::now();
        assert!(queue.list().is_empty());
        assert!(queue.decide(expired.id, true).is_none());
        assert!(rx.try_recv().is_err());
    }
}
