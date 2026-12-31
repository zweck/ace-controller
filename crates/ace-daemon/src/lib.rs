mod catalog;
mod chats;
pub(crate) mod handoff;
mod internet;
mod link;
mod loop_configs;
mod media;
mod pairing;
mod peer;
#[cfg(all(feature = "practice", target_os = "linux"))]
pub mod practice;
mod pwa;
mod resources;
pub mod server;
pub mod state;
pub mod static_ui;
mod terminals;
mod uploads;

pub use link::serve_web;
pub use pwa::PwaOptions;
pub use server::{DaemonOptions, run_daemon};
