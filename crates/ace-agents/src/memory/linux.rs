//! A transient user scope per pass. A small guardian keeps the scope alive
//! long enough to read memory.events even after the kernel kills the worker.
//! Provider argv, environment, cwd and stdio never go through systemd-run.
use super::{ACTIVE, Exhausted};
use ace_protocol::{Workload, WorkloadMemory};
use std::{
    fs, io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::Mutex,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

const MIB: u64 = 1 << 20;
const ROOT: &str = "/sys/fs/cgroup";

fn counter(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        if words.next()? != key {
            return None;
        }
        words.next()?.parse().ok()
    })
}

fn number(path: &Path, name: &str) -> Option<u64> {
    fs::read_to_string(path.join(name))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn cgroup(pid: &str) -> Option<PathBuf> {
    let data = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let relative = data.lines().find_map(|s| s.strip_prefix("0::/"))?;
    (!relative.split('/').any(|s| s == "..")).then(|| Path::new(ROOT).join(relative))
}

#[derive(Clone, Copy)]
struct Memory {
    total: u64,
    available: u64,
}

impl Memory {
    fn read() -> Option<Self> {
        let info = fs::read_to_string("/proc/meminfo").ok()?;
        let mut mem = Self {
            total: counter(&info, "MemTotal:")?.checked_mul(1024)?,
            available: counter(&info, "MemAvailable:")?.checked_mul(1024)?,
        };
        if let Some(group) = cgroup("self") {
            for dir in group.ancestors().take_while(|d| d.starts_with(ROOT)) {
                if let (Some(max), Some(current)) =
                    (number(dir, "memory.max"), number(dir, "memory.current"))
                {
                    let cache = fs::read_to_string(dir.join("memory.stat"))
                        .ok()
                        .and_then(|s| counter(&s, "inactive_file"))
                        .unwrap_or(0);
                    mem.total = mem.total.min(max);
                    mem.available = mem
                        .available
                        .min(max.saturating_sub(current.saturating_sub(cache)));
                }
            }
        }
        (mem.total > 0).then_some(mem)
    }

    fn startup(self) -> u64 {
        (self.total / 8).min(384 * MIB)
    }

    fn limit(self, pending: u64) -> Option<u64> {
        let reserve = (self.total / 8).min(4096 * MIB);
        let free = self
            .available
            .saturating_sub(reserve)
            .saturating_sub(pending);
        if free < self.startup() {
            return None;
        }
        Some((self.total / 3).min(free * 3 / 4))
    }
}

// Tokio's FIFO mutex keeps just the head of the queue polling. Reserve space
// for simultaneous launches before their allocations appear in MemAvailable.
static QUEUE: Mutex<()> = Mutex::const_new(());

pub(super) async fn admit(id: Uuid) -> Option<u64> {
    let _head = QUEUE.lock().await;
    loop {
        let mem = Memory::read()?;
        let recent = ACTIVE
            .lock()
            .values()
            .filter_map(|entry| entry.started)
            .filter(|at| at.elapsed() < Duration::from_secs(2))
            .count();
        if let Some(limit) = mem.limit(recent as u64 * mem.startup()) {
            ACTIVE.lock().get_mut(&id).unwrap().started = Some(Instant::now());
            let ceiling = std::env::var("ACE_AGENT_MEMORY_MAX_MIB")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| *n > 0)
                .and_then(|n| n.checked_mul(MIB));
            return Some(ceiling.map_or(limit, |max| max.min(limit)));
        }
        sleep(Duration::from_secs(1)).await;
    }
}

#[derive(Clone)]
pub(super) struct Group {
    path: PathBuf,
    limit: u64,
}

impl Group {
    pub(super) fn sample(&self, workload: Workload) -> WorkloadMemory {
        WorkloadMemory {
            workload,
            waiting: false,
            current_bytes: number(&self.path, "memory.current"),
            swap_bytes: number(&self.path, "memory.swap.current"),
            limit_bytes: Some(self.limit),
        }
    }

    fn exhausted(&self) -> bool {
        fs::read_to_string(self.path.join("memory.events")).is_ok_and(|events| {
            counter(&events, "oom_kill").unwrap_or(0) > 0
                || counter(&events, "oom").unwrap_or(0) > 0
        })
    }
}

// No interpolation of user data. EOF (including a daemon crash) reaps only
// this pass's subtree. A clean completion explicitly releases the guardian.
const GUARDIAN: &str = r#"
set -eu
IFS= read -r group < /proc/self/cgroup
cd "/sys/fs/cgroup${group#0::}"
mkdir guard
echo 0 > guard/cgroup.procs
echo +memory > cgroup.subtree_control
mkdir work
printf R
if ! read -r release; then echo 1 > work/cgroup.kill; fi
"#;

pub(super) struct Scope {
    pub(super) group: Group,
    guardian: Child,
}

impl Scope {
    pub(super) async fn create(id: Uuid, limit: u64) -> Option<Self> {
        // Foreground, container and non-systemd hosts may lack delegation.
        // Keep the normal provider path and pressure queue available there.
        if !Path::new("/run/systemd/system").exists() {
            return None;
        }
        match timeout(Duration::from_secs(3), Self::start(id, limit)).await {
            Ok(Ok(scope)) => Some(scope),
            result => {
                static WARNING: std::sync::Once = std::sync::Once::new();
                WARNING.call_once(|| {
                    let reason = match result {
                        Ok(Err(e)) => e.to_string(),
                        _ => "scope setup timed out".to_owned(),
                    };
                    eprintln!("ACE could not isolate an agent in a systemd scope ({reason}). Memory pressure queuing remains active.");
                });
                None
            }
        }
    }

    async fn start(id: Uuid, limit: u64) -> io::Result<Self> {
        let unit = format!("ace-worker-{}.scope", id.simple());
        let mut command = Command::new("/usr/bin/systemd-run");
        command.env_clear().env("PATH", "/usr/bin:/bin");
        for key in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut guardian = command
            .args([
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--description=ACE worker",
                "--property=Delegate=yes",
                "--property=OOMPolicy=continue",
                "--unit",
                &unit,
                "--",
                "/bin/sh",
                "-c",
                GUARDIAN,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // Cancelling during registration must let systemd finish attaching
            // its PID. Killing systemd-run early can strand an empty scope.
            // Closing the pipes stops the guardian as soon as it starts.
            .process_group(0)
            .spawn()?;
        if guardian.stdout.take().unwrap().read_u8().await? != b'R' {
            return Err(io::Error::other("Invalid scope response"));
        }
        let base = cgroup(&guardian.id().unwrap().to_string())
            .filter(|path| path.ends_with(format!("{unit}/guard")))
            .ok_or_else(|| io::Error::other("Missing delegated scope"))?;
        let path = base.with_file_name("work");
        // Never move a worker out of a service-specific resource ceiling,
        // or try to migrate across a non-delegated common ancestor.
        let origin = cgroup("self").ok_or_else(|| io::Error::other("Missing source group"))?;
        let common = origin
            .ancestors()
            .find(|ancestor| path.starts_with(ancestor))
            .unwrap();
        if origin
            .ancestors()
            .take_while(|p| *p != common)
            .any(|p| number(p, "memory.max").is_some())
        {
            return Err(io::Error::other("Existing service memory limit"));
        }
        fs::OpenOptions::new()
            .write(true)
            .open(common.join("cgroup.procs"))?;
        fs::OpenOptions::new()
            .write(true)
            .open(path.join("cgroup.kill"))?;
        fs::write(path.join("memory.oom.group"), "1")?;
        fs::write(path.join("memory.max"), limit.to_string())?;

        if path.join("memory.swap.max").exists() {
            fs::write(
                path.join("memory.swap.max"),
                (limit / 8).min(1024 * MIB).to_string(),
            )?;
        }
        Ok(Self {
            group: Group { path, limit },
            guardian,
        })
    }

    pub(super) fn configure(&self, cmd: &mut Command) -> io::Result<()> {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(self.group.path.join("cgroup.procs"))?;
        // SAFETY: after fork only write(2) and errno access are used. Writing
        // zero migrates the child itself before exec, without a PID race.
        unsafe {
            cmd.pre_exec(move || {
                if libc::write(file.as_raw_fd(), b"0".as_ptr().cast(), 1) == 1 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
        Ok(())
    }

    pub(super) async fn finish(&mut self, success: bool) -> anyhow::Result<()> {
        if self.group.exhausted() {
            return Err(Exhausted(self.group.limit).into());
        }
        if success && let Some(mut input) = self.guardian.stdin.take() {
            let _ = input.write_all(b"done\n").await;
        }
        Ok(())
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.guardian.stdin.is_some() {
            let _ = fs::write(self.group.path.join("cgroup.kill"), "1");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_accounts_for_pressure_bursts_and_host_size() {
        let small = Memory {
            total: 8192 * MIB,
            available: 1280 * MIB,
        };
        assert!(small.limit(0).is_none());
        let recovered = Memory {
            available: 1600 * MIB,
            ..small
        };
        assert!(recovered.limit(0).is_some());
        assert!(recovered.limit(recovered.startup()).is_none());
        for gib in [8, 32, 128] {
            let total = gib * 1024 * MIB;
            let mem = Memory {
                total,
                available: total,
            };
            assert_eq!(mem.limit(0), Some(total / 3));
        }
        assert_eq!(counter("oom 0\noom_kill 1\n", "oom_kill"), Some(1));
        assert_eq!(counter("MemTotal: 20 kB", "MemAvailable:"), None);
    }

    #[tokio::test]
    #[ignore = "requires a delegated systemd user bus and cgroup v2"]
    async fn real_scope_isolates_descendants_and_reports_oom() {
        let origin = cgroup("self").unwrap();
        let mut scope = Scope::start(Uuid::new_v4(), 48 * MIB).await.unwrap();
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "python3 -c 'import time; time.sleep(0.35); x=bytearray(96*1024*1024)'; exit 0",
        ]);
        scope.configure(&mut command).unwrap();
        let mut child = command.kill_on_drop(true).spawn().unwrap();
        assert_eq!(
            cgroup(&child.id().unwrap().to_string()).unwrap(),
            scope.group.path
        );
        assert_ne!(origin, scope.group.path);
        assert_eq!(number(&scope.group.path, "memory.max"), Some(48 * MIB));
        sleep(Duration::from_millis(150)).await;
        let sample = scope.group.sample(Workload::Agent {
            agent_id: Uuid::nil(),
        });
        assert!(sample.current_bytes.unwrap() > MIB);
        let status = timeout(Duration::from_secs(10), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(!status.success());
        assert!(scope.finish(false).await.unwrap_err().is::<Exhausted>());
        assert_eq!(cgroup("self").unwrap(), origin);
    }
}
