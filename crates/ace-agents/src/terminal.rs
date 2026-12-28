//! Lightweight POSIX PTY terminal manager with bounded ring scrollback.
//! Supports interactive workspace shells and host-defined CLI re-authentication flows
//! with zero external PTY dependencies and strict memory caps.

use crate::launchers::Launcher;
use ace_protocol::{AgentProviderKind, TerminalKind, TerminalSession, TerminalStatus};
use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::Utc;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

const MAX_RUNNING: usize = 8;
const MAX_HISTORY: usize = 16;
const RING_CAP_BYTES: usize = 64 * 1024;
const MAX_INPUT_BYTES: usize = 16 * 1024;

pub type TerminalOutputCb = Arc<dyn Fn(Uuid, u64, String) + Send + Sync>;
pub type TerminalUpdateCb = Arc<dyn Fn(TerminalSession) + Send + Sync>;
pub type TerminalCloseCb = Arc<dyn Fn(Uuid, Option<i32>, TerminalKind) + Send + Sync>;

pub struct SpawnTerminalSpec {
    pub title: String,
    pub workspace_id: Option<i64>,
    pub workspace_path: String,
    pub kind: TerminalKind,
    pub provider: Option<AgentProviderKind>,
    pub launcher: Option<String>,
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
}

struct LivePty {
    master: Mutex<File>,
    #[cfg(unix)]
    master_raw: std::os::unix::io::RawFd,
    child_pid: u32,
}

struct TerminalEntry {
    session: TerminalSession,
    ring: String,
    seq: u64,
    live: Option<Arc<LivePty>>,
}

impl TerminalEntry {
    fn push_output(&mut self, chunk: &str) -> u64 {
        self.seq = self.seq.saturating_add(1);
        self.ring.push_str(chunk);
        if self.ring.len() > RING_CAP_BYTES {
            let mut cut = self.ring.len() - RING_CAP_BYTES;
            while cut < self.ring.len() && !self.ring.is_char_boundary(cut) {
                cut += 1;
            }
            self.ring.drain(..cut);
        }
        self.session.updated_at = Utc::now();
        self.seq
    }
}

pub struct TerminalManager {
    inner: Arc<Mutex<HashMap<Uuid, TerminalEntry>>>,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn list(&self, workspace_id: Option<i64>) -> Vec<TerminalSession> {
        let map = self.inner.lock();
        let mut items: Vec<TerminalSession> = map
            .values()
            .filter(|e| workspace_id.is_none() || e.session.workspace_id == workspace_id)
            .map(|e| e.session.clone())
            .collect();
        items.sort_by(|a, b| {
            let a_run = a.status == TerminalStatus::Running;
            let b_run = b.status == TerminalStatus::Running;
            b_run
                .cmp(&a_run)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        items
    }

    pub fn running_count(&self) -> usize {
        self.inner
            .lock()
            .values()
            .filter(|e| e.session.status == TerminalStatus::Running)
            .count()
    }

    pub fn snapshot(&self, id: Uuid) -> Option<(TerminalSession, String, u64)> {
        let map = self.inner.lock();
        map.get(&id)
            .map(|e| (e.session.clone(), e.ring.clone(), e.seq))
    }

    pub fn spawn(
        &self,
        spec: SpawnTerminalSpec,
        on_output: TerminalOutputCb,
        on_update: TerminalUpdateCb,
        on_close: TerminalCloseCb,
    ) -> Result<TerminalSession> {
        let cols = spec.cols.clamp(20, 300);
        let rows = spec.rows.clamp(5, 120);
        ensure!(
            Path::new(&spec.workspace_path).is_dir(),
            "Workspace directory does not exist"
        );

        {
            let mut map = self.inner.lock();
            let running = map
                .values()
                .filter(|e| e.session.status == TerminalStatus::Running)
                .count();
            ensure!(
                running < MAX_RUNNING,
                "Maximum of {MAX_RUNNING} active terminals reached. Close one first."
            );
            prune_exited(&mut map);
        }

        let (master_write, reader_file, child, child_pid) = spawn_pty_process(
            &spec.program,
            &spec.args,
            &spec.workspace_path,
            &spec.env,
            cols,
            rows,
        )?;

        #[cfg(unix)]
        let master_raw = std::os::unix::io::AsRawFd::as_raw_fd(&master_write);

        let now = Utc::now();
        let id = Uuid::new_v4();
        let session = TerminalSession {
            id,
            title: spec.title,
            workspace_id: spec.workspace_id,
            workspace_path: spec.workspace_path,
            kind: spec.kind,
            provider: spec.provider,
            launcher: spec.launcher,
            status: TerminalStatus::Running,
            exit_code: None,
            cols,
            rows,
            created_at: now,
            updated_at: now,
        };

        let live = Arc::new(LivePty {
            master: Mutex::new(master_write),
            #[cfg(unix)]
            master_raw,
            child_pid,
        });

        self.inner.lock().insert(
            id,
            TerminalEntry {
                session: session.clone(),
                ring: String::new(),
                seq: 0,
                live: Some(Arc::clone(&live)),
            },
        );
        on_update(session.clone());

        let inner = Arc::clone(&self.inner);
        let kind = spec.kind;
        std::thread::Builder::new()
            .name(format!("ace-pty-{}", &id.to_string()[..6]))
            .spawn(move || {
                pump_pty_output(
                    id,
                    kind,
                    reader_file,
                    child,
                    inner,
                    on_output,
                    on_update,
                    on_close,
                );
            })
            .context("Failed to start terminal reader thread")?;

        Ok(session)
    }

    pub fn write_input(&self, id: Uuid, data: &str) -> Result<()> {
        ensure!(data.len() <= MAX_INPUT_BYTES, "Input chunk too large");
        let live = {
            let map = self.inner.lock();
            let entry = map.get(&id).ok_or_else(|| anyhow!("Terminal not found"))?;
            ensure!(
                entry.session.status == TerminalStatus::Running,
                "Terminal has exited"
            );
            entry
                .live
                .as_ref()
                .cloned()
                .ok_or_else(|| anyhow!("Terminal is closed"))?
        };
        let mut master = live.master.lock();
        master
            .write_all(data.as_bytes())
            .context("Failed to write to terminal")?;
        let _ = master.flush();
        Ok(())
    }

    pub fn resize(&self, id: Uuid, cols: u16, rows: u16) -> Result<TerminalSession> {
        let cols = cols.clamp(20, 300);
        let rows = rows.clamp(5, 120);
        let (live, session) = {
            let mut map = self.inner.lock();
            let entry = map
                .get_mut(&id)
                .ok_or_else(|| anyhow!("Terminal not found"))?;
            entry.session.cols = cols;
            entry.session.rows = rows;
            entry.session.updated_at = Utc::now();
            (entry.live.clone(), entry.session.clone())
        };
        if let Some(live) = live {
            apply_winsize(&live, cols, rows);
        }
        Ok(session)
    }

    pub fn close(&self, id: Uuid, remove: bool) -> Result<Option<TerminalSession>> {
        let (live, session) = {
            let mut map = self.inner.lock();
            let Some(entry) = map.get_mut(&id) else {
                return Ok(None);
            };
            let live = entry.live.take();
            let session = entry.session.clone();
            if remove {
                map.remove(&id);
            }
            (live, session)
        };

        if let Some(live) = live {
            terminate_process_group(live.child_pid);
            drop(live);
        }

        Ok(Some(session))
    }

    pub fn close_all(&self) {
        let pids: Vec<u32> = {
            let mut map = self.inner.lock();
            map.values_mut()
                .filter_map(|e| e.live.take().map(|l| l.child_pid))
                .collect()
        };
        for pid in pids {
            terminate_process_group(pid);
        }
    }
}

fn prune_exited(map: &mut HashMap<Uuid, TerminalEntry>) {
    while map.len() >= MAX_HISTORY {
        let oldest = map
            .values()
            .filter(|e| e.session.status == TerminalStatus::Exited)
            .min_by_key(|e| e.session.updated_at)
            .map(|e| e.session.id);
        let Some(id) = oldest else {
            break;
        };
        map.remove(&id);
    }
}

pub fn default_shell() -> (String, Vec<String>) {
    #[cfg(unix)]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty() && Path::new(s).exists())
            .or_else(|| {
                ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"]
                    .into_iter()
                    .find(|p| Path::new(p).exists())
                    .map(String::from)
            })
            .unwrap_or_else(|| "/bin/sh".into());
        let name = Path::new(&shell)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let args = if matches!(name, "bash" | "zsh" | "fish") {
            vec!["-l".into()]
        } else {
            vec![]
        };
        (shell, args)
    }
    #[cfg(not(unix))]
    {
        ("sh".into(), vec![])
    }
}

/// Host-defined, safe CLI re-authentication commands for each provider / custom launcher.
/// Keeps executable commands and private environment overrides strictly on the host.
pub fn build_reauth_command(
    provider: &AgentProviderKind,
    launcher: Option<&Launcher>,
) -> Result<(String, Vec<String>, BTreeMap<String, String>)> {
    let env = launcher.map(|l| l.env.clone()).unwrap_or_default();
    let custom_bin = launcher
        .and_then(|l| l.command.first())
        .filter(|s| !s.trim().is_empty())
        .cloned();
    let (shell, _) = default_shell();

    let (program, args) = match provider {
        AgentProviderKind::Codex => (
            custom_bin.unwrap_or_else(|| "codex".into()),
            vec!["login".into(), "--device-auth".into()],
        ),
        AgentProviderKind::ClaudeCode => (
            custom_bin.unwrap_or_else(|| "claude".into()),
            vec!["auth".into(), "login".into()],
        ),
        AgentProviderKind::OpenCode => (
            custom_bin.unwrap_or_else(|| "opencode".into()),
            vec!["auth".into(), "login".into()],
        ),
        AgentProviderKind::Copilot => (
            custom_bin.unwrap_or_else(|| "copilot".into()),
            vec!["login".into(), "--device-code".into()],
        ),
        AgentProviderKind::Grok => (
            custom_bin.unwrap_or_else(|| "grok".into()),
            vec!["login".into(), "--device-auth".into()],
        ),
        AgentProviderKind::Muse => (
            custom_bin.unwrap_or_else(|| "muse".into()),
            vec!["login".into()],
        ),
        AgentProviderKind::Hermes => (
            custom_bin.unwrap_or_else(|| "hermes".into()),
            vec!["setup".into()],
        ),
        AgentProviderKind::GeminiCli => (custom_bin.unwrap_or_else(|| "gemini".into()), vec![]),
        AgentProviderKind::Antigravity => (custom_bin.unwrap_or_else(|| "agy".into()), vec![]),
        AgentProviderKind::Pi => {
            let bin = custom_bin.unwrap_or_else(|| "pi".into());
            (
                shell,
                vec![
                    "-lc".into(),
                    "printf '\\033[1;36mPi Auth\\033[0m — run `pi auth login <provider>` (e.g. openai, anthropic) or `pi auth check`:\\n\\n'; \"$1\" auth --help; exec \"${SHELL:-/bin/sh}\"".into(),
                    "ace-reauth".into(),
                    bin,
                ],
            )
        }
        AgentProviderKind::Aider => (
            shell,
            vec![
                "-lc".into(),
                "printf '\\033[1;36mAider Auth\\033[0m — configure API keys in your shell environment or ~/.aider.conf.yml.\\n\\n'; exec \"${SHELL:-/bin/sh}\"".into(),
            ],
        ),
        AgentProviderKind::Custom => {
            let label = launcher
                .map(|l| l.label.as_str())
                .unwrap_or("Custom provider");
            let bin = custom_bin.ok_or_else(|| anyhow!("Custom provider has no command"))?;
            (
                shell,
                vec![
                    "-lc".into(),
                    "printf '\\033[1;36m%s\\033[0m — interactive shell with provider environment loaded (binary: %s).\\n\\n' \"$1\" \"$2\"; exec \"${SHELL:-/bin/sh}\"".into(),
                    "ace-reauth".into(),
                    label.into(),
                    bin,
                ],
            )
        }
        AgentProviderKind::Conductor | AgentProviderKind::Shell => {
            bail!("This provider does not require CLI authentication");
        }
    };

    Ok((program, args, env))
}

#[cfg(unix)]
fn spawn_pty_process(
    program: &str,
    args: &[String],
    cwd: &str,
    env: &BTreeMap<String, String>,
    cols: u16,
    rows: u16,
) -> Result<(File, File, std::process::Child, u32)> {
    use std::ffi::CStr;
    use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master_fd < 0 {
        return Err(std::io::Error::last_os_error()).context("posix_openpt failed");
    }
    let master_owned = unsafe { OwnedFd::from_raw_fd(master_fd) };

    if unsafe { libc::grantpt(master_owned.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("grantpt failed");
    }
    if unsafe { libc::unlockpt(master_owned.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("unlockpt failed");
    }

    let slave_name = {
        let mut buf = [0u8; 256];
        #[cfg(target_os = "linux")]
        {
            if unsafe {
                libc::ptsname_r(
                    master_owned.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_char>(),
                    buf.len(),
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error()).context("ptsname_r failed");
            }
            CStr::from_bytes_until_nul(&buf)
                .context("Invalid ptsname")?
                .to_owned()
        }
        #[cfg(not(target_os = "linux"))]
        {
            let ptr = unsafe { libc::ptsname(master_owned.as_raw_fd()) };
            if ptr.is_null() {
                return Err(std::io::Error::last_os_error()).context("ptsname failed");
            }
            unsafe { CStr::from_ptr(ptr) }.to_owned()
        }
    };

    let slave_fd = unsafe {
        libc::open(
            slave_name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave_fd < 0 {
        return Err(std::io::Error::last_os_error()).context("Failed to open PTY slave");
    }
    let slave_owned = unsafe { OwnedFd::from_raw_fd(slave_fd) };

    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(master_owned.as_raw_fd(), libc::TIOCSWINSZ, &ws);
    }

    let reader_fd = unsafe { libc::fcntl(master_owned.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if reader_fd < 0 {
        return Err(std::io::Error::last_os_error()).context("Failed to duplicate PTY master");
    }
    let reader_file = unsafe { File::from_raw_fd(reader_fd) };

    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("COLUMNS", cols.to_string())
        .env("LINES", rows.to_string())
        .env_remove("NO_COLOR");
    for (k, v) in env {
        cmd.env(k, v);
    }

    let slave_raw = slave_owned.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let _ = libc::ioctl(slave_raw, libc::TIOCSCTTY as _, 0);
            for target in [0, 1, 2] {
                if libc::dup2(slave_raw, target) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if slave_raw > 2 {
                libc::close(slave_raw);
            }
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .with_context(|| format!("Failed to start '{program}'"))?;
    let child_pid = child.id();
    drop(slave_owned);

    let master_write = File::from(master_owned);
    Ok((master_write, reader_file, child, child_pid))
}

#[cfg(not(unix))]
fn spawn_pty_process(
    _program: &str,
    _args: &[String],
    _cwd: &str,
    _env: &BTreeMap<String, String>,
    _cols: u16,
    _rows: u16,
) -> Result<(File, File, std::process::Child, u32)> {
    bail!("Interactive PTY terminals are only supported on Unix hosts")
}

#[cfg(unix)]
fn apply_winsize(live: &LivePty, cols: u16, rows: u16) {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(live.master_raw, libc::TIOCSWINSZ, &ws);
        libc::kill(-(live.child_pid as libc::pid_t), libc::SIGWINCH);
    }
}

#[cfg(not(unix))]
fn apply_winsize(_live: &LivePty, _cols: u16, _rows: u16) {}

#[cfg(unix)]
fn terminate_process_group(pid: u32) {
    let pgid = -(pid as libc::pid_t);
    unsafe {
        libc::kill(pgid, libc::SIGHUP);
        libc::kill(pgid, libc::SIGTERM);
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    });
}

#[cfg(not(unix))]
fn terminate_process_group(_pid: u32) {}

fn decode_utf8_stream(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                out.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if valid_up_to > 0 {
                    out.push_str(std::str::from_utf8(&pending[..valid_up_to]).unwrap_or_default());
                }
                match err.error_len() {
                    Some(invalid_len) => {
                        out.push('\u{FFFD}');
                        pending.drain(..valid_up_to + invalid_len);
                    }
                    None => {
                        pending.drain(..valid_up_to);
                        break;
                    }
                }
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn pump_pty_output(
    id: Uuid,
    kind: TerminalKind,
    mut reader: File,
    mut child: std::process::Child,
    inner: Arc<Mutex<HashMap<Uuid, TerminalEntry>>>,
    on_output: TerminalOutputCb,
    on_update: TerminalUpdateCb,
    on_close: TerminalCloseCb,
) {
    let mut buf = [0u8; 4096];
    let mut pending_utf8 = Vec::with_capacity(8);

    let emit = |data: String| {
        if data.is_empty() {
            return;
        }
        let seq = {
            let mut map = inner.lock();
            map.get_mut(&id).map(|e| e.push_output(&data))
        };
        if let Some(seq) = seq {
            on_output(id, seq, data);
        }
    };

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let text = decode_utf8_stream(&mut pending_utf8, &buf[..n]);
                emit(text);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    if !pending_utf8.is_empty() {
        emit(String::from_utf8_lossy(&pending_utf8).into_owned());
    }
    drop(reader);

    let exit_code = child.wait().ok().and_then(|s| s.code());
    let updated = {
        let mut map = inner.lock();
        if let Some(entry) = map.get_mut(&id) {
            entry.session.status = TerminalStatus::Exited;
            entry.session.exit_code = exit_code;
            entry.session.updated_at = Utc::now();
            entry.live = None;
            Some(entry.session.clone())
        } else {
            None
        }
    };
    if let Some(session) = updated {
        on_update(session);
    }
    on_close(id, exit_code, kind);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    #[test]
    fn pty_shell_executes_input_resizes_and_exits_cleanly() {
        let mgr = TerminalManager::new();
        let output = Arc::new(Mutex::new(String::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let out_clone = Arc::clone(&output);
        let closed_clone = Arc::clone(&closed);

        let dir = std::env::temp_dir().display().to_string();
        let session = mgr
            .spawn(
                SpawnTerminalSpec {
                    title: "Test shell".into(),
                    workspace_id: Some(1),
                    workspace_path: dir,
                    kind: TerminalKind::Shell,
                    provider: None,
                    launcher: None,
                    program: "/bin/sh".into(),
                    args: vec![],
                    env: BTreeMap::new(),
                    cols: 80,
                    rows: 24,
                },
                Arc::new(move |_id, _seq, data| out_clone.lock().push_str(&data)),
                Arc::new(|_| {}),
                Arc::new(move |_id, _code, _kind| closed_clone.store(true, Ordering::SeqCst)),
            )
            .expect("spawn pty");

        assert_eq!(mgr.running_count(), 1);
        mgr.resize(session.id, 100, 32).expect("resize pty");
        mgr.write_input(session.id, "echo ace-pty-ok && exit 0\n")
            .expect("write input");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !closed.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }

        assert!(closed.load(Ordering::SeqCst), "PTY should exit cleanly");
        let captured = output.lock().clone();
        assert!(
            captured.contains("ace-pty-ok"),
            "Expected PTY output to contain marker, got: {captured:?}"
        );
        let (snap, ring, seq) = mgr.snapshot(session.id).expect("snapshot");
        assert_eq!(snap.status, TerminalStatus::Exited);
        assert_eq!(snap.exit_code, Some(0));
        assert!(ring.contains("ace-pty-ok"));
        assert!(seq >= 1);
    }

    #[test]
    fn utf8_stream_decoder_preserves_split_multibyte_chars() {
        let mut pending = Vec::new();
        let bytes = "✓🚀".as_bytes();
        let part1 = decode_utf8_stream(&mut pending, &bytes[..2]);
        let part2 = decode_utf8_stream(&mut pending, &bytes[2..]);
        assert_eq!(part1 + &part2, "✓🚀");
        assert!(pending.is_empty());
    }

    #[test]
    fn reauth_commands_resolve_for_builtin_providers() {
        let (prog, args, _) = build_reauth_command(&AgentProviderKind::Codex, None).unwrap();
        assert_eq!(prog, "codex");
        assert_eq!(args, vec!["login", "--device-auth"]);

        let (prog, args, _) = build_reauth_command(&AgentProviderKind::ClaudeCode, None).unwrap();
        assert_eq!(prog, "claude");
        assert_eq!(args, vec!["auth", "login"]);

        let (prog, args, _) = build_reauth_command(&AgentProviderKind::Copilot, None).unwrap();
        assert_eq!(prog, "copilot");
        assert_eq!(args, vec!["login", "--device-code"]);

        assert!(build_reauth_command(&AgentProviderKind::Shell, None).is_err());
    }

    #[test]
    fn close_with_remove_deletes_running_and_exited_sessions_permanently() {
        let mgr = TerminalManager::new();
        let dir = std::env::temp_dir().display().to_string();

        // 1. Closing a running terminal with remove=true removes it immediately and never resurrects it on exit.
        let closed_running = Arc::new(AtomicBool::new(false));
        let updates_after_remove = Arc::new(AtomicBool::new(false));
        let closed_running_cb = Arc::clone(&closed_running);
        let updates_cb = Arc::clone(&updates_after_remove);
        let removed_flag = Arc::new(AtomicBool::new(false));
        let removed_flag_cb = Arc::clone(&removed_flag);

        let running = mgr
            .spawn(
                SpawnTerminalSpec {
                    title: "Running shell".into(),
                    workspace_id: Some(1),
                    workspace_path: dir.clone(),
                    kind: TerminalKind::Shell,
                    provider: None,
                    launcher: None,
                    program: "/bin/sh".into(),
                    args: vec![],
                    env: BTreeMap::new(),
                    cols: 80,
                    rows: 24,
                },
                Arc::new(|_, _, _| {}),
                Arc::new(move |_| {
                    if removed_flag_cb.load(Ordering::SeqCst) {
                        updates_cb.store(true, Ordering::SeqCst);
                    }
                }),
                Arc::new(move |_, _, _| closed_running_cb.store(true, Ordering::SeqCst)),
            )
            .expect("spawn running pty");

        assert_eq!(mgr.running_count(), 1);
        removed_flag.store(true, Ordering::SeqCst);
        let closed = mgr
            .close(running.id, true)
            .expect("close remove")
            .expect("existed");
        assert_eq!(closed.id, running.id);
        assert_eq!(mgr.running_count(), 0);
        assert!(mgr.list(None).is_empty());
        assert!(mgr.snapshot(running.id).is_none());

        let deadline = Instant::now() + Duration::from_secs(5);
        while !closed_running.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            closed_running.load(Ordering::SeqCst),
            "killed PTY should reap cleanly"
        );
        assert!(
            mgr.list(None).is_empty(),
            "removed PTY must stay removed after exit"
        );
        assert!(
            !updates_after_remove.load(Ordering::SeqCst),
            "removed PTY must not emit TerminalUpdated on exit"
        );

        // 2. Closing with remove=false keeps the exited entry until close(id, true) removes it.
        let closed_exited = Arc::new(AtomicBool::new(false));
        let closed_exited_cb = Arc::clone(&closed_exited);
        let short = mgr
            .spawn(
                SpawnTerminalSpec {
                    title: "Short shell".into(),
                    workspace_id: Some(1),
                    workspace_path: dir,
                    kind: TerminalKind::Shell,
                    provider: None,
                    launcher: None,
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "exit 0".into()],
                    env: BTreeMap::new(),
                    cols: 80,
                    rows: 24,
                },
                Arc::new(|_, _, _| {}),
                Arc::new(|_| {}),
                Arc::new(move |_, _, _| closed_exited_cb.store(true, Ordering::SeqCst)),
            )
            .expect("spawn short pty");

        let deadline = Instant::now() + Duration::from_secs(5);
        while !closed_exited.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(closed_exited.load(Ordering::SeqCst));
        assert_eq!(mgr.list(None).len(), 1);
        assert!(mgr.close(short.id, false).unwrap().is_some());
        assert_eq!(
            mgr.list(None).len(),
            1,
            "explicit remove=false retains exited entry"
        );
        assert!(mgr.close(short.id, true).unwrap().is_some());
        assert!(
            mgr.list(None).is_empty(),
            "remove=true deletes already-exited entry"
        );
        assert!(mgr.close(short.id, true).unwrap().is_none());
    }
}
