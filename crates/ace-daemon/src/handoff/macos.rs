//! macOS 13+ Native Screen Handoff backend communicating with the bundled
//! `AceScreenHandoff` Swift helper (`ScreenCaptureKit` + `CGEvent`) over private
//! stdin/stdout JSON-lines. Zero open ports; killed automatically on drop.

use super::{
    CapturedFrame, DisplayInfo, FrameRequest, HandoffBackend, InputEvent, MouseButton,
    PreflightReport,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
};

fn helper_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ACE_MACOS_HANDOFF_HELPER") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let sibling = exe.parent()?.join("AceScreenHandoff");
    if sibling.is_file() {
        return Some(sibling);
    }
    None
}

#[derive(Deserialize)]
struct HelperPreflight {
    screen_recording: bool,
    accessibility: bool,
    displays: Vec<DisplayInfo>,
}

pub(super) fn preflight() -> PreflightReport {
    let Some(path) = helper_path() else {
        return PreflightReport {
            platform: "macos".to_string(),
            backend: "screencapturekit".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: None,
            accessibility: None,
            displays: Vec::new(),
            message: "Bundled AceScreenHandoff helper was not found next to ACE.".to_string(),
            guidance: vec![
                "Install or launch ACE from ACE.app (built with deploy/macos/build.sh) so AceScreenHandoff is bundled alongside ace."
                    .to_string(),
            ],
        };
    };

    let output = Command::new(&path)
        .arg("--preflight")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output();

    let Ok(out) = output else {
        return PreflightReport {
            platform: "macos".to_string(),
            backend: "screencapturekit".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: None,
            accessibility: None,
            displays: Vec::new(),
            message: "Could not execute AceScreenHandoff helper.".to_string(),
            guidance: vec!["Check ACE.app permissions and macOS Gatekeeper status.".to_string()],
        };
    };

    if !out.status.success() {
        return PreflightReport {
            platform: "macos".to_string(),
            backend: "screencapturekit".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: None,
            accessibility: None,
            displays: Vec::new(),
            message: format!(
                "AceScreenHandoff preflight exited with status {}.",
                out.status
            ),
            guidance: vec!["Verify ACE is running on macOS 13 or newer.".to_string()],
        };
    }

    let Ok(report) = serde_json::from_slice::<HelperPreflight>(&out.stdout) else {
        return PreflightReport {
            platform: "macos".to_string(),
            backend: "screencapturekit".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: None,
            accessibility: None,
            displays: Vec::new(),
            message: "Invalid response from AceScreenHandoff preflight.".to_string(),
            guidance: Vec::new(),
        };
    };

    let permissions_ok = report.screen_recording && report.accessibility;
    let mut guidance = Vec::new();
    if !report.screen_recording {
        guidance.push(
            "Grant Screen Recording: System Settings → Privacy & Security → Screen & System Audio Recording → enable ACE, then restart ACE."
                .to_string(),
        );
    }
    if !report.accessibility {
        guidance.push(
            "Grant Accessibility (for mouse and keyboard input): System Settings → Privacy & Security → Accessibility → enable ACE."
                .to_string(),
        );
    }
    if !permissions_ok {
        guidance.push(
            "Note: ad-hoc signed ACE.app builds reset macOS TCC grants after rebuild unless signed with a stable Developer ID identity."
                .to_string(),
        );
    }
    let message = if permissions_ok && !report.displays.is_empty() {
        "Native macOS ScreenCaptureKit + CGEvent handoff ready.".to_string()
    } else if !permissions_ok {
        "Grant macOS Screen Recording and Accessibility permissions for ACE to use Screen Handoff."
            .to_string()
    } else {
        "No active macOS displays detected.".to_string()
    };

    PreflightReport {
        platform: "macos".to_string(),
        backend: "screencapturekit".to_string(),
        available: !report.displays.is_empty(),
        permissions_ok,
        screen_recording: Some(report.screen_recording),
        accessibility: Some(report.accessibility),
        displays: report.displays,
        message,
        guidance,
    }
}

struct HelperProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    active_display: Option<String>,
    cached_displays: Vec<DisplayInfo>,
}

impl HelperProcess {
    fn send_and_read(&mut self, request: &Value) -> Result<Value> {
        let mut line = serde_json::to_string(request)?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .context("Failed writing to AceScreenHandoff")?;
        self.stdin.flush()?;
        let mut response = String::new();
        let n = self
            .stdout
            .read_line(&mut response)
            .context("Failed reading from AceScreenHandoff")?;
        ensure!(n > 0, "AceScreenHandoff helper exited unexpectedly");
        let parsed: Value = serde_json::from_str(response.trim())?;
        if parsed["ok"] != Value::Bool(true) {
            let err_msg = parsed["error"]
                .as_str()
                .unwrap_or("macOS helper returned an error");
            bail!("{err_msg}");
        }
        Ok(parsed)
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        let _ = self.stdin.write_all(b"{\"cmd\":\"shutdown\"}\n");
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) struct MacOsBackend {
    helper: Mutex<HelperProcess>,
}

pub(super) fn open(preferred_display: Option<&str>) -> Result<Arc<dyn HandoffBackend>> {
    let path = helper_path().ok_or_else(|| {
        anyhow!("Bundled AceScreenHandoff helper not found next to ace executable.")
    })?;
    let mut child = Command::new(&path)
        .arg("--serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to spawn {}", path.display()))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("Missing helper stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Missing helper stdout"))?;
    let mut proc = HelperProcess {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        active_display: preferred_display.map(ToOwned::to_owned),
        cached_displays: Vec::new(),
    };
    let reply = proc.send_and_read(&json!({"cmd": "displays"}))?;
    let displays: Vec<DisplayInfo> =
        serde_json::from_value(reply["displays"].clone()).unwrap_or_default();
    ensure!(!displays.is_empty(), "No active macOS displays detected");
    proc.cached_displays = displays;
    Ok(Arc::new(MacOsBackend {
        helper: Mutex::new(proc),
    }))
}

impl HandoffBackend for MacOsBackend {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.helper.lock().cached_displays.clone()
    }

    fn capture(&self, req: &FrameRequest) -> Result<CapturedFrame> {
        let mut proc = self.helper.lock();
        if let Some(d) = &req.display_id {
            proc.active_display = Some(d.clone());
        }
        let (max_w, max_h, quality, max_bytes) = if req.low_data {
            (720, 720, 46, 96 * 1024)
        } else {
            (1280, 1280, 68, 256 * 1024)
        };
        let request = json!({
            "cmd": "capture",
            "display": proc.active_display,
            "max_width": max_w,
            "max_height": max_h,
            "quality": quality,
            "max_bytes": max_bytes,
        });
        let reply = proc.send_and_read(&request)?;
        let b64 = reply["jpeg_base64"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing JPEG payload from macOS helper"))?;
        let jpeg = STANDARD.decode(b64)?;
        let displays: Vec<DisplayInfo> = serde_json::from_value(reply["displays"].clone())
            .unwrap_or_else(|_| proc.cached_displays.clone());
        proc.cached_displays = displays.clone();
        Ok(CapturedFrame {
            jpeg,
            width: reply["width"].as_u64().unwrap_or(1) as u32,
            height: reply["height"].as_u64().unwrap_or(1) as u32,
            source_width: reply["source_width"].as_u64().unwrap_or(1) as u32,
            source_height: reply["source_height"].as_u64().unwrap_or(1) as u32,
            display_id: reply["display"].as_str().unwrap_or_default().to_string(),
            displays,
            hash: reply["hash"].as_u64().unwrap_or(0),
        })
    }

    fn send_input(&self, event: InputEvent) -> Result<()> {
        let mut proc = self.helper.lock();
        let ev_json = match event {
            InputEvent::PointerMove { x, y } => json!({"type": "pointer_move", "x": x, "y": y}),
            InputEvent::PointerDown { x, y, button } => {
                json!({"type": "pointer_down", "x": x, "y": y, "button": btn_str(button)})
            }
            InputEvent::PointerUp { x, y, button } => {
                json!({"type": "pointer_up", "x": x, "y": y, "button": btn_str(button)})
            }
            InputEvent::Click {
                x,
                y,
                button,
                double,
            } => {
                json!({"type": "click", "x": x, "y": y, "button": btn_str(button), "double": double})
            }
            InputEvent::Scroll { x, y, dx, dy } => {
                json!({"type": "scroll", "x": x, "y": y, "dx": dx, "dy": dy})
            }
            InputEvent::Text { text } => json!({"type": "text", "text": text}),
            InputEvent::Key {
                key,
                ctrl,
                alt,
                meta,
                shift,
            } => json!({
                "type": "key",
                "key": key,
                "ctrl": ctrl,
                "alt": alt,
                "meta": meta,
                "shift": shift,
            }),
        };
        let request = json!({
            "cmd": "input",
            "display": proc.active_display,
            "event": ev_json,
        });
        proc.send_and_read(&request)?;
        Ok(())
    }

    fn shutdown(&self) {
        let mut proc = self.helper.lock();
        let _ = proc.send_and_read(&json!({"cmd": "shutdown"}));
    }
}

fn btn_str(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}
