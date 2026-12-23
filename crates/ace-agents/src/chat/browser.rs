//! Linux-only practice handoffs. A provider and its browser live in separate
//! sandboxes. Never fall back to a normal launch if isolation is unavailable.
use super::{Launcher, Session, permissions::Source};
use anyhow::{Context, Result, ensure};
use std::{os::unix::net::UnixStream, path::Path, process::Stdio};
use tokio::process::Command;
use uuid::Uuid;

pub struct Task {
    pub chat: Uuid,
    pub task: Uuid,
    pub message: i64,
    pub stream: tokio::net::UnixStream,
}

/// No host home, workspace, display, D-Bus, /run, network or host process
/// tree. The private filesystem, including /tmp, dies with the PID namespace.
pub fn sandbox() -> Command {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.env_clear().current_dir("/").args([
        "--unshare-all",
        "--unshare-user",
        "--new-session",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
        "--ro-bind",
        "/bin",
        "/bin",
        "--ro-bind",
        "/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/tmp/home",
        "--chdir",
        "/tmp/home",
        "--setenv",
        "HOME",
        "/tmp/home",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
    ]);
    cmd
}

pub(super) fn launch(session: &Session, launcher: &Launcher, prompt: &str) -> Result<Command> {
    let Source::Chat {
        chat_id,
        task_id: Some(task),
        message_id,
        ..
    } = session.source
    else {
        anyhow::bail!("Browser Handoff requires a delegated task");
    };
    let broker = session
        .permissions
        .browser
        .get()
        .context("Browser Handoff requires an authorized local viewer")?;
    let worker = Path::new(&launcher.command[0]);
    ensure!(
        worker.is_absolute() && worker.is_file(),
        "Invalid practice worker"
    );
    let (host, agent) = UnixStream::pair()?;
    host.set_nonblocking(true)?;
    broker
        .try_send(Task {
            chat: chat_id,
            task,
            message: message_id,
            stream: tokio::net::UnixStream::from_std(host)?,
        })
        .map_err(|_| anyhow::anyhow!("Browser Handoff unavailable"))?;

    // Only this child gets the other end of the anonymous full-duplex
    // socket. No bearer value in argv, environment, logs, or the workspace.
    let mut cmd = sandbox();
    cmd.args(["--disable-userns", "--assert-userns-disabled", "--ro-bind"])
        .arg(std::env::current_exe()?)
        .arg("/run/ace")
        .arg("--ro-bind")
        .arg(worker)
        .arg("/run/worker")
        .args([
            "--setenv",
            "ACE_CLI",
            "/run/ace",
            "--setenv",
            "ACE_BROWSER_CHANNEL",
            "stdin",
        ])
        .args(["--setenv", "ACE_CONTEXT_ID"])
        .arg(chat_id.to_string())
        .args(["--setenv", "ACE_TASK_ID"])
        .arg(task.to_string())
        .args(["--", "/run/worker"])
        .arg(prompt)
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(agent)));
    Ok(cmd)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::chat::command;

    #[test]
    fn practice_launcher_cannot_fall_back_to_an_unrestricted_worker() {
        let worker: Launcher = serde_json::from_str(
            r#"{"provider":"custom","label":"Fixture","command":["/run/practice"],"browser_sandbox":true}"#
        ).unwrap();
        worker.validate("fixture").unwrap();
        let target = serde_json::from_str(r#"{"provider":"custom","launcher":"fixture"}"#).unwrap();
        crate::chat::validate_selection(&target, Some(&worker)).unwrap();
        assert!(command(&target, "test", Some(&worker)).is_err());
        let mut unsafe_worker = worker.clone();
        unsafe_worker.env.insert("HOME".into(), "/tmp".into());
        assert!(unsafe_worker.validate("fixture").is_err());
        let mut unsafe_worker = worker;
        unsafe_worker.command = vec!["worker".into()];
        assert!(unsafe_worker.validate("fixture").is_err());
    }
}
