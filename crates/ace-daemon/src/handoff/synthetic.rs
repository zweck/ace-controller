//! Deterministic pure-Rust synthetic display backend used strictly for tests
//! (`ACE_HANDOFF_TEST_BACKEND=synthetic`). Renders real JPEG frames showing
//! pointer position, clicks, scroll state, and active display without exposing
//! typed text or credentials back to any agent.

use super::{
    CapturedFrame, DisplayInfo, FrameRequest, HandoffBackend, InputEvent, PreflightReport, jpeg,
};
use anyhow::Result;
use parking_lot::Mutex;

struct SyntheticState {
    active_display: String,
    pointer_x: f32,
    pointer_y: f32,
    clicks: u32,
    scroll_y: i32,
    key_events: u32,
    text_chars: u32,
    last_key: String,
    dirty: bool,
}

pub(super) struct SyntheticBackend {
    displays: Vec<DisplayInfo>,
    state: Mutex<SyntheticState>,
}

impl SyntheticBackend {
    pub(super) fn preflight() -> PreflightReport {
        PreflightReport {
            platform: std::env::consts::OS.to_string(),
            backend: "synthetic".to_string(),
            available: true,
            permissions_ok: true,
            screen_recording: Some(true),
            accessibility: Some(true),
            displays: Self::default_displays(),
            message: "Synthetic test display backend active.".to_string(),
            guidance: Vec::new(),
        }
    }

    pub(super) fn open(initial_display: Option<&str>) -> Self {
        let displays = Self::default_displays();
        let active = initial_display
            .filter(|id| displays.iter().any(|d| d.id == *id))
            .unwrap_or(&displays[0].id)
            .to_string();
        Self {
            displays,
            state: Mutex::new(SyntheticState {
                active_display: active,
                pointer_x: 0.5,
                pointer_y: 0.5,
                clicks: 0,
                scroll_y: 0,
                key_events: 0,
                text_chars: 0,
                last_key: String::new(),
                dirty: true,
            }),
        }
    }

    fn default_displays() -> Vec<DisplayInfo> {
        vec![
            DisplayInfo {
                id: "display-1".into(),
                name: "Primary Synthetic (1280x720)".into(),
                width: 1280,
                height: 720,
                primary: true,
            },
            DisplayInfo {
                id: "display-2".into(),
                name: "Secondary Synthetic (960x600)".into(),
                width: 960,
                height: 600,
                primary: false,
            },
        ]
    }
}

impl HandoffBackend for SyntheticBackend {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.displays.clone()
    }

    fn capture(&self, req: &FrameRequest) -> Result<CapturedFrame> {
        let mut st = self.state.lock();
        if let Some(wanted) = req.display_id.as_deref()
            && self.displays.iter().any(|d| d.id == wanted)
            && st.active_display != wanted
        {
            st.active_display = wanted.to_string();
            st.dirty = true;
        }
        let disp = self
            .displays
            .iter()
            .find(|d| d.id == st.active_display)
            .unwrap_or(&self.displays[0])
            .clone();
        let out_w = if req.low_data { 480 } else { 640 };
        let out_h = ((out_w as u64 * disp.height as u64) / disp.width.max(1) as u64).max(1) as u32;
        let mut rgb = vec![0u8; (out_w as usize) * (out_h as usize) * 3];

        // Distinct background tint per display so switching displays is visually obvious.
        let is_second = disp.id == "display-2";
        let bg_r: u8 = if is_second { 26 } else { 18 };
        let bg_g: u8 = if is_second { 40 } else { 28 };
        let bg_b: u8 = if is_second { 64 } else { 44 };
        for y in 0..out_h {
            for x in 0..out_w {
                let off = ((y * out_w + x) * 3) as usize;
                let grad = ((y * 28) / out_h.max(1)) as u8;
                rgb[off] = bg_r.saturating_add(grad);
                rgb[off + 1] = bg_g.saturating_add(grad);
                rgb[off + 2] = bg_b.saturating_add(grad);
            }
        }

        // Draw a simulated "Sign in" window card shifted slightly by scroll_y.
        let shift = (st.scroll_y / 12).clamp(-40, 40);
        let card_x0 = (out_w / 4) as i32;
        let card_x1 = (out_w * 3 / 4) as i32;
        let card_y0 = (out_h / 5) as i32 + shift;
        let card_y1 = (out_h * 4 / 5) as i32 + shift;
        fill_rect(
            &mut rgb,
            out_w,
            out_h,
            card_x0,
            card_y0,
            card_x1,
            card_y1,
            (242, 245, 250),
        );

        // Activity indicator bar reflecting click / key counts (never raw secret text).
        let activity_w = ((st.clicks + st.key_events + st.text_chars).min(24) * 10) as i32;
        fill_rect(
            &mut rgb,
            out_w,
            out_h,
            card_x0 + 20,
            card_y0 + 24,
            card_x0 + 20 + activity_w.max(16),
            card_y0 + 44,
            if st.clicks > 0 {
                (44, 176, 108)
            } else {
                (64, 130, 236)
            },
        );

        // Draw cursor reticle at current normalized pointer position.
        let cx = (st.pointer_x.clamp(0.0, 1.0) * (out_w.saturating_sub(1) as f32)).round() as i32;
        let cy = (st.pointer_y.clamp(0.0, 1.0) * (out_h.saturating_sub(1) as f32)).round() as i32;
        fill_rect(
            &mut rgb,
            out_w,
            out_h,
            cx - 8,
            cy - 2,
            cx + 9,
            cy + 3,
            (255, 86, 64),
        );
        fill_rect(
            &mut rgb,
            out_w,
            out_h,
            cx - 2,
            cy - 8,
            cx + 3,
            cy + 9,
            (255, 86, 64),
        );

        let hash = jpeg::frame_hash(&rgb, out_w, out_h);
        let quality = if req.low_data { 46 } else { 70 };
        let max_bytes = if req.low_data { 96 * 1024 } else { 256 * 1024 };
        let bytes = jpeg::encode_rgb_budgeted(&rgb, out_w, out_h, quality, max_bytes)?;
        st.dirty = false;

        Ok(CapturedFrame {
            jpeg: bytes,
            width: out_w,
            height: out_h,
            source_width: disp.width,
            source_height: disp.height,
            display_id: disp.id,
            displays: self.displays.clone(),
            hash,
        })
    }

    fn send_input(&self, event: InputEvent) -> Result<()> {
        let mut st = self.state.lock();
        match event {
            InputEvent::PointerMove { x, y }
            | InputEvent::PointerDown { x, y, .. }
            | InputEvent::PointerUp { x, y, .. } => {
                st.pointer_x = x.clamp(0.0, 1.0);
                st.pointer_y = y.clamp(0.0, 1.0);
            }
            InputEvent::Click { x, y, .. } => {
                st.pointer_x = x.clamp(0.0, 1.0);
                st.pointer_y = y.clamp(0.0, 1.0);
                st.clicks = st.clicks.saturating_add(1);
            }
            InputEvent::Scroll { x, y, dy, .. } => {
                st.pointer_x = x.clamp(0.0, 1.0);
                st.pointer_y = y.clamp(0.0, 1.0);
                st.scroll_y = st.scroll_y.saturating_add(dy);
            }
            InputEvent::Text { text } => {
                st.text_chars = st.text_chars.saturating_add(text.chars().count() as u32);
            }
            InputEvent::Key { key, .. } => {
                st.key_events = st.key_events.saturating_add(1);
                st.last_key = key;
            }
        }
        st.dirty = true;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    rgb: &mut [u8],
    w: u32,
    h: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: (u8, u8, u8),
) {
    let x_start = x0.clamp(0, w as i32) as u32;
    let x_end = x1.clamp(0, w as i32) as u32;
    let y_start = y0.clamp(0, h as i32) as u32;
    let y_end = y1.clamp(0, h as i32) as u32;
    for y in y_start..y_end {
        for x in x_start..x_end {
            let off = ((y * w + x) * 3) as usize;
            rgb[off] = color.0;
            rgb[off + 1] = color.1;
            rgb[off + 2] = color.2;
        }
    }
}
