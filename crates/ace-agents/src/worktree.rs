use ace_core::ace_home;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct WorktreeHandle {
    pub path: PathBuf,
    pub branch: String,
    pub isolated: bool,
}

/// Creates an isolated git worktree under `~/.ace/worktrees/<repo>/<short-id>`
/// so parallel agents and perpetual loops never clobber the user's checkout.
pub fn create_isolated_worktree(
    workspace_path: &str,
    slug: &str,
    session_id: Uuid,
) -> Result<WorktreeHandle> {
    let ws = Path::new(workspace_path);
    let is_git = Command::new("git")
        .args(["-C", workspace_path, "rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !is_git {
        return Ok(WorktreeHandle {
            path: ws.to_path_buf(),
            branch: "local".into(),
            isolated: false,
        });
    }

    // Check if repo has at least one commit (HEAD exists)
    let has_head = Command::new("git")
        .args(["-C", workspace_path, "rev-parse", "--verify", "HEAD"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !has_head {
        return Ok(WorktreeHandle {
            path: ws.to_path_buf(),
            branch: "unborn".into(),
            isolated: false,
        });
    }

    let repo_name = ws
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workspace");
    let short = &session_id.to_string()[..8];
    let safe_slug: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    let branch = format!("ace/{}-{}", safe_slug.trim_matches('-'), short);
    let wt_dir = ace_home().join("worktrees").join(repo_name).join(short);

    if let Some(parent) = wt_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let status = Command::new("git")
        .args([
            "-C",
            workspace_path,
            "worktree",
            "add",
            "-b",
            &branch,
            wt_dir.to_string_lossy().as_ref(),
        ])
        .output()?;

    if status.status.success() {
        Ok(WorktreeHandle {
            path: wt_dir,
            branch,
            isolated: true,
        })
    } else {
        Ok(WorktreeHandle {
            path: ws.to_path_buf(),
            branch: "main".into(),
            isolated: false,
        })
    }
}

/// Returns a concise `git diff --stat` summary for voice narration or mobile review.
pub fn diff_stat(path: &str) -> String {
    Command::new("git")
        .args(["-C", path, "diff", "--stat"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}
