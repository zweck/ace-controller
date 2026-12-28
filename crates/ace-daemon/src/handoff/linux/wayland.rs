//! Pure-Rust native wlroots Wayland screen capture + virtual input backend.
//!
//! Speaks the Wayland binary wire protocol directly over `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`
//! using `SCM_RIGHTS` + `memfd_create` + `mmap`, with zero `libwayland-client`
//! compile-time or runtime link dependencies:
//! - Screen capture: `zwlr_screencopy_manager_v1` + `wl_shm`
//! - Multi-output discovery: `wl_output` + optional `zxdg_output_manager_v1`
//! - Pointer input: `zwlr_virtual_pointer_manager_v1`
//! - Keyboard input: `zwp_virtual_keyboard_manager_v1`

use crate::handoff::{
    CapturedFrame, DisplayInfo, FrameRequest, HandoffBackend, InputEvent, MouseButton,
    PreflightReport,
    jpeg::{self, PixelFormat},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use parking_lot::Mutex;
use std::{
    collections::{HashMap, VecDeque},
    ffi::CString,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    time::{Duration, Instant},
};

const WL_DISPLAY_ID: u32 = 1;
const WL_SHM_FORMAT_ARGB8888: u32 = 0;
const WL_SHM_FORMAT_XRGB8888: u32 = 1;
const DRM_FORMAT_XBGR8888: u32 = 0x3432_4258; // 'XB24'
const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241; // 'AB24'
const DRM_FORMAT_RGBX8888: u32 = 0x3432_5852; // 'RX24'
const DRM_FORMAT_RGBA8888: u32 = 0x3432_4152; // 'RA24'
const DRM_FORMAT_BGRX8888: u32 = 0x3432_5842; // 'BX24'
const DRM_FORMAT_BGRA8888: u32 = 0x3432_4142; // 'BA24'
const DRM_FORMAT_RGB888: u32 = 0x3432_4752; // 'RG24'
const DRM_FORMAT_BGR888: u32 = 0x3432_4742; // 'BG24'
const DRM_FORMAT_XRGB2101010: u32 = 0x3033_5258; // 'XR30'
const DRM_FORMAT_ARGB2101010: u32 = 0x3033_5241; // 'AR30'
const DRM_FORMAT_XBGR2101010: u32 = 0x3033_4258; // 'XB30'
const DRM_FORMAT_ABGR2101010: u32 = 0x3033_4241; // 'AB30'

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

const MOD_SHIFT: u32 = 1 << 0;
const MOD_CTRL: u32 = 1 << 2;
const MOD_ALT: u32 = 1 << 3;
const MOD_META: u32 = 1 << 6;

pub(super) fn socket_path() -> Option<PathBuf> {
    let display = std::env::var("WAYLAND_DISPLAY").ok()?;
    let display = display.trim();
    if display.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(display);
    if candidate.is_absolute() {
        return candidate.exists().then_some(candidate);
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let path = PathBuf::from(runtime).join(display);
    path.exists().then_some(path)
}

#[derive(Debug, Clone)]
struct Global {
    name: u32,
    interface: String,
    version: u32,
}

#[derive(Debug, Clone)]
struct OutputEntry {
    global_name: u32,
    wl_output_id: u32,
    name: String,
    description: String,
    width: u32,
    height: u32,
    logical_width: u32,
    logical_height: u32,
}

impl OutputEntry {
    fn info(&self, primary: bool) -> DisplayInfo {
        let w = if self.logical_width > 0 {
            self.logical_width
        } else {
            self.width
        };
        let h = if self.logical_height > 0 {
            self.logical_height
        } else {
            self.height
        };
        let label = if !self.name.is_empty() && !self.description.is_empty() {
            format!("{} · {} ({w}×{h})", self.name, self.description)
        } else if !self.name.is_empty() {
            format!("{} ({w}×{h})", self.name)
        } else {
            format!("Output {} ({w}×{h})", self.global_name)
        };
        DisplayInfo {
            id: if !self.name.is_empty() {
                self.name.clone()
            } else {
                format!("wl-{}", self.global_name)
            },
            name: label,
            width: w.max(1),
            height: h.max(1),
            primary,
        }
    }
}

struct WireEvent {
    object_id: u32,
    opcode: u16,
    payload: Vec<u8>,
}

struct WaylandConn {
    stream: UnixStream,
    next_id: u32,
    recv_buf: Vec<u8>,
    events: VecDeque<WireEvent>,
}

impl WaylandConn {
    fn connect_with_timeout(timeout: Duration) -> Result<Self> {
        let path = socket_path().ok_or_else(|| anyhow!("WAYLAND_DISPLAY socket not found"))?;
        let stream = UnixStream::connect(&path)
            .with_context(|| format!("Could not connect to Wayland socket {}", path.display()))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self {
            stream,
            next_id: 2,
            recv_buf: Vec::with_capacity(8192),
            events: VecDeque::new(),
        })
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(2);
        id
    }

    fn send_msg(
        &mut self,
        object_id: u32,
        opcode: u16,
        payload: &[u8],
        fd: Option<RawFd>,
    ) -> Result<()> {
        let total = 8 + payload.len();
        ensure!(
            total <= u16::MAX as usize && total.is_multiple_of(4),
            "Invalid Wayland frame"
        );
        let mut msg = Vec::with_capacity(total);
        msg.extend_from_slice(&object_id.to_ne_bytes());
        msg.extend_from_slice(&opcode.to_ne_bytes());
        msg.extend_from_slice(&(total as u16).to_ne_bytes());
        msg.extend_from_slice(payload);

        send_with_optional_fd(self.stream.as_raw_fd(), &msg, fd)
    }

    fn next_event(&mut self) -> Result<WireEvent> {
        loop {
            if let Some(ev) = self.events.pop_front() {
                return Ok(ev);
            }
            let mut chunk = [0u8; 8192];
            let n = recv_raw(self.stream.as_raw_fd(), &mut chunk)?;
            ensure!(n > 0, "Wayland compositor closed the connection");
            self.recv_buf.extend_from_slice(&chunk[..n]);
            while self.recv_buf.len() >= 8 {
                let obj = u32::from_ne_bytes(self.recv_buf[0..4].try_into().unwrap());
                let op = u16::from_ne_bytes(self.recv_buf[4..6].try_into().unwrap());
                let size = u16::from_ne_bytes(self.recv_buf[6..8].try_into().unwrap()) as usize;
                ensure!(
                    size >= 8 && size.is_multiple_of(4),
                    "Corrupt Wayland event header"
                );
                if self.recv_buf.len() < size {
                    break;
                }
                let payload = self.recv_buf[8..size].to_vec();
                self.recv_buf.drain(..size);
                if obj == WL_DISPLAY_ID && op == 0 {
                    // wl_display.error(object_id, code, message)
                    let mut p = Parser::new(&payload);
                    let err_obj = p.u32().unwrap_or(0);
                    let code = p.u32().unwrap_or(0);
                    let text = p.string().unwrap_or_default();
                    bail!("Wayland protocol error on object {err_obj} (code {code}): {text}");
                }
                if obj == WL_DISPLAY_ID && op == 1 {
                    // wl_display.delete_id
                    continue;
                }
                self.events.push_back(WireEvent {
                    object_id: obj,
                    opcode: op,
                    payload,
                });
            }
        }
    }

    fn roundtrip<F>(&mut self, mut on_event: F) -> Result<()>
    where
        F: FnMut(WireEvent),
    {
        let cb = self.alloc_id();
        self.send_msg(WL_DISPLAY_ID, 0, &cb.to_ne_bytes(), None)?;
        loop {
            let ev = self.next_event()?;
            if ev.object_id == cb && ev.opcode == 0 {
                return Ok(());
            }
            on_event(ev);
        }
    }

    fn bind(&mut self, registry_id: u32, global: &Global, max_version: u32) -> Result<u32> {
        let new_id = self.alloc_id();
        let version = global.version.min(max_version);
        let mut payload = Vec::new();
        push_u32(&mut payload, global.name);
        push_string(&mut payload, &global.interface);
        push_u32(&mut payload, version);
        push_u32(&mut payload, new_id);
        self.send_msg(registry_id, 0, &payload, None)?;
        Ok(new_id)
    }
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn push_fixed(buf: &mut Vec<u8>, v: f64) {
    let fixed = (v * 256.0).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    push_i32(buf, fixed);
}

fn push_string(buf: &mut Vec<u8>, s: &str) {
    let len = (s.len() + 1) as u32;
    push_u32(buf, len);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn u32(&mut self) -> Option<u32> {
        let slice = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_ne_bytes(slice.try_into().ok()?))
    }

    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        if len == 0 {
            return Some(String::new());
        }
        let padded = (len + 3) & !3;
        let slice = self.data.get(self.pos..self.pos + padded)?;
        self.pos += padded;
        let bytes = &slice[..len.saturating_sub(1)];
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn send_with_optional_fd(sock: RawFd, data: &[u8], fd: Option<RawFd>) -> Result<()> {
    let mut offset = 0;
    let mut pending_fd = fd;
    while offset < data.len() {
        let slice = &data[offset..];
        let mut iov = libc::iovec {
            iov_base: slice.as_ptr() as *mut libc::c_void,
            iov_len: slice.len(),
        };
        let mut cmsg_space = [0u8; 64];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;

        if let Some(raw_fd) = pending_fd {
            let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize };
            debug_assert!(space <= cmsg_space.len());
            msg.msg_control = cmsg_space.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = space as _;
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
                std::ptr::copy_nonoverlapping(
                    &raw_fd as *const RawFd as *const u8,
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
            }
        }

        let sent = unsafe { libc::sendmsg(sock, &msg, libc::MSG_NOSIGNAL) };
        if sent < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("Wayland sendmsg failed");
        }
        offset += sent as usize;
        pending_fd = None;
    }
    Ok(())
}

fn recv_raw(sock: RawFd, buf: &mut [u8]) -> Result<usize> {
    loop {
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        let mut cmsg_space = [0u8; 128];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_space.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = cmsg_space.len() as _;
        let n = unsafe { libc::recvmsg(sock, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("Wayland recvmsg failed");
        }
        // Close any unexpected ancillary FDs from the compositor so we never leak descriptors.
        unsafe {
            let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let payload_len =
                        ((*cmsg).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                    let count = payload_len / std::mem::size_of::<RawFd>();
                    let ptr = libc::CMSG_DATA(cmsg) as *const RawFd;
                    for i in 0..count {
                        let fd = std::ptr::read_unaligned(ptr.add(i));
                        if fd >= 0 {
                            libc::close(fd);
                        }
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
            }
        }
        return Ok(n as usize);
    }
}

struct ShmBuffer {
    fd: OwnedFd,
    ptr: *mut u8,
    size: usize,
    pool_id: u32,
    buffer_id: u32,
    width: u32,
    height: u32,
    stride: u32,
    format: u32,
}

// SAFETY: ShmBuffer is exclusively owned inside a `Mutex<Inner>` and only read
// while the mutex is held; mmap address is unmapped on drop.
unsafe impl Send for ShmBuffer {}

impl ShmBuffer {
    fn create(
        conn: &mut WaylandConn,
        shm_id: u32,
        width: u32,
        height: u32,
        stride: u32,
        format: u32,
    ) -> Result<Self> {
        let size = (stride as usize)
            .checked_mul(height as usize)
            .filter(|&n| n > 0 && n <= 128 * 1024 * 1024)
            .ok_or_else(|| anyhow!("Invalid SHM framebuffer size"))?;
        let fd = create_memfd("ace-screencopy", size)?;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error()).context("mmap failed for Wayland SHM buffer");
        }
        let pool_id = conn.alloc_id();
        let mut pool_payload = Vec::new();
        push_u32(&mut pool_payload, pool_id);
        push_i32(&mut pool_payload, size as i32);
        conn.send_msg(shm_id, 0, &pool_payload, Some(fd.as_raw_fd()))?;

        let buffer_id = conn.alloc_id();
        let mut buf_payload = Vec::new();
        push_u32(&mut buf_payload, buffer_id);
        push_i32(&mut buf_payload, 0);
        push_i32(&mut buf_payload, width as i32);
        push_i32(&mut buf_payload, height as i32);
        push_i32(&mut buf_payload, stride as i32);
        push_u32(&mut buf_payload, format);
        conn.send_msg(pool_id, 0, &buf_payload, None)?;

        Ok(Self {
            fd,
            ptr: ptr as *mut u8,
            size,
            pool_id,
            buffer_id,
            width,
            height,
            stride,
            format,
        })
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.size) }
    }

    fn destroy(self, conn: &mut WaylandConn) {
        let _ = conn.send_msg(self.buffer_id, 0, &[], None);
        let _ = conn.send_msg(self.pool_id, 1, &[], None);
        drop(self);
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.size);
        }
        let _ = &self.fd;
    }
}

fn create_memfd(name: &str, size: usize) -> Result<OwnedFd> {
    let cname = CString::new(name)?;
    let raw = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error()).context("memfd_create failed");
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let rc = unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) };
    if rc < 0 {
        return Err(io::Error::last_os_error()).context("ftruncate failed on memfd");
    }
    Ok(fd)
}

fn discover_session(
    timeout: Duration,
) -> Result<(WaylandConn, u32, Vec<Global>, Vec<OutputEntry>)> {
    let mut conn = WaylandConn::connect_with_timeout(timeout)?;
    let registry_id = conn.alloc_id();
    conn.send_msg(WL_DISPLAY_ID, 1, &registry_id.to_ne_bytes(), None)?;

    let mut globals = Vec::new();
    conn.roundtrip(|ev| {
        if ev.object_id == registry_id && ev.opcode == 0 {
            let mut p = Parser::new(&ev.payload);
            if let (Some(name), Some(interface), Some(version)) = (p.u32(), p.string(), p.u32()) {
                globals.push(Global {
                    name,
                    interface,
                    version,
                });
            }
        }
    })?;

    let xdg_mgr_id = globals
        .iter()
        .find(|g| g.interface == "zxdg_output_manager_v1")
        .cloned()
        .and_then(|g| conn.bind(registry_id, &g, 3).ok());

    let mut outputs = Vec::new();
    let mut by_wl_output: HashMap<u32, usize> = HashMap::new();
    let mut by_xdg_output: HashMap<u32, usize> = HashMap::new();
    for g in globals.iter().filter(|g| g.interface == "wl_output") {
        let wl_out = conn.bind(registry_id, g, 4)?;
        let xdg_out = if let Some(mgr) = xdg_mgr_id {
            let id = conn.alloc_id();
            let mut payload = Vec::new();
            push_u32(&mut payload, id);
            push_u32(&mut payload, wl_out);
            conn.send_msg(mgr, 1, &payload, None)?;
            Some(id)
        } else {
            None
        };
        let idx = outputs.len();
        by_wl_output.insert(wl_out, idx);
        if let Some(xid) = xdg_out {
            by_xdg_output.insert(xid, idx);
        }
        outputs.push(OutputEntry {
            global_name: g.name,
            wl_output_id: wl_out,
            name: String::new(),
            description: String::new(),
            width: 0,
            height: 0,
            logical_width: 0,
            logical_height: 0,
        });
    }

    conn.roundtrip(|ev| {
        if let Some(&idx) = by_wl_output.get(&ev.object_id) {
            let out = &mut outputs[idx];
            let mut p = Parser::new(&ev.payload);
            match ev.opcode {
                1 => {
                    // wl_output.mode(flags, width, height, refresh)
                    if let (Some(flags), Some(w), Some(h)) = (p.u32(), p.i32(), p.i32())
                        && (flags & 1 != 0 || out.width == 0)
                        && w > 0
                        && h > 0
                    {
                        out.width = w as u32;
                        out.height = h as u32;
                    }
                }
                4 => {
                    if let Some(name) = p.string()
                        && !name.is_empty()
                    {
                        out.name = name;
                    }
                }
                5 => {
                    if let Some(desc) = p.string()
                        && !desc.is_empty()
                    {
                        out.description = desc;
                    }
                }
                _ => {}
            }
        } else if let Some(&idx) = by_xdg_output.get(&ev.object_id) {
            let out = &mut outputs[idx];
            let mut p = Parser::new(&ev.payload);
            match ev.opcode {
                1 => {
                    if let (Some(w), Some(h)) = (p.i32(), p.i32())
                        && w > 0
                        && h > 0
                    {
                        out.logical_width = w as u32;
                        out.logical_height = h as u32;
                    }
                }
                3 => {
                    if let Some(name) = p.string()
                        && !name.is_empty()
                    {
                        out.name = name;
                    }
                }
                4 => {
                    if let Some(desc) = p.string()
                        && !desc.is_empty()
                    {
                        out.description = desc;
                    }
                }
                _ => {}
            }
        }
    })?;

    Ok((conn, registry_id, globals, outputs))
}

pub(super) fn preflight() -> PreflightReport {
    let (_conn, _registry_id, globals, outputs) = match discover_session(Duration::from_secs(2)) {
        Ok(res) => res,
        Err(e) => {
            return PreflightReport {
                platform: "linux".to_string(),
                backend: "wlroots-wayland".to_string(),
                available: false,
                permissions_ok: false,
                screen_recording: None,
                accessibility: None,
                displays: Vec::new(),
                message: format!("Could not connect to Wayland compositor: {e}"),
                guidance: vec![
                    "Verify WAYLAND_DISPLAY and XDG_RUNTIME_DIR are exported to the ACE daemon."
                        .to_string(),
                ],
            };
        }
    };

    let has = |iface: &str| globals.iter().any(|g| g.interface == iface);
    let has_shm = has("wl_shm");
    let has_seat = has("wl_seat");
    let has_screencopy = has("zwlr_screencopy_manager_v1");
    let has_vptr = has("zwlr_virtual_pointer_manager_v1");
    let has_vkbd = has("zwp_virtual_keyboard_manager_v1");

    let displays: Vec<DisplayInfo> = outputs
        .iter()
        .enumerate()
        .map(|(i, o)| o.info(i == 0))
        .collect();

    let mut missing = Vec::new();
    if !has_shm {
        missing.push("wl_shm");
    }
    if !has_seat {
        missing.push("wl_seat");
    }
    if !has_screencopy {
        missing.push("zwlr_screencopy_manager_v1");
    }
    if !has_vptr {
        missing.push("zwlr_virtual_pointer_manager_v1");
    }
    if !has_vkbd {
        missing.push("zwp_virtual_keyboard_manager_v1");
    }

    if missing.is_empty() && !displays.is_empty() {
        PreflightReport {
            platform: "linux".to_string(),
            backend: "wlroots-wayland".to_string(),
            available: true,
            permissions_ok: true,
            screen_recording: Some(true),
            accessibility: Some(true),
            displays,
            message:
                "Native wlroots Wayland capture and virtual input ready (zero external daemon)."
                    .to_string(),
            guidance: Vec::new(),
        }
    } else if displays.is_empty() {
        PreflightReport {
            platform: "linux".to_string(),
            backend: "wlroots-wayland".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: Some(false),
            accessibility: Some(false),
            displays,
            message: "Wayland compositor reported no active displays (wl_output).".to_string(),
            guidance: vec!["Unlock or connect a display and re-check.".to_string()],
        }
    } else {
        PreflightReport {
            platform: "linux".to_string(),
            backend: "wlroots-wayland".to_string(),
            available: false,
            permissions_ok: false,
            screen_recording: Some(has_screencopy),
            accessibility: Some(has_vptr && has_vkbd),
            displays,
            message: format!(
                "Wayland compositor is missing required protocols: {}",
                missing.join(", ")
            ),
            guidance: vec![
                "Native Linux Wayland handoff requires a wlroots compositor (Hyprland, Sway, River, LabWC) exposing screencopy and virtual pointer/keyboard protocols."
                    .to_string(),
            ],
        }
    }
}

struct Inner {
    conn: WaylandConn,
    started_at: Instant,
    shm_id: u32,
    seat_id: u32,
    screencopy_mgr_id: u32,
    screencopy_ver: u32,
    vptr_mgr_id: u32,
    vptr_mgr_ver: u32,
    vptr_id: u32,
    vkbd_mgr_id: u32,
    vkbd_id: Option<u32>,
    outputs: Vec<OutputEntry>,
    active_output_idx: usize,
    shm_buf: Option<ShmBuffer>,
    active_mods: u32,
    pressed_buttons: Vec<u32>,
}

pub(super) struct WaylandBackend {
    inner: Mutex<Inner>,
}

impl WaylandBackend {
    pub(super) fn open(preferred_display: Option<&str>) -> Result<Self> {
        let (mut conn, registry_id, globals, outputs) = discover_session(Duration::from_secs(4))?;
        ensure!(!outputs.is_empty(), "No active Wayland outputs detected");

        let find_global = |iface: &str| -> Result<Global> {
            globals
                .iter()
                .find(|g| g.interface == iface)
                .cloned()
                .ok_or_else(|| anyhow!("Wayland compositor does not expose {iface}"))
        };

        let shm_g = find_global("wl_shm")?;
        let seat_g = find_global("wl_seat")?;
        let sc_g = find_global("zwlr_screencopy_manager_v1")?;
        let vp_g = find_global("zwlr_virtual_pointer_manager_v1")?;
        let vk_g = find_global("zwp_virtual_keyboard_manager_v1")?;

        let shm_id = conn.bind(registry_id, &shm_g, 1)?;
        let seat_id = conn.bind(registry_id, &seat_g, 1)?;
        let screencopy_ver = sc_g.version.min(3);
        let screencopy_mgr_id = conn.bind(registry_id, &sc_g, screencopy_ver)?;
        let vptr_mgr_ver = vp_g.version.min(2);
        let vptr_mgr_id = conn.bind(registry_id, &vp_g, vptr_mgr_ver)?;
        let vkbd_mgr_id = conn.bind(registry_id, &vk_g, 1)?;

        let active_output_idx = preferred_display
            .and_then(|wanted| {
                outputs
                    .iter()
                    .enumerate()
                    .position(|(i, o)| o.info(i == 0).id == wanted)
            })
            .unwrap_or(0);

        let vptr_id = create_virtual_pointer(
            &mut conn,
            vptr_mgr_id,
            vptr_mgr_ver,
            seat_id,
            outputs[active_output_idx].wl_output_id,
        )?;
        conn.roundtrip(|_| {})?;

        Ok(Self {
            inner: Mutex::new(Inner {
                conn,
                started_at: Instant::now(),
                shm_id,
                seat_id,
                screencopy_mgr_id,
                screencopy_ver,
                vptr_mgr_id,
                vptr_mgr_ver,
                vptr_id,
                vkbd_mgr_id,
                vkbd_id: None,
                outputs,
                active_output_idx,
                shm_buf: None,
                active_mods: 0,
                pressed_buttons: Vec::new(),
            }),
        })
    }
}

fn create_virtual_pointer(
    conn: &mut WaylandConn,
    mgr_id: u32,
    mgr_ver: u32,
    seat_id: u32,
    output_id: u32,
) -> Result<u32> {
    let vptr_id = conn.alloc_id();
    let mut payload = Vec::new();
    if mgr_ver >= 2 {
        // create_virtual_pointer_with_output(seat, output, id)
        push_u32(&mut payload, seat_id);
        push_u32(&mut payload, output_id);
        push_u32(&mut payload, vptr_id);
        conn.send_msg(mgr_id, 2, &payload, None)?;
    } else {
        // create_virtual_pointer(seat, id)
        push_u32(&mut payload, seat_id);
        push_u32(&mut payload, vptr_id);
        conn.send_msg(mgr_id, 0, &payload, None)?;
    }
    Ok(vptr_id)
}

fn create_virtual_keyboard(conn: &mut WaylandConn, mgr_id: u32, seat_id: u32) -> Result<u32> {
    let vkbd_id = conn.alloc_id();
    let mut payload = Vec::new();
    push_u32(&mut payload, seat_id);
    push_u32(&mut payload, vkbd_id);
    conn.send_msg(mgr_id, 0, &payload, None)?;

    // Upload a self-contained US-QWERTY XKB keymap covering printable ASCII +
    // navigation/editing/function/modifier keys.
    let keymap_bytes = US_XKB_KEYMAP.as_bytes();
    let total_size = keymap_bytes.len() + 1; // include trailing NUL
    let fd = create_memfd("ace-xkb-keymap", total_size)?;
    let written = unsafe {
        libc::pwrite(
            fd.as_raw_fd(),
            keymap_bytes.as_ptr() as *const libc::c_void,
            keymap_bytes.len(),
            0,
        )
    };
    ensure!(
        written == keymap_bytes.len() as isize,
        "Failed to write XKB keymap to memfd"
    );
    let mut km_payload = Vec::new();
    push_u32(&mut km_payload, 1); // WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1
    push_u32(&mut km_payload, total_size as u32);
    conn.send_msg(vkbd_id, 0, &km_payload, Some(fd.as_raw_fd()))?;
    Ok(vkbd_id)
}

impl Inner {
    fn timestamp_ms(&self) -> u32 {
        self.started_at.elapsed().as_millis() as u32
    }

    fn display_list(&self) -> Vec<DisplayInfo> {
        self.outputs
            .iter()
            .enumerate()
            .map(|(i, o)| o.info(i == 0))
            .collect()
    }

    fn switch_output_if_needed(&mut self, wanted: Option<&str>) -> Result<()> {
        let Some(wanted) = wanted else {
            return Ok(());
        };
        if let Some(idx) = self
            .outputs
            .iter()
            .enumerate()
            .position(|(i, o)| o.info(i == 0).id == wanted)
            && idx != self.active_output_idx
        {
            self.active_output_idx = idx;
            // Re-bind the virtual pointer to the newly selected output if v2 is supported.
            if self.vptr_mgr_ver >= 2 {
                let _ = self.conn.send_msg(self.vptr_id, 8, &[], None);
                self.vptr_id = create_virtual_pointer(
                    &mut self.conn,
                    self.vptr_mgr_id,
                    self.vptr_mgr_ver,
                    self.seat_id,
                    self.outputs[idx].wl_output_id,
                )?;
            }
        }
        Ok(())
    }

    fn capture_once(&mut self, req: &FrameRequest) -> Result<CapturedFrame> {
        self.switch_output_if_needed(req.display_id.as_deref())?;
        let out = self.outputs[self.active_output_idx].clone();
        let disp_info = out.info(self.active_output_idx == 0);

        let frame_id = self.conn.alloc_id();
        let mut cap_payload = Vec::new();
        push_u32(&mut cap_payload, frame_id);
        push_i32(&mut cap_payload, 1); // overlay_cursor = true
        push_u32(&mut cap_payload, out.wl_output_id);
        self.conn
            .send_msg(self.screencopy_mgr_id, 0, &cap_payload, None)?;

        let mut chosen_buf: Option<(u32, u32, u32, u32)> = None;
        let mut y_invert = false;
        let mut copy_sent = false;
        let mut ready = false;
        let mut failed = false;

        let start = Instant::now();
        while !ready && !failed {
            ensure!(
                start.elapsed() < Duration::from_secs(4),
                "Timed out waiting for Wayland screencopy frame"
            );
            let ev = self.conn.next_event()?;
            if ev.object_id != frame_id {
                continue;
            }
            let mut p = Parser::new(&ev.payload);
            match ev.opcode {
                0 => {
                    // buffer(format, width, height, stride)
                    if let (Some(fmt), Some(w), Some(h), Some(stride)) =
                        (p.u32(), p.u32(), p.u32(), p.u32())
                    {
                        // Prefer standard 8-bit formats if compositor advertises multiple.
                        let replace = match chosen_buf {
                            None => true,
                            Some((prev_fmt, _, _, _)) => {
                                !is_preferred_shm_format(prev_fmt) && is_preferred_shm_format(fmt)
                            }
                        };
                        if replace {
                            chosen_buf = Some((fmt, w, h, stride));
                        }
                        if self.screencopy_ver < 3 && !copy_sent {
                            self.send_copy(frame_id, chosen_buf.unwrap())?;
                            copy_sent = true;
                        }
                    }
                }
                1 => {
                    if let Some(flags) = p.u32() {
                        y_invert = (flags & 1) != 0;
                    }
                }
                2 => {
                    ready = true;
                }
                3 => {
                    failed = true;
                }
                6 => {
                    // buffer_done (v3)
                    if !copy_sent {
                        let spec = chosen_buf.ok_or_else(|| {
                            anyhow!("Compositor offered no SHM screencopy format")
                        })?;
                        self.send_copy(frame_id, spec)?;
                        copy_sent = true;
                    }
                }
                _ => {}
            }
        }

        // Destroy the one-shot frame object.
        let _ = self.conn.send_msg(frame_id, 1, &[], None);
        ensure!(!failed, "Wayland screencopy capture failed");

        let shm = self
            .shm_buf
            .as_ref()
            .ok_or_else(|| anyhow!("Missing Wayland SHM buffer after capture"))?;
        let (max_w, max_h, quality, max_bytes) = if req.low_data {
            (720u32, 720u32, 46u8, 96 * 1024)
        } else {
            (1280u32, 1280u32, 68u8, 256 * 1024)
        };
        let (rgb, out_w, out_h) = decode_wayland_buffer_to_rgb(
            shm.bytes(),
            shm.width,
            shm.height,
            shm.stride as usize,
            shm.format,
            y_invert,
            max_w,
            max_h,
        )?;
        let hash = jpeg::frame_hash(&rgb, out_w, out_h);
        let bytes = jpeg::encode_rgb_budgeted(&rgb, out_w, out_h, quality, max_bytes)?;

        Ok(CapturedFrame {
            jpeg: bytes,
            width: out_w,
            height: out_h,
            source_width: disp_info.width,
            source_height: disp_info.height,
            display_id: disp_info.id,
            displays: self.display_list(),
            hash,
        })
    }

    fn send_copy(&mut self, frame_id: u32, spec: (u32, u32, u32, u32)) -> Result<()> {
        let (format, width, height, stride) = spec;
        let reuse = self.shm_buf.as_ref().is_some_and(|b| {
            b.format == format && b.width == width && b.height == height && b.stride == stride
        });
        if !reuse {
            if let Some(old) = self.shm_buf.take() {
                old.destroy(&mut self.conn);
            }
            self.shm_buf = Some(ShmBuffer::create(
                &mut self.conn,
                self.shm_id,
                width,
                height,
                stride,
                format,
            )?);
        }
        let buf_id = self.shm_buf.as_ref().unwrap().buffer_id;
        self.conn.send_msg(frame_id, 0, &buf_id.to_ne_bytes(), None)
    }

    fn pointer_motion_abs(&mut self, x: f32, y: f32) -> Result<()> {
        let out = &self.outputs[self.active_output_idx];
        let extent_x = out.logical_width.max(out.width).max(1);
        let extent_y = out.logical_height.max(out.height).max(1);
        let px = (x.clamp(0.0, 1.0) * (extent_x.saturating_sub(1) as f32)).round() as u32;
        let py = (y.clamp(0.0, 1.0) * (extent_y.saturating_sub(1) as f32)).round() as u32;
        let mut payload = Vec::new();
        push_u32(&mut payload, self.timestamp_ms());
        push_u32(&mut payload, px);
        push_u32(&mut payload, py);
        push_u32(&mut payload, extent_x);
        push_u32(&mut payload, extent_y);
        self.conn.send_msg(self.vptr_id, 1, &payload, None)
    }

    fn pointer_button(&mut self, button: MouseButton, pressed: bool) -> Result<()> {
        let code = match button {
            MouseButton::Left => BTN_LEFT,
            MouseButton::Right => BTN_RIGHT,
            MouseButton::Middle => BTN_MIDDLE,
        };
        if pressed {
            if !self.pressed_buttons.contains(&code) {
                self.pressed_buttons.push(code);
            }
        } else {
            self.pressed_buttons.retain(|&b| b != code);
        }
        let mut payload = Vec::new();
        push_u32(&mut payload, self.timestamp_ms());
        push_u32(&mut payload, code);
        push_u32(&mut payload, u32::from(pressed));
        self.conn.send_msg(self.vptr_id, 2, &payload, None)
    }

    fn pointer_frame(&mut self) -> Result<()> {
        self.conn.send_msg(self.vptr_id, 4, &[], None)
    }

    fn pointer_scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        let t = self.timestamp_ms();
        // axis_source = WHEEL (0)
        self.conn
            .send_msg(self.vptr_id, 5, &0u32.to_ne_bytes(), None)?;
        if dy != 0 {
            let steps = (dy as f64 / 60.0).clamp(-10.0, 10.0);
            let discrete = if steps > 0.0 {
                steps.ceil() as i32
            } else {
                steps.floor() as i32
            };
            let mut payload = Vec::new();
            push_u32(&mut payload, t);
            push_u32(&mut payload, 0); // vertical
            push_fixed(&mut payload, (dy as f64 / 6.0).clamp(-150.0, 150.0));
            push_i32(&mut payload, discrete);
            self.conn.send_msg(self.vptr_id, 7, &payload, None)?;
        }
        if dx != 0 {
            let steps = (dx as f64 / 60.0).clamp(-10.0, 10.0);
            let discrete = if steps > 0.0 {
                steps.ceil() as i32
            } else {
                steps.floor() as i32
            };
            let mut payload = Vec::new();
            push_u32(&mut payload, t);
            push_u32(&mut payload, 1); // horizontal
            push_fixed(&mut payload, (dx as f64 / 6.0).clamp(-150.0, 150.0));
            push_i32(&mut payload, discrete);
            self.conn.send_msg(self.vptr_id, 7, &payload, None)?;
        }
        self.pointer_frame()
    }

    fn ensure_virtual_keyboard(&mut self) -> Result<u32> {
        if let Some(id) = self.vkbd_id {
            return Ok(id);
        }
        let id = create_virtual_keyboard(&mut self.conn, self.vkbd_mgr_id, self.seat_id)?;
        self.conn.roundtrip(|_| {})?;
        self.vkbd_id = Some(id);
        Ok(id)
    }

    fn set_modifiers(&mut self, mods: u32) -> Result<()> {
        if self.active_mods == mods {
            return Ok(());
        }
        let vkbd_id = self.ensure_virtual_keyboard()?;
        self.active_mods = mods;
        let mut payload = Vec::new();
        push_u32(&mut payload, mods);
        push_u32(&mut payload, 0);
        push_u32(&mut payload, 0);
        push_u32(&mut payload, 0);
        self.conn.send_msg(vkbd_id, 2, &payload, None)
    }

    fn tap_key(&mut self, evdev_key: u32, mods: u32) -> Result<()> {
        let vkbd_id = self.ensure_virtual_keyboard()?;
        self.set_modifiers(mods)?;
        let t = self.timestamp_ms();
        let mut down = Vec::new();
        push_u32(&mut down, t);
        push_u32(&mut down, evdev_key);
        push_u32(&mut down, 1);
        self.conn.send_msg(vkbd_id, 1, &down, None)?;

        let mut up = Vec::new();
        push_u32(&mut up, self.timestamp_ms());
        push_u32(&mut up, evdev_key);
        push_u32(&mut up, 0);
        self.conn.send_msg(vkbd_id, 1, &up, None)?;

        if mods != 0 {
            self.set_modifiers(0)?;
        }
        Ok(())
    }

    fn release_all(&mut self) {
        let buttons = std::mem::take(&mut self.pressed_buttons);
        for code in buttons {
            let mut payload = Vec::new();
            push_u32(&mut payload, self.timestamp_ms());
            push_u32(&mut payload, code);
            push_u32(&mut payload, 0);
            let _ = self.conn.send_msg(self.vptr_id, 2, &payload, None);
            let _ = self.pointer_frame();
        }
        if self.vkbd_id.is_some() {
            let _ = self.set_modifiers(0);
        }
    }
}

impl HandoffBackend for WaylandBackend {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.inner.lock().display_list()
    }

    fn capture(&self, req: &FrameRequest) -> Result<CapturedFrame> {
        self.inner.lock().capture_once(req)
    }

    fn send_input(&self, event: InputEvent) -> Result<()> {
        let mut st = self.inner.lock();
        match event {
            InputEvent::PointerMove { x, y } => {
                st.pointer_motion_abs(x, y)?;
                st.pointer_frame()?;
            }
            InputEvent::PointerDown { x, y, button } => {
                st.pointer_motion_abs(x, y)?;
                st.pointer_button(button, true)?;
                st.pointer_frame()?;
            }
            InputEvent::PointerUp { x, y, button } => {
                st.pointer_motion_abs(x, y)?;
                st.pointer_button(button, false)?;
                st.pointer_frame()?;
            }
            InputEvent::Click {
                x,
                y,
                button,
                double,
            } => {
                st.pointer_motion_abs(x, y)?;
                st.pointer_frame()?;
                let taps = if double { 2 } else { 1 };
                for i in 0..taps {
                    st.pointer_button(button, true)?;
                    st.pointer_frame()?;
                    std::thread::sleep(Duration::from_millis(12));
                    st.pointer_button(button, false)?;
                    st.pointer_frame()?;
                    if i + 1 < taps {
                        std::thread::sleep(Duration::from_millis(35));
                    }
                }
            }
            InputEvent::Scroll { x, y, dx, dy } => {
                st.pointer_motion_abs(x, y)?;
                st.pointer_scroll(dx, dy)?;
            }
            InputEvent::Text { text } => {
                for ch in text.chars() {
                    if let Some((code, shift)) = ascii_to_evdev(ch) {
                        st.tap_key(code, if shift { MOD_SHIFT } else { 0 })?;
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
                let mut mods = 0u32;
                if shift {
                    mods |= MOD_SHIFT;
                }
                if ctrl {
                    mods |= MOD_CTRL;
                }
                if alt {
                    mods |= MOD_ALT;
                }
                if meta {
                    mods |= MOD_META;
                }
                if let Some((code, implied_shift)) = key_name_to_evdev(&key) {
                    if implied_shift {
                        mods |= MOD_SHIFT;
                    }
                    st.tap_key(code, mods)?;
                }
            }
        }
        Ok(())
    }

    fn shutdown(&self) {
        let mut st = self.inner.lock();
        st.release_all();
        let vptr_id = st.vptr_id;
        let vkbd_id = st.vkbd_id.take();
        if let Some(buf) = st.shm_buf.take() {
            buf.destroy(&mut st.conn);
        }
        let _ = st.conn.send_msg(vptr_id, 8, &[], None);
        if let Some(id) = vkbd_id {
            let _ = st.conn.send_msg(id, 3, &[], None);
        }
    }
}

fn is_preferred_shm_format(fmt: u32) -> bool {
    matches!(
        fmt,
        WL_SHM_FORMAT_XRGB8888 | WL_SHM_FORMAT_ARGB8888 | DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_wayland_buffer_to_rgb(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    format: u32,
    y_invert: bool,
    max_w: u32,
    max_h: u32,
) -> Result<(Vec<u8>, u32, u32)> {
    match format {
        WL_SHM_FORMAT_ARGB8888 | WL_SHM_FORMAT_XRGB8888 => jpeg::downscale_to_rgb(
            src,
            width,
            height,
            stride,
            PixelFormat::Bgra32,
            y_invert,
            max_w,
            max_h,
        ),
        DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => jpeg::downscale_to_rgb(
            src,
            width,
            height,
            stride,
            PixelFormat::Rgba32,
            y_invert,
            max_w,
            max_h,
        ),
        DRM_FORMAT_RGBX8888 | DRM_FORMAT_RGBA8888 => jpeg::downscale_to_rgb(
            src,
            width,
            height,
            stride,
            PixelFormat::Abgr32,
            y_invert,
            max_w,
            max_h,
        ),
        DRM_FORMAT_BGRX8888 | DRM_FORMAT_BGRA8888 => jpeg::downscale_to_rgb(
            src,
            width,
            height,
            stride,
            PixelFormat::Argb32,
            y_invert,
            max_w,
            max_h,
        ),
        DRM_FORMAT_RGB888 => jpeg::downscale_to_rgb(
            src,
            width,
            height,
            stride,
            PixelFormat::Bgr24,
            y_invert,
            max_w,
            max_h,
        ),
        DRM_FORMAT_BGR888 => jpeg::downscale_to_rgb(
            src,
            width,
            height,
            stride,
            PixelFormat::Rgb24,
            y_invert,
            max_w,
            max_h,
        ),
        DRM_FORMAT_XRGB2101010
        | DRM_FORMAT_ARGB2101010
        | DRM_FORMAT_XBGR2101010
        | DRM_FORMAT_ABGR2101010 => {
            // Unpack 10-bit HDR packed pixels into 8-bit RGB24, then downscale.
            let is_xbgr = matches!(format, DRM_FORMAT_XBGR2101010 | DRM_FORMAT_ABGR2101010);
            let sw = width as usize;
            let sh = height as usize;
            ensure!(
                stride >= sw * 4 && src.len() >= stride * sh,
                "Short 10-bit SHM buffer"
            );
            let mut rgb24 = vec![0u8; sw * sh * 3];
            for y in 0..sh {
                let row = &src[y * stride..y * stride + sw * 4];
                let dst = &mut rgb24[y * sw * 3..(y + 1) * sw * 3];
                for x in 0..sw {
                    let px = u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
                    let c0 = ((px >> 22) & 0xFF) as u8;
                    let c1 = ((px >> 12) & 0xFF) as u8;
                    let c2 = ((px >> 2) & 0xFF) as u8;
                    let (r, g, b) = if is_xbgr { (c2, c1, c0) } else { (c0, c1, c2) };
                    dst[x * 3] = r;
                    dst[x * 3 + 1] = g;
                    dst[x * 3 + 2] = b;
                }
            }
            jpeg::downscale_to_rgb(
                &rgb24,
                width,
                height,
                sw * 3,
                PixelFormat::Rgb24,
                y_invert,
                max_w,
                max_h,
            )
        }
        other => bail!("Unsupported Wayland SHM pixel format 0x{other:08x}"),
    }
}

fn key_name_to_evdev(key: &str) -> Option<(u32, bool)> {
    let special = match key {
        "Escape" => Some(1),
        "Backspace" => Some(14),
        "Tab" => Some(15),
        "Enter" => Some(28),
        "Space" => Some(57),
        "F1" => Some(59),
        "F2" => Some(60),
        "F3" => Some(61),
        "F4" => Some(62),
        "F5" => Some(63),
        "F6" => Some(64),
        "F7" => Some(65),
        "F8" => Some(66),
        "F9" => Some(67),
        "F10" => Some(68),
        "F11" => Some(87),
        "F12" => Some(88),
        "Home" => Some(102),
        "ArrowUp" => Some(103),
        "PageUp" => Some(104),
        "ArrowLeft" => Some(105),
        "ArrowRight" => Some(106),
        "End" => Some(107),
        "ArrowDown" => Some(108),
        "PageDown" => Some(109),
        "Delete" => Some(111),
        _ => None,
    };
    if let Some(code) = special {
        return Some((code, false));
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    ascii_to_evdev(ch)
}

fn ascii_to_evdev(ch: char) -> Option<(u32, bool)> {
    match ch {
        '\n' | '\r' => Some((28, false)),
        '\t' => Some((15, false)),
        ' ' => Some((57, false)),
        '1' => Some((2, false)),
        '!' => Some((2, true)),
        '2' => Some((3, false)),
        '@' => Some((3, true)),
        '3' => Some((4, false)),
        '#' => Some((4, true)),
        '4' => Some((5, false)),
        '$' => Some((5, true)),
        '5' => Some((6, false)),
        '%' => Some((6, true)),
        '6' => Some((7, false)),
        '^' => Some((7, true)),
        '7' => Some((8, false)),
        '&' => Some((8, true)),
        '8' => Some((9, false)),
        '*' => Some((9, true)),
        '9' => Some((10, false)),
        '(' => Some((10, true)),
        '0' => Some((11, false)),
        ')' => Some((11, true)),
        '-' => Some((12, false)),
        '_' => Some((12, true)),
        '=' => Some((13, false)),
        '+' => Some((13, true)),
        'q' => Some((16, false)),
        'Q' => Some((16, true)),
        'w' => Some((17, false)),
        'W' => Some((17, true)),
        'e' => Some((18, false)),
        'E' => Some((18, true)),
        'r' => Some((19, false)),
        'R' => Some((19, true)),
        't' => Some((20, false)),
        'T' => Some((20, true)),
        'y' => Some((21, false)),
        'Y' => Some((21, true)),
        'u' => Some((22, false)),
        'U' => Some((22, true)),
        'i' => Some((23, false)),
        'I' => Some((23, true)),
        'o' => Some((24, false)),
        'O' => Some((24, true)),
        'p' => Some((25, false)),
        'P' => Some((25, true)),
        '[' => Some((26, false)),
        '{' => Some((26, true)),
        ']' => Some((27, false)),
        '}' => Some((27, true)),
        'a' => Some((30, false)),
        'A' => Some((30, true)),
        's' => Some((31, false)),
        'S' => Some((31, true)),
        'd' => Some((32, false)),
        'D' => Some((32, true)),
        'f' => Some((33, false)),
        'F' => Some((33, true)),
        'g' => Some((34, false)),
        'G' => Some((34, true)),
        'h' => Some((35, false)),
        'H' => Some((35, true)),
        'j' => Some((36, false)),
        'J' => Some((36, true)),
        'k' => Some((37, false)),
        'K' => Some((37, true)),
        'l' => Some((38, false)),
        'L' => Some((38, true)),
        ';' => Some((39, false)),
        ':' => Some((39, true)),
        '\'' => Some((40, false)),
        '"' => Some((40, true)),
        '`' => Some((41, false)),
        '~' => Some((41, true)),
        '\\' => Some((43, false)),
        '|' => Some((43, true)),
        'z' => Some((44, false)),
        'Z' => Some((44, true)),
        'x' => Some((45, false)),
        'X' => Some((45, true)),
        'c' => Some((46, false)),
        'C' => Some((46, true)),
        'v' => Some((47, false)),
        'V' => Some((47, true)),
        'b' => Some((48, false)),
        'B' => Some((48, true)),
        'n' => Some((49, false)),
        'N' => Some((49, true)),
        'm' => Some((50, false)),
        'M' => Some((50, true)),
        ',' => Some((51, false)),
        '<' => Some((51, true)),
        '.' => Some((52, false)),
        '>' => Some((52, true)),
        '/' => Some((53, false)),
        '?' => Some((53, true)),
        _ => None,
    }
}

/// Self-contained US-QWERTY XKB keymap (evdev keycode + 8) uploaded once per
/// virtual keyboard session. Includes all four canonical XKB key types and
/// standard indicator maps so XWayland (`xkbcomp` + `XkbGetIndicatorMap`) never
/// encounters missing indicator tables or duplicate virtual-modifier warnings.
const US_XKB_KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "evdev" {
    minimum = 8;
    maximum = 255;
    <ESC>  = 9;
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AE11> = 20; <AE12> = 21; <BKSP> = 22; <TAB>  = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AD11> = 34; <AD12> = 35; <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
    <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
    <AC11> = 48; <TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
    <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
    <LALT> = 64; <SPCE> = 65; <CAPS> = 66;
    <FK01> = 67; <FK02> = 68; <FK03> = 69; <FK04> = 70; <FK05> = 71;
    <FK06> = 72; <FK07> = 73; <FK08> = 74; <FK09> = 75; <FK10> = 76;
    <NMLK> = 77; <SCLK> = 78;
    <FK11> = 95; <FK12> = 96;
    <HOME> = 110; <UP>   = 111; <PGUP> = 112; <LEFT> = 113;
    <RGHT> = 114; <END>  = 115; <DOWN> = 116; <PGDN> = 117;
    <DELE> = 119; <LWIN> = 133;
    indicator 1 = "Caps Lock";
    indicator 2 = "Num Lock";
    indicator 3 = "Scroll Lock";
};
xkb_types "complete" {
    virtual_modifiers NumLock, Alt, Super;
    type "ONE_LEVEL" {
        modifiers = none;
        level_name[Level1] = "Any";
    };
    type "TWO_LEVEL" {
        modifiers = Shift;
        map[Shift] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
    };
    type "ALPHABETIC" {
        modifiers = Shift+Lock;
        map[Shift] = Level2;
        map[Lock] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Caps";
    };
    type "KEYPAD" {
        modifiers = Shift+NumLock;
        map[Shift] = Level2;
        map[NumLock] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Number";
    };
};
xkb_compatibility "complete" {
    virtual_modifiers NumLock, Alt, Super;
    interpret.useModMapMods = AnyLevel;
    interpret.repeat = False;
    interpret Shift_L   { action = SetMods(modifiers=Shift); };
    interpret Control_L { action = SetMods(modifiers=Control); };
    interpret Caps_Lock { action = LockMods(modifiers=Lock); };
    interpret Num_Lock  { virtualModifier = NumLock; action = LockMods(modifiers=NumLock); };
    interpret Alt_L     { virtualModifier = Alt; action = SetMods(modifiers=Alt); };
    interpret Super_L   { virtualModifier = Super; action = SetMods(modifiers=Super); };
    indicator "Caps Lock" {
        whichModState = locked;
        modifiers = Lock;
    };
    indicator "Num Lock" {
        whichModState = locked;
        modifiers = NumLock;
    };
    indicator "Scroll Lock" {
        whichModState = locked;
        modifiers = Mod3;
    };
};
xkb_symbols "us" {
    key <ESC>  { [ Escape ] };
    key <AE01> { [ 1, exclam ] };
    key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] };
    key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };
    key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };
    key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };
    key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] };
    key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] };
    key <TAB>  { [ Tab ] };
    key <AD01> { [ q, Q ] };
    key <AD02> { [ w, W ] };
    key <AD03> { [ e, E ] };
    key <AD04> { [ r, R ] };
    key <AD05> { [ t, T ] };
    key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] };
    key <AD08> { [ i, I ] };
    key <AD09> { [ o, O ] };
    key <AD10> { [ p, P ] };
    key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] };
    key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <AC01> { [ a, A ] };
    key <AC02> { [ s, S ] };
    key <AC03> { [ d, D ] };
    key <AC04> { [ f, F ] };
    key <AC05> { [ g, G ] };
    key <AC06> { [ h, H ] };
    key <AC07> { [ j, J ] };
    key <AC08> { [ k, K ] };
    key <AC09> { [ l, L ] };
    key <AC10> { [ semicolon, colon ] };
    key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] };
    key <LFSH> { [ Shift_L ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] };
    key <AB02> { [ x, X ] };
    key <AB03> { [ c, C ] };
    key <AB04> { [ v, V ] };
    key <AB05> { [ b, B ] };
    key <AB06> { [ n, N ] };
    key <AB07> { [ m, M ] };
    key <AB08> { [ comma, less ] };
    key <AB09> { [ period, greater ] };
    key <AB10> { [ slash, question ] };
    key <LALT> { [ Alt_L ] };
    key <SPCE> { [ space ] };
    key <CAPS> { [ Caps_Lock ] };
    key <FK01> { [ F1 ] };  key <FK02> { [ F2 ] };
    key <FK03> { [ F3 ] };  key <FK04> { [ F4 ] };
    key <FK05> { [ F5 ] };  key <FK06> { [ F6 ] };
    key <FK07> { [ F7 ] };  key <FK08> { [ F8 ] };
    key <FK09> { [ F9 ] };  key <FK10> { [ F10 ] };
    key <NMLK> { [ Num_Lock ] };
    key <SCLK> { [ Scroll_Lock ] };
    key <FK11> { [ F11 ] }; key <FK12> { [ F12 ] };
    key <HOME> { [ Home ] };
    key <UP>   { [ Up ] };
    key <PGUP> { [ Prior ] };
    key <LEFT> { [ Left ] };
    key <RGHT> { [ Right ] };
    key <END>  { [ End ] };
    key <DOWN> { [ Down ] };
    key <PGDN> { [ Next ] };
    key <DELE> { [ Delete ] };
    key <LWIN> { [ Super_L ] };
    modifier_map Shift   { <LFSH> };
    modifier_map Lock    { <CAPS> };
    modifier_map Control { <LCTL> };
    modifier_map Mod1    { <LALT> };
    modifier_map Mod2    { <NMLK> };
    modifier_map Mod3    { <SCLK> };
    modifier_map Mod4    { <LWIN> };
};
};
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn us_xkb_keymap_includes_canonical_types_and_indicators() {
        for required in [
            "indicator 1 = \"Caps Lock\";",
            "indicator 2 = \"Num Lock\";",
            "indicator 3 = \"Scroll Lock\";",
            "type \"ONE_LEVEL\"",
            "type \"TWO_LEVEL\"",
            "type \"ALPHABETIC\"",
            "type \"KEYPAD\"",
            "indicator \"Caps Lock\"",
            "indicator \"Num Lock\"",
            "indicator \"Scroll Lock\"",
        ] {
            assert!(
                US_XKB_KEYMAP.contains(required),
                "US_XKB_KEYMAP missing required XKB element: {required}"
            );
        }
    }

    #[test]
    #[ignore = "requires live wlroots Wayland session (Hyprland/Sway)"]
    fn live_wlroots_preflight_and_single_frame_capture() {
        let report = preflight();
        assert!(report.available, "preflight failed: {:?}", report);
        assert!(!report.displays.is_empty(), "expected at least one output");
        let backend = WaylandBackend::open(None).expect("open wlroots backend");
        let frame = backend
            .capture(&FrameRequest {
                display_id: None,
                low_data: false,
                refresh: true,
            })
            .expect("capture live Wayland screen frame");
        assert_eq!(&frame.jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(&frame.jpeg[frame.jpeg.len() - 2..], &[0xFF, 0xD9]);
        assert!(frame.width > 0 && frame.height > 0);
        assert!(frame.jpeg.len() > 1024);
        backend.shutdown();
    }
}
