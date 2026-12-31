//! Ephemeral live approval requests raised by running subagents when the
//! orchestrator cannot safely answer or approve on the user's behalf.
use ace_protocol::{HandoffKind, SubagentApproval};
use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use std::collections::VecDeque;
use tokio::sync::watch;
use uuid::Uuid;

const DEFAULT_TIMEOUT_SECS: i64 = 15 * 60;
const MAX_PENDING: usize = 32;
const MAX_RESOLVED: usize = 64;
const RESOLVED_TTL_SECS: i64 = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Pending,
    Adjusted,
    Returned,
    Approved { note: Option<String> },
    Denied { note: Option<String> },
    Cancelled { reason: String },
    Expired,
}

impl Resolution {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }
}

struct Entry {
    approval: SubagentApproval,
    state: watch::Sender<Resolution>,
    resolved_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub struct SubagentApprovals {
    entries: Mutex<VecDeque<Entry>>,
}

pub fn approval_timeout() -> Duration {
    let secs = std::env::var("ACE_SUBAGENT_APPROVAL_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .map(|v| v.clamp(2, 3600))
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    Duration::seconds(secs)
}

pub struct CreateApproval {
    pub chat_id: Uuid,
    pub task_id: Uuid,
    pub message_id: i64,
    pub title: String,
    pub question: String,
    pub detail: Option<String>,
    pub orchestrator_note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateError {
    AlreadyPendingForTask,
    QueueFull,
}

impl SubagentApprovals {
    pub fn new() -> Self {
        Self::default()
    }

    fn prune_locked(entries: &mut VecDeque<Entry>, now: DateTime<Utc>) -> Vec<Uuid> {
        let mut expired_chats = Vec::new();
        for entry in entries.iter_mut() {
            if entry.state.borrow().is_pending() && entry.approval.expires_at <= now {
                entry.state.send_replace(Resolution::Expired);
                entry.resolved_at = Some(now);
                if !expired_chats.contains(&entry.approval.chat_id) {
                    expired_chats.push(entry.approval.chat_id);
                }
            }
        }
        let cutoff = now - Duration::seconds(RESOLVED_TTL_SECS);
        entries
            .retain(|e| e.state.borrow().is_pending() || e.resolved_at.is_none_or(|t| t > cutoff));
        while entries
            .iter()
            .filter(|e| !e.state.borrow().is_pending())
            .count()
            > MAX_RESOLVED
        {
            if let Some(pos) = entries.iter().position(|e| !e.state.borrow().is_pending()) {
                entries.remove(pos);
            } else {
                break;
            }
        }
        expired_chats
    }

    pub fn create(&self, input: CreateApproval) -> Result<SubagentApproval, CreateError> {
        self.insert(input, false, None, None)
    }

    #[cfg(unix)]
    pub(super) fn create_handoff(
        &self,
        input: CreateApproval,
    ) -> Result<SubagentApproval, CreateError> {
        self.insert(input, true, None, None)
    }

    pub(crate) fn create_typed_handoff(
        &self,
        input: CreateApproval,
        kind: HandoffKind,
        ttl: Duration,
    ) -> Result<SubagentApproval, CreateError> {
        self.insert(input, false, Some(kind), Some(ttl))
    }

    fn insert(
        &self,
        input: CreateApproval,
        browser_handoff: bool,
        handoff_kind: Option<HandoffKind>,
        ttl_override: Option<Duration>,
    ) -> Result<SubagentApproval, CreateError> {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        if entries.iter().any(|e| {
            e.state.borrow().is_pending()
                && e.approval.chat_id == input.chat_id
                && e.approval.task_id == input.task_id
                && (!input.task_id.is_nil() || e.approval.message_id == input.message_id)
        }) {
            return Err(CreateError::AlreadyPendingForTask);
        }
        if entries
            .iter()
            .filter(|e| e.state.borrow().is_pending())
            .count()
            >= MAX_PENDING
        {
            return Err(CreateError::QueueFull);
        }
        let ttl = if let Some(custom) = ttl_override {
            custom.clamp(Duration::seconds(5), Duration::minutes(15))
        } else if browser_handoff {
            approval_timeout().min(Duration::minutes(5))
        } else {
            approval_timeout()
        };
        let approval = SubagentApproval {
            id: Uuid::new_v4(),
            browser_handoff,
            handoff_kind,
            chat_id: input.chat_id,
            task_id: input.task_id,
            message_id: input.message_id,
            title: input.title,
            question: input.question,
            detail: input.detail,
            orchestrator_note: input.orchestrator_note,
            created_at: now,
            expires_at: now + ttl,
        };
        let (state, _) = watch::channel(Resolution::Pending);
        entries.push_back(Entry {
            approval: approval.clone(),
            state,
            resolved_at: None,
        });
        Ok(approval)
    }

    pub fn for_chat(&self, chat_id: Uuid) -> Vec<SubagentApproval> {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        entries
            .iter()
            .filter(|e| e.state.borrow().is_pending() && e.approval.chat_id == chat_id)
            .map(|e| e.approval.clone())
            .collect()
    }

    pub fn has_pending_for_chat(&self, chat_id: Uuid) -> bool {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        entries
            .iter()
            .any(|e| e.state.borrow().is_pending() && e.approval.chat_id == chat_id)
    }

    pub fn has_pending_for_task(&self, chat_id: Uuid, task_id: Uuid) -> bool {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        entries.iter().any(|e| {
            e.state.borrow().is_pending()
                && e.approval.chat_id == chat_id
                && e.approval.task_id == task_id
        })
    }

    /// Peek at an active pending approval (used to validate the owning task before deciding).
    pub fn peek_pending(&self, chat_id: Uuid, id: Uuid) -> Option<SubagentApproval> {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        entries
            .iter()
            .find(|e| {
                e.approval.id == id
                    && e.approval.chat_id == chat_id
                    && e.state.borrow().is_pending()
            })
            .map(|e| e.approval.clone())
    }

    pub(crate) fn return_handoff(&self, chat_id: Uuid, id: Uuid) -> bool {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        let Some(entry) = entries.iter_mut().find(|e| {
            e.approval.id == id
                && e.approval.chat_id == chat_id
                && e.approval.is_handoff()
                && e.approval.expires_at > now
                && e.state.borrow().is_pending()
        }) else {
            return false;
        };
        entry.state.send_replace(Resolution::Returned);
        entry.resolved_at = Some(now);
        true
    }

    pub(crate) fn cancel_by_id(&self, chat_id: Uuid, id: Uuid, reason: &str) -> bool {
        self.close(
            chat_id,
            id,
            Resolution::Cancelled {
                reason: reason.to_string(),
            },
        )
    }

    pub(super) fn adjusted(&self, chat_id: Uuid, id: Uuid) -> bool {
        self.close(chat_id, id, Resolution::Adjusted)
    }

    fn close(&self, chat_id: Uuid, id: Uuid, resolution: Resolution) -> bool {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        let Some(entry) = entries.iter_mut().find(|e| {
            e.approval.id == id && e.approval.chat_id == chat_id && e.state.borrow().is_pending()
        }) else {
            return false;
        };
        entry.state.send_replace(resolution);
        entry.resolved_at = Some(now);
        true
    }

    /// Consume a pending approval once with an Approved or Denied resolution.
    pub fn decide(
        &self,
        chat_id: Uuid,
        id: Uuid,
        approve: bool,
        note: Option<String>,
    ) -> Option<SubagentApproval> {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        let entry = entries
            .iter_mut()
            .find(|e| e.approval.id == id && e.approval.chat_id == chat_id)?;
        if !entry.state.borrow().is_pending() || (entry.approval.is_handoff() && approve) {
            return None;
        }
        let resolution = if approve {
            Resolution::Approved { note }
        } else {
            Resolution::Denied { note }
        };
        entry.state.send_replace(resolution);
        entry.resolved_at = Some(now);
        Some(entry.approval.clone())
    }

    /// Subscribe to an approval's status for long-polling. Returns `None` if unknown
    /// or not owned by `(chat_id, task_id)`.
    pub fn subscribe(
        &self,
        chat_id: Uuid,
        id: Uuid,
        task_id: Option<Uuid>,
    ) -> Option<(SubagentApproval, watch::Receiver<Resolution>)> {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        let entry = entries.iter().find(|e| {
            e.approval.id == id
                && e.approval.chat_id == chat_id
                && task_id.is_none_or(|t| e.approval.task_id == t)
        })?;
        Some((entry.approval.clone(), entry.state.subscribe()))
    }

    /// Cancel any pending approval owned by a specific subagent task.
    /// Returns true if at least one pending approval was cancelled.
    pub fn cancel_for_task(&self, chat_id: Uuid, task_id: Uuid, reason: &str) -> bool {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        Self::prune_locked(&mut entries, now);
        let mut changed = false;
        for entry in entries.iter_mut() {
            if entry.state.borrow().is_pending()
                && entry.approval.chat_id == chat_id
                && entry.approval.task_id == task_id
            {
                entry.state.send_replace(Resolution::Cancelled {
                    reason: reason.to_string(),
                });
                entry.resolved_at = Some(now);
                changed = true;
            }
        }
        changed
    }

    /// Expire any overdue pending approvals and return affected chat IDs + task/message pairs.
    pub fn expire_due(&self) -> Vec<(Uuid, Uuid, i64)> {
        let now = Utc::now();
        let mut entries = self.entries.lock();
        let mut expired = Vec::new();
        for entry in entries.iter_mut() {
            if entry.state.borrow().is_pending() && entry.approval.expires_at <= now {
                entry.state.send_replace(Resolution::Expired);
                entry.resolved_at = Some(now);
                expired.push((
                    entry.approval.chat_id,
                    entry.approval.task_id,
                    entry.approval.message_id,
                ));
            }
        }
        Self::prune_locked(&mut entries, now);
        expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn handoff_requires_one_explicit_return_and_cannot_approve_other_work() {
        let broker = SubagentApprovals::new();
        let chat_id = Uuid::new_v4();
        let task_id = Uuid::new_v4();
        let request = || CreateApproval {
            chat_id,
            task_id,
            message_id: 7,
            title: "Browser handoff".into(),
            question: "Practice sign-in".into(),
            detail: None,
            orchestrator_note: None,
        };
        let a = broker.create_handoff(request()).unwrap();
        assert!(a.browser_handoff && a.expires_at - a.created_at <= Duration::minutes(5));
        assert!(broker.decide(chat_id, a.id, true, None).is_none());
        assert!(!broker.return_handoff(Uuid::new_v4(), a.id));
        assert!(broker.return_handoff(chat_id, a.id));
        assert!(!broker.return_handoff(chat_id, a.id));
        let b = broker.create_handoff(request()).unwrap();
        assert!(broker.decide(chat_id, b.id, false, None).is_some());
        assert!(!broker.return_handoff(chat_id, b.id));
        let c = broker.create(request()).unwrap();
        assert!(!broker.return_handoff(chat_id, c.id));
        assert!(broker.decide(chat_id, c.id, true, None).is_some());
    }

    #[test]
    fn approvals_are_single_use_per_task_and_revoked_on_cancel() {
        let broker = SubagentApprovals::new();
        let chat = Uuid::new_v4();
        let task = Uuid::new_v4();
        let created = broker
            .create(CreateApproval {
                chat_id: chat,
                task_id: task,
                message_id: 42,
                title: "Delete old migrations?".into(),
                question: "Can I delete the 3 legacy migration files?".into(),
                detail: Some("Affects migrations/001..003".into()),
                orchestrator_note: Some("Requires explicit user confirmation.".into()),
            })
            .unwrap();
        assert_eq!(broker.for_chat(chat).len(), 1);
        assert_eq!(
            broker.create(CreateApproval {
                chat_id: chat,
                task_id: task,
                message_id: 42,
                title: "Second?".into(),
                question: "Another?".into(),
                detail: None,
                orchestrator_note: None,
            }),
            Err(CreateError::AlreadyPendingForTask)
        );
        let (_, rx) = broker.subscribe(chat, created.id, Some(task)).unwrap();
        assert_eq!(*rx.borrow(), Resolution::Pending);
        assert!(
            broker
                .decide(chat, created.id, true, Some("Only 001 and 002".into()))
                .is_some()
        );
        // Single-use: second decision fails cleanly.
        assert!(broker.decide(chat, created.id, false, None).is_none());
        assert_eq!(
            *rx.borrow(),
            Resolution::Approved {
                note: Some("Only 001 and 002".into())
            }
        );
        assert!(broker.for_chat(chat).is_empty());

        // Second approval on same task works after first is resolved, and revokes on cancel.
        let second = broker
            .create(CreateApproval {
                chat_id: chat,
                task_id: task,
                message_id: 42,
                title: "Push branch?".into(),
                question: "Can I push to origin?".into(),
                detail: None,
                orchestrator_note: None,
            })
            .unwrap();
        let (_, rx2) = broker.subscribe(chat, second.id, Some(task)).unwrap();
        assert!(broker.cancel_for_task(chat, task, "Stopped"));
        assert!(!broker.cancel_for_task(chat, task, "Stopped"));
        assert_eq!(
            *rx2.borrow(),
            Resolution::Cancelled {
                reason: "Stopped".into()
            }
        );
        assert!(broker.decide(chat, second.id, true, None).is_none());
    }
}
