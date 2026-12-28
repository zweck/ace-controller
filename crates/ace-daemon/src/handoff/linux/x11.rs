//! Native Linux X11 screen capture (`XGetImage`) + input injection (`XTest`)
//! loaded dynamically via `libc::dlopen("libX11.so.6")` + `libXtst.so.6` so
//! ACE builds cleanly on minimal CI containers with zero `-dev` X11 packages.

use crate::handoff::{
    CapturedFrame, DisplayInfo, FrameRequest, HandoffBackend, InputEvent, MouseButton,
    PreflightReport,
    jpeg::{self, PixelFormat},
};
use anyhow::{Result, anyhow, ensure};
use parking_lot::Mutex;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void},
    ptr,
    time::Duration,
};

type DisplayPtr = *mut c_void;
type Window = c_ulong;
type KeySym = c_ulong;
type KeyCode = u8;

const Z_PIXMAP: c_int = 2;
const ALL_PLANES: c_ulong = !0;

#[repr(C)]
struct XImage {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    obdata: *mut c_char,
    f_create_image: *const c_void,
    f_destroy_image: Option<unsafe extern "C" fn(*mut XImage) -> c_int>,
}

struct X11Api {
    _lib_x11: *mut c_void,
    _lib_xtst: *mut c_void,
    open_display: unsafe extern "C" fn(*const c_char) -> DisplayPtr,
    close_display: unsafe extern "C" fn(DisplayPtr) -> c_int,
    default_screen: unsafe extern "C" fn(DisplayPtr) -> c_int,
    root_window: unsafe extern "C" fn(DisplayPtr, c_int) -> Window,
    display_width: unsafe extern "C" fn(DisplayPtr, c_int) -> c_int,
    display_height: unsafe extern "C" fn(DisplayPtr, c_int) -> c_int,
    get_image: unsafe extern "C" fn(
        DisplayPtr,
        Window,
        c_int,
        c_int,
        c_uint,
        c_uint,
        c_ulong,
        c_int,
    ) -> *mut XImage,
    flush: unsafe extern "C" fn(DisplayPtr) -> c_int,
    string_to_keysym: unsafe extern "C" fn(*const c_char) -> KeySym,
    keysym_to_keycode: unsafe extern "C" fn(DisplayPtr, KeySym) -> KeyCode,
    xtest_query:
        unsafe extern "C" fn(DisplayPtr, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int,
    xtest_motion: unsafe extern "C" fn(DisplayPtr, c_int, c_int, c_int, c_ulong) -> c_int,
    xtest_button: unsafe extern "C" fn(DisplayPtr, c_uint, c_int, c_ulong) -> c_int,
    xtest_key: unsafe extern "C" fn(DisplayPtr, c_uint, c_int, c_ulong) -> c_int,
}

// SAFETY: X11Api holds only dlopen handles and function pointers; all calls are
// serialized under the Mutex<X11Session> that owns the DisplayPtr.
unsafe impl Send for X11Api {}

impl X11Api {
    fn load() -> Result<Self> {
        let lib_x11 = dlopen_first(&["libX11.so.6", "libX11.so"])?;
        let lib_xtst = dlopen_first(&["libXtst.so.6", "libXtst.so"])?;
        unsafe {
            Ok(Self {
                _lib_x11: lib_x11,
                _lib_xtst: lib_xtst,
                open_display: dlsym_fn(lib_x11, c"XOpenDisplay")?,
                close_display: dlsym_fn(lib_x11, c"XCloseDisplay")?,
                default_screen: dlsym_fn(lib_x11, c"XDefaultScreen")?,
                root_window: dlsym_fn(lib_x11, c"XRootWindow")?,
                display_width: dlsym_fn(lib_x11, c"XDisplayWidth")?,
                display_height: dlsym_fn(lib_x11, c"XDisplayHeight")?,
                get_image: dlsym_fn(lib_x11, c"XGetImage")?,
                flush: dlsym_fn(lib_x11, c"XFlush")?,
                string_to_keysym: dlsym_fn(lib_x11, c"XStringToKeysym")?,
                keysym_to_keycode: dlsym_fn(lib_x11, c"XKeysymToKeycode")?,
                xtest_query: dlsym_fn(lib_xtst, c"XTestQueryExtension")?,
                xtest_motion: dlsym_fn(lib_xtst, c"XTestFakeMotionEvent")?,
                xtest_button: dlsym_fn(lib_xtst, c"XTestFakeButtonEvent")?,
                xtest_key: dlsym_fn(lib_xtst, c"XTestFakeKeyEvent")?,
            })
        }
    }
}

fn dlopen_first(names: &[&str]) -> Result<*mut c_void> {
    for name in names {
        let cname = CString::new(*name)?;
        let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            return Ok(handle);
        }
    }
    Err(anyhow!(
        "Could not load runtime library ({})",
        names.join(" / ")
    ))
}

unsafe fn dlsym_fn<T: Copy>(handle: *mut c_void, symbol: &CStr) -> Result<T> {
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return Err(anyhow!(
            "Missing symbol {} in X11 library",
            symbol.to_string_lossy()
        ));
    }
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

struct X11Session {
    api: X11Api,
    display: DisplayPtr,
    screen: c_int,
    root: Window,
    width: u32,
    height: u32,
    display_name: String,
    pressed_buttons: Vec<c_uint>,
}

// SAFETY: X11Session is guarded by a Mutex and never accessed concurrently.
unsafe impl Send for X11Session {}

impl X11Session {
    fn open() -> Result<Self> {
        let api = X11Api::load()?;
        let display = unsafe { (api.open_display)(ptr::null()) };
        ensure!(!display.is_null(), "Could not open X11 DISPLAY");

        let (mut ev, mut err, mut maj, mut min) = (0, 0, 0, 0);
        let has_xtest =
            unsafe { (api.xtest_query)(display, &mut ev, &mut err, &mut maj, &mut min) };
        if has_xtest == 0 {
            unsafe { (api.close_display)(display) };
            anyhow::bail!("X11 server does not expose the XTest extension");
        }
        let screen = unsafe { (api.default_screen)(display) };
        let root = unsafe { (api.root_window)(display, screen) };
        let w = unsafe { (api.display_width)(display, screen) };
        let h = unsafe { (api.display_height)(display, screen) };
        if w <= 0 || h <= 0 {
            unsafe { (api.close_display)(display) };
            anyhow::bail!("X11 display reported invalid screen dimensions");
        }
        let display_name = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_string());
        Ok(Self {
            api,
            display,
            screen,
            root,
            width: w as u32,
            height: h as u32,
            display_name,
            pressed_buttons: Vec::new(),
        })
    }

    fn display_info(&self) -> DisplayInfo {
        DisplayInfo {
            id: format!("x11-{}", self.screen),
            name: format!("X11 {} ({}×{})", self.display_name, self.width, self.height),
            width: self.width,
            height: self.height,
            primary: true,
        }
    }

    fn send_keysym(&self, name: &str, pressed: bool) {
        let Ok(cname) = CString::new(name) else {
            return;
        };
        let sym = unsafe { (self.api.string_to_keysym)(cname.as_ptr()) };
        if sym == 0 {
            return;
        }
        let code = unsafe { (self.api.keysym_to_keycode)(self.display, sym) };
        if code == 0 {
            return;
        }
        unsafe {
            (self.api.xtest_key)(self.display, u32::from(code), c_int::from(pressed), 0);
        }
    }

    fn tap_keysym(&self, name: &str, mods: &[&str]) {
        for m in mods {
            self.send_keysym(m, true);
        }
        self.send_keysym(name, true);
        self.send_keysym(name, false);
        for m in mods.iter().rev() {
            self.send_keysym(m, false);
        }
        unsafe {
            (self.api.flush)(self.display);
        }
    }
}

impl Drop for X11Session {
    fn drop(&mut self) {
        for &btn in &self.pressed_buttons {
            unsafe {
                (self.api.xtest_button)(self.display, btn, 0, 0);
            }
        }
        unsafe {
            (self.api.flush)(self.display);
            (self.api.close_display)(self.display);
        }
    }
}

pub(super) fn preflight() -> PreflightReport {
    match X11Session::open() {
        Ok(session) => {
            let info = session.display_info();
            PreflightReport {
                platform: "linux".to_string(),
                backend: "x11".to_string(),
                available: true,
                permissions_ok: true,
                screen_recording: Some(true),
                accessibility: Some(true),
                displays: vec![info],
                message: "Native X11 (XGetImage + XTest) capture and input ready.".to_string(),
                guidance: Vec::new(),
            }
        }
        Err(e) => PreflightReport {
            platform: "linux".to_string(),
            backend: "x11".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: Some(false),
            accessibility: Some(false),
            displays: Vec::new(),
            message: format!("X11 screen handoff unavailable: {e}"),
            guidance: vec![
                "Ensure libX11 and libXtst are installed and DISPLAY / XAUTHORITY are available to ACE."
                    .to_string(),
            ],
        },
    }
}

pub(super) struct X11Backend {
    session: Mutex<X11Session>,
}

impl X11Backend {
    pub(super) fn open(_preferred_display: Option<&str>) -> Result<Self> {
        Ok(Self {
            session: Mutex::new(X11Session::open()?),
        })
    }
}

impl HandoffBackend for X11Backend {
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![self.session.lock().display_info()]
    }

    fn capture(&self, req: &FrameRequest) -> Result<CapturedFrame> {
        let mut st = self.session.lock();
        let w = unsafe { (st.api.display_width)(st.display, st.screen) }.max(1) as u32;
        let h = unsafe { (st.api.display_height)(st.display, st.screen) }.max(1) as u32;
        st.width = w;
        st.height = h;
        let img =
            unsafe { (st.api.get_image)(st.display, st.root, 0, 0, w, h, ALL_PLANES, Z_PIXMAP) };
        ensure!(!img.is_null(), "XGetImage failed on root window");

        let (rgb, out_w, out_h) = {
            let ximg = unsafe { &*img };
            let stride = ximg.bytes_per_line.max(0) as usize;
            let bpp = ximg.bits_per_pixel;
            let total = stride.saturating_mul(h as usize);
            let slice = unsafe { std::slice::from_raw_parts(ximg.data as *const u8, total) };
            let (max_w, max_h) = if req.low_data {
                (720u32, 720u32)
            } else {
                (1280u32, 1280u32)
            };
            let result = if bpp == 32
                && ximg.red_mask == 0x00FF_0000
                && ximg.green_mask == 0x0000_FF00
                && ximg.blue_mask == 0x0000_00FF
                && ximg.byte_order == 0
            {
                jpeg::downscale_to_rgb(
                    slice,
                    w,
                    h,
                    stride,
                    PixelFormat::Bgra32,
                    false,
                    max_w,
                    max_h,
                )
            } else if bpp == 24 || bpp == 32 {
                let bytes_px = (bpp / 8) as usize;
                let r_shift = ximg.red_mask.trailing_zeros();
                let g_shift = ximg.green_mask.trailing_zeros();
                let b_shift = ximg.blue_mask.trailing_zeros();
                let mut unpacked = vec![0u8; (w as usize) * (h as usize) * 3];
                for y in 0..h as usize {
                    let row = &slice[y * stride..];
                    let dst = &mut unpacked[y * (w as usize) * 3..];
                    for x in 0..w as usize {
                        let off = x * bytes_px;
                        let mut px = 0u64;
                        for bi in 0..bytes_px {
                            px |= u64::from(row[off + bi]) << (bi * 8);
                        }
                        dst[x * 3] = ((px & ximg.red_mask) >> r_shift) as u8;
                        dst[x * 3 + 1] = ((px & ximg.green_mask) >> g_shift) as u8;
                        dst[x * 3 + 2] = ((px & ximg.blue_mask) >> b_shift) as u8;
                    }
                }
                jpeg::downscale_to_rgb(
                    &unpacked,
                    w,
                    h,
                    (w as usize) * 3,
                    PixelFormat::Rgb24,
                    false,
                    max_w,
                    max_h,
                )
            } else {
                Err(anyhow!("Unsupported X11 bits_per_pixel: {bpp}"))
            };
            if let Some(destroy) = ximg.f_destroy_image {
                unsafe { destroy(img) };
            }
            result?
        };

        let hash = jpeg::frame_hash(&rgb, out_w, out_h);
        let quality = if req.low_data { 46 } else { 68 };
        let max_bytes = if req.low_data { 96 * 1024 } else { 256 * 1024 };
        let bytes = jpeg::encode_rgb_budgeted(&rgb, out_w, out_h, quality, max_bytes)?;
        let disp = st.display_info();
        Ok(CapturedFrame {
            jpeg: bytes,
            width: out_w,
            height: out_h,
            source_width: w,
            source_height: h,
            display_id: disp.id.clone(),
            displays: vec![disp],
            hash,
        })
    }

    fn send_input(&self, event: InputEvent) -> Result<()> {
        let mut st = self.session.lock();
        let to_xy = |x: f32, y: f32| -> (c_int, c_int) {
            let px = (x.clamp(0.0, 1.0) * (st.width.saturating_sub(1) as f32)).round() as c_int;
            let py = (y.clamp(0.0, 1.0) * (st.height.saturating_sub(1) as f32)).round() as c_int;
            (px, py)
        };
        let to_btn = |b: MouseButton| -> c_uint {
            match b {
                MouseButton::Left => 1,
                MouseButton::Middle => 2,
                MouseButton::Right => 3,
            }
        };
        match event {
            InputEvent::PointerMove { x, y } => {
                let (px, py) = to_xy(x, y);
                unsafe {
                    (st.api.xtest_motion)(st.display, st.screen, px, py, 0);
                    (st.api.flush)(st.display);
                }
            }
            InputEvent::PointerDown { x, y, button } => {
                let (px, py) = to_xy(x, y);
                let btn = to_btn(button);
                if !st.pressed_buttons.contains(&btn) {
                    st.pressed_buttons.push(btn);
                }
                unsafe {
                    (st.api.xtest_motion)(st.display, st.screen, px, py, 0);
                    (st.api.xtest_button)(st.display, btn, 1, 0);
                    (st.api.flush)(st.display);
                }
            }
            InputEvent::PointerUp { x, y, button } => {
                let (px, py) = to_xy(x, y);
                let btn = to_btn(button);
                st.pressed_buttons.retain(|&b| b != btn);
                unsafe {
                    (st.api.xtest_motion)(st.display, st.screen, px, py, 0);
                    (st.api.xtest_button)(st.display, btn, 0, 0);
                    (st.api.flush)(st.display);
                }
            }
            InputEvent::Click {
                x,
                y,
                button,
                double,
            } => {
                let (px, py) = to_xy(x, y);
                let btn = to_btn(button);
                let taps = if double { 2 } else { 1 };
                for i in 0..taps {
                    unsafe {
                        (st.api.xtest_motion)(st.display, st.screen, px, py, 0);
                        (st.api.xtest_button)(st.display, btn, 1, 0);
                        (st.api.flush)(st.display);
                    }
                    std::thread::sleep(Duration::from_millis(12));
                    unsafe {
                        (st.api.xtest_button)(st.display, btn, 0, 0);
                        (st.api.flush)(st.display);
                    }
                    if i + 1 < taps {
                        std::thread::sleep(Duration::from_millis(35));
                    }
                }
            }
            InputEvent::Scroll { x, y, dx, dy } => {
                let (px, py) = to_xy(x, y);
                unsafe {
                    (st.api.xtest_motion)(st.display, st.screen, px, py, 0);
                }
                if dy != 0 {
                    let btn = if dy > 0 { 5 } else { 4 };
                    let steps = (dy.abs() / 40).clamp(1, 8);
                    for _ in 0..steps {
                        unsafe {
                            (st.api.xtest_button)(st.display, btn, 1, 0);
                            (st.api.xtest_button)(st.display, btn, 0, 0);
                        }
                    }
                }
                if dx != 0 {
                    let btn = if dx > 0 { 7 } else { 6 };
                    let steps = (dx.abs() / 40).clamp(1, 8);
                    for _ in 0..steps {
                        unsafe {
                            (st.api.xtest_button)(st.display, btn, 1, 0);
                            (st.api.xtest_button)(st.display, btn, 0, 0);
                        }
                    }
                }
                unsafe {
                    (st.api.flush)(st.display);
                }
            }
            InputEvent::Text { text } => {
                for ch in text.chars() {
                    if let Some((sym, shift)) = char_to_x11_keysym(ch) {
                        if shift {
                            st.tap_keysym(&sym, &["Shift_L"]);
                        } else {
                            st.tap_keysym(&sym, &[]);
                        }
                    }
                }
            }
            InputEvent::Key {
                key,
                ctrl,
                alt,
                meta,
                shift,
            } => {
                let mut mods = Vec::new();
                if shift {
                    mods.push("Shift_L");
                }
                if ctrl {
                    mods.push("Control_L");
                }
                if alt {
                    mods.push("Alt_L");
                }
                if meta {
                    mods.push("Super_L");
                }
                if let Some((sym, implied_shift)) = key_to_x11_keysym(&key) {
                    if implied_shift && !mods.contains(&"Shift_L") {
                        mods.push("Shift_L");
                    }
                    st.tap_keysym(&sym, &mods);
                }
            }
        }
        Ok(())
    }

    fn shutdown(&self) {
        let mut st = self.session.lock();
        let btns = std::mem::take(&mut st.pressed_buttons);
        for btn in btns {
            unsafe {
                (st.api.xtest_button)(st.display, btn, 0, 0);
            }
        }
        unsafe {
            (st.api.flush)(st.display);
        }
    }
}

fn key_to_x11_keysym(key: &str) -> Option<(String, bool)> {
    let named = match key {
        "Enter" => Some("Return"),
        "Tab" => Some("Tab"),
        "Backspace" => Some("BackSpace"),
        "Delete" => Some("Delete"),
        "Escape" => Some("Escape"),
        "Space" => Some("space"),
        "ArrowUp" => Some("Up"),
        "ArrowDown" => Some("Down"),
        "ArrowLeft" => Some("Left"),
        "ArrowRight" => Some("Right"),
        "Home" => Some("Home"),
        "End" => Some("End"),
        "PageUp" => Some("Prior"),
        "PageDown" => Some("Next"),
        "F1" | "F2" | "F3" | "F4" | "F5" | "F6" | "F7" | "F8" | "F9" | "F10" | "F11" | "F12" => {
            Some(key)
        }
        _ => None,
    };
    if let Some(s) = named {
        return Some((s.to_string(), false));
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    char_to_x11_keysym(ch)
}

fn char_to_x11_keysym(ch: char) -> Option<(String, bool)> {
    match ch {
        '\n' | '\r' => Some(("Return".into(), false)),
        '\t' => Some(("Tab".into(), false)),
        ' ' => Some(("space".into(), false)),
        'a'..='z' | '0'..='9' => Some((ch.to_string(), false)),
        'A'..='Z' => Some((ch.to_string(), true)),
        '!' => Some(("exclam".into(), true)),
        '@' => Some(("at".into(), true)),
        '#' => Some(("numbersign".into(), true)),
        '$' => Some(("dollar".into(), true)),
        '%' => Some(("percent".into(), true)),
        '^' => Some(("asciicircum".into(), true)),
        '&' => Some(("ampersand".into(), true)),
        '*' => Some(("asterisk".into(), true)),
        '(' => Some(("parenleft".into(), true)),
        ')' => Some(("parenright".into(), true)),
        '-' => Some(("minus".into(), false)),
        '_' => Some(("underscore".into(), true)),
        '=' => Some(("equal".into(), false)),
        '+' => Some(("plus".into(), true)),
        '[' => Some(("bracketleft".into(), false)),
        '{' => Some(("braceleft".into(), true)),
        ']' => Some(("bracketright".into(), false)),
        '}' => Some(("braceright".into(), true)),
        '\\' => Some(("backslash".into(), false)),
        '|' => Some(("bar".into(), true)),
        ';' => Some(("semicolon".into(), false)),
        ':' => Some(("colon".into(), true)),
        '\'' => Some(("apostrophe".into(), false)),
        '"' => Some(("quotedbl".into(), true)),
        ',' => Some(("comma".into(), false)),
        '<' => Some(("less".into(), true)),
        '.' => Some(("period".into(), false)),
        '>' => Some(("greater".into(), true)),
        '/' => Some(("slash".into(), false)),
        '?' => Some(("question".into(), true)),
        '`' => Some(("grave".into(), false)),
        '~' => Some(("asciitilde".into(), true)),
        _ => None,
    }
}

#[allow(dead_code)]
fn _assert_c_long_size() {
    let _ = std::mem::size_of::<c_long>();
}
