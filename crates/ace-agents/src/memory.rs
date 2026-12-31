//! Process-wide admission for provider turns, standalone agents and loop commands.
//! A permit lives exactly as long as its pass, including when a future is dropped.
use crate::chat::permissions::Source;
use ace_protocol::{Workload, WorkloadMemory};
use parking_lot::Mutex;
use std::sync::LazyLock;
use tokio::process::Command;
use uuid::Uuid;

#[cfg(target_os = "linux")]
mod linux;

impl From<&Source> for Workload {
    fn from(source: &Source) -> Self {
        match *source {
            Source::Chat {
                chat_id,
                task_id,
                message_id,
                ..
            } => Self::Chat {
                chat_id,
                task_id,
                message_id,
            },
            Source::Loop { loop_id, .. } => Self::Loop { loop_id },
            Source::Agent { agent_id, .. } => Self::Agent { agent_id },
        }
    }
}

#[derive(Debug)]
pub struct Exhausted(pub u64);

impl std::fmt::Display for Exhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Agent memory limit exceeded ({} MiB). Automatic retry skipped. Reduce the workload before trying again.",
            self.0 / 1_048_576
        )
    }
}
impl std::error::Error for Exhausted {}

/// Also recognize explicit errors from runtimes with their own heap limits.
/// A signal alone doesn't tell us whether a process ran out of memory.
pub fn memory_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "out of memory",
        "outofmemoryerror",
        "cannot allocate memory",
        "oom-kill",
        "oom_kill",
        "oomkilled",
        "memory limit exceeded",
        "memory allocation failed",
        "std::bad_alloc",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

#[derive(Clone)]
struct Entry {
    workload: Workload,
    waiting: bool,
    #[cfg(target_os = "linux")]
    group: Option<linux::Group>,
    #[cfg(target_os = "linux")]
    started: Option<tokio::time::Instant>,
}

static ACTIVE: LazyLock<Mutex<std::collections::HashMap<Uuid, Entry>>> =
    LazyLock::new(Default::default);

pub fn snapshot() -> Vec<WorkloadMemory> {
    let entries = ACTIVE.lock().values().cloned().collect::<Vec<_>>();
    entries
        .into_iter()
        .map(|entry| {
            #[cfg(target_os = "linux")]
            if let Some(group) = entry.group {
                return group.sample(entry.workload);
            }
            WorkloadMemory {
                workload: entry.workload,
                waiting: entry.waiting,
                current_bytes: None,
                swap_bytes: None,
                limit_bytes: None,
            }
        })
        .collect()
}

pub struct Permit {
    id: Uuid,
    #[cfg(target_os = "linux")]
    scope: Option<linux::Scope>,
}

impl Permit {
    pub async fn acquire(workload: Workload) -> Self {
        let id = Uuid::new_v4();
        ACTIVE.lock().insert(
            id,
            Entry {
                workload,
                waiting: true,
                #[cfg(target_os = "linux")]
                group: None,
                #[cfg(target_os = "linux")]
                started: None,
            },
        );
        #[allow(unused_mut)]
        let mut permit = Self {
            id,
            #[cfg(target_os = "linux")]
            scope: None,
        };
        #[cfg(target_os = "linux")]
        {
            let limit = linux::admit(id).await;
            if let Some(bytes) = limit {
                permit.scope = linux::Scope::create(id, bytes).await;
            }
        }
        let mut active = ACTIVE.lock();
        let entry = active.get_mut(&id).unwrap();
        entry.waiting = false;
        #[cfg(target_os = "linux")]
        {
            entry.group = permit.scope.as_ref().map(|scope| scope.group.clone());
        }
        permit
    }

    pub fn configure(&self, cmd: &mut Command) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(scope) = &self.scope {
            scope.configure(cmd)?;
        }
        // Let Gradle decide when its own daemon is idle, including when shared
        // with another build. Leave explicit environment settings alone.
        if std::env::var_os("GRADLE_OPTS").is_none()
            && !cmd.as_std().get_envs().any(|(key, _)| key == "GRADLE_OPTS")
        {
            cmd.env("GRADLE_OPTS", "-Dorg.gradle.daemon.idletimeout=300000");
        }
        Ok(())
    }

    /// Prefer kernel evidence over generic broken pipes or an abrupt EOF.
    /// Preserve intentionally detached services after a successful pass.
    #[allow(unused_mut)]
    pub async fn finish(mut self, success: bool) -> anyhow::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(scope) = &mut self.scope {
            scope.finish(success).await?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = success;
        Ok(())
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE.lock().remove(&self.id);
    }
}
