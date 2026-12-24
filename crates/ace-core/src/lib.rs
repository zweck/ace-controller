pub mod auth;
pub mod hardware;
pub mod memory;
pub mod ring;
mod storage;
pub mod store;

use std::path::PathBuf;
#[cfg(unix)]
pub use storage::check_storage;
#[cfg(target_os = "linux")]
pub use storage::check_upgrade;
pub use storage::{ensure_data_dir, lock_data_dir};

/// Returns the ACE data directory (`$ACE_HOME` or `~/.ace`).
pub fn ace_home() -> PathBuf {
    if let Ok(home) = std::env::var("ACE_HOME") {
        return PathBuf::from(home);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ace")
}
