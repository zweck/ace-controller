pub mod auth;
pub mod hardware;
pub mod memory;
pub mod ring;
pub mod store;

use std::path::PathBuf;

/// Returns the ACE data directory (`$ACE_HOME` or `~/.ace`).
pub fn ace_home() -> PathBuf {
    if let Ok(home) = std::env::var("ACE_HOME") {
        return PathBuf::from(home);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ace")
}
