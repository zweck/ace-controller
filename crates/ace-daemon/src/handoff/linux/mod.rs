//! Linux Native Screen Handoff backend dispatcher.
//!
//! Prefers direct wlroots Wayland protocols (`zwlr_screencopy_manager_v1`,
//! `zwlr_virtual_pointer_manager_v1`, `zwp_virtual_keyboard_manager_v1`) on
//! Hyprland/Sway/wlroots compositors, with a native dynamic X11 (`XGetImage` +
//! `XTest`) fallback and clear preflight diagnostics on portal-only or headless
//! Linux sessions. Zero compile-time C display library dependencies.

mod wayland;
mod x11;

use super::{HandoffBackend, PreflightReport};
use anyhow::Result;
use std::sync::Arc;

pub(super) fn preflight() -> PreflightReport {
    let has_wayland = wayland::socket_path().is_some();
    let has_x11 = std::env::var("DISPLAY")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());

    if has_wayland {
        let wl = wayland::preflight();
        if wl.available {
            return wl;
        }
        // Never fall back to XWayland (`DISPLAY`) when a Wayland session is
        // present: XWayland cannot capture native Wayland windows, and if the
        // compositor is locked or paused, `XOpenDisplay` blocks indefinitely
        // without a timeout.
        let desktop = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_ascii_lowercase();
        if (desktop.contains("gnome") || desktop.contains("kde"))
            && wl.message.contains("missing required protocols")
        {
            let mut guidance = wl.guidance;
            guidance.push(
                "On GNOME or KDE Wayland, native wlroots protocols are not exposed by the compositor; use an X11 session or wait for Phase 2 portal/browser handoff."
                    .to_string(),
            );
            return PreflightReport {
                platform: "linux".to_string(),
                backend: "portal-wayland".to_string(),
                available: false,
                permissions_ok: false,
                screen_recording: None,
                accessibility: None,
                displays: wl.displays,
                message: wl.message,
                guidance,
            };
        }
        return wl;
    }

    if has_x11 {
        return x11::preflight();
    }

    PreflightReport {
        platform: "linux".to_string(),
        backend: "headless".to_string(),
        available: false,
        permissions_ok: false,
        screen_recording: None,
        accessibility: None,
        displays: Vec::new(),
        message: "No active Wayland (WAYLAND_DISPLAY) or X11 (DISPLAY) desktop session was found for the ACE daemon."
            .to_string(),
        guidance: vec![
            "Run ACE inside your graphical user session (systemd --user inherits WAYLAND_DISPLAY / DISPLAY after desktop login)."
                .to_string(),
        ],
    }
}

pub(super) fn open(preferred_display: Option<&str>) -> Result<Arc<dyn HandoffBackend>> {
    if wayland::socket_path().is_some() {
        return Ok(Arc::new(wayland::WaylandBackend::open(preferred_display)?));
    }
    if std::env::var("DISPLAY")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return Ok(Arc::new(x11::X11Backend::open(preferred_display)?));
    }
    anyhow::bail!("No active Wayland or X11 display session found on this Linux host.")
}
