//! C ABI exports (`libiscrcpy`) allowing Python, C/C++, C#, Electron, Tauri, Unity, or Unreal
//! to embed iOS screen mirroring and USB real-time control.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::sync::Arc;

use tokio::runtime::Runtime;

use crate::video::VideoBackendKind;
use crate::{Session, SessionConfig};

/// Opaque session handle exposed across the C ABI.
pub struct IscrcpyHandle {
    rt: Runtime,
    session: Option<Session>,
}

/// C-compatible video frame descriptor returned by [`iscrcpy_poll_frame_bgra`].
#[repr(C)]
pub struct IscrcpyFrameInfo {
    pub width: u32,
    pub height: u32,
    pub seq: u64,
    pub fps: f64,
    pub data_len: usize,
}

/// Enumerate connected iOS devices and return a heap-allocated JSON string.
/// Caller must free the returned string with [`iscrcpy_free_string`].
#[unsafe(no_mangle)]
pub extern "C" fn iscrcpy_list_devices_json() -> *mut c_char {
    let Ok(rt) = Runtime::new() else {
        return std::ptr::null_mut();
    };
    let json = match rt.block_on(crate::device::list_devices()) {
        Ok(devs) => serde_json::to_string(&devs).unwrap_or_else(|_| "[]".into()),
        Err(_) => "[]".into(),
    };
    CString::new(json)
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// Free a string previously returned by `iscrcpy_*` APIs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            let _ = CString::from_raw(ptr);
        }
    }
}

/// Connect to a USB iOS device and start mirroring + USB HID control.
///
/// - `udid`: Optional UTF-8 UDID string (`NULL` auto-selects first USB device).
/// - `video_mode`: `0=Auto(PureUSB)`, `1=CoreDevice(iOS 27+)`, `2=AirPlay`, `3=UsbAgent`, `4=Screenshot`, `5=QuickTime(PureUSB 60fps)`.
/// - `airplay_name`: Optional UTF-8 name (`NULL` defaults to `"iScrcpy"`).
/// - `auto_mirror`: non-zero to auto-trigger Control Center Screen Mirroring over USB HID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_connect(
    udid: *const c_char,
    video_mode: c_int,
    airplay_name: *const c_char,
    auto_mirror: c_int,
) -> *mut IscrcpyHandle {
    let Ok(rt) = Runtime::new() else {
        return std::ptr::null_mut();
    };
    let mut cfg = SessionConfig::default();
    if !udid.is_null() {
        if let Ok(s) = unsafe { CStr::from_ptr(udid) }.to_str() {
            if !s.is_empty() {
                cfg.udid = Some(s.to_string());
            }
        }
    }
    if !airplay_name.is_null() {
        if let Ok(s) = unsafe { CStr::from_ptr(airplay_name) }.to_str() {
            if !s.is_empty() {
                cfg.airplay_name = s.to_string();
            }
        }
    }
    cfg.video_backend = match video_mode {
        1 => VideoBackendKind::CoreDevice,
        2 => VideoBackendKind::AirPlay,
        3 => VideoBackendKind::UsbAgent,
        4 => VideoBackendKind::Screenshot,
        5 => VideoBackendKind::QuickTime,
        _ => VideoBackendKind::Auto,
    };
    cfg.auto_mirror = auto_mirror != 0;

    match rt.block_on(Session::start(cfg)) {
        Ok(session) => Box::into_raw(Box::new(IscrcpyHandle {
            rt,
            session: Some(session),
        })),
        Err(e) => {
            log::error!("iscrcpy_connect failed: {e}");
            std::ptr::null_mut()
        }
    }
}

/// Disconnect and free a session handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_disconnect(handle: *mut IscrcpyHandle) {
    if handle.is_null() {
        return;
    }
    let mut boxed = unsafe { Box::from_raw(handle) };
    if let Some(session) = boxed.session.take() {
        boxed.rt.block_on(session.stop());
    }
}

/// Send a normalized tap (`x, y` in `0.0..=1.0`). Returns `0` on success.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_tap(handle: *mut IscrcpyHandle, x: f32, y: f32) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.tap(x, y).is_ok() { 0 } else { -3 }
}

/// Send a normalized touch-down (`id` in `0..5`, `x, y` in `0.0..=1.0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_touch_down(
    handle: *mut IscrcpyHandle,
    id: u8,
    x: f32,
    y: f32,
) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.touch_down(id, x, y).is_ok() { 0 } else { -3 }
}

/// Send a normalized touch-move (`id` in `0..5`, `x, y` in `0.0..=1.0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_touch_move(
    handle: *mut IscrcpyHandle,
    id: u8,
    x: f32,
    y: f32,
) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.touch_move(id, x, y).is_ok() { 0 } else { -3 }
}

/// Send a normalized touch-up (`id` in `0..5`, `x, y` in `0.0..=1.0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_touch_up(
    handle: *mut IscrcpyHandle,
    id: u8,
    x: f32,
    y: f32,
) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.touch_up(id, x, y).is_ok() { 0 } else { -3 }
}

/// Send a smooth drag from `(x1, y1)` to `(x2, y2)` in normalized `0.0..=1.0` coordinates.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_drag(
    handle: *mut IscrcpyHandle,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    steps: u32,
    step_delay_ms: u64,
) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.drag(x1, y1, x2, y2, steps, step_delay_ms).is_ok() {
        0
    } else {
        -3
    }
}

/// Inject UTF-8 text (supports ASCII and Chinese/Unicode via Pasteboard + Cmd+V).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_input_text(
    handle: *mut IscrcpyHandle,
    text: *const c_char,
) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    if text.is_null() {
        return -1;
    }
    let Ok(s) = unsafe { CStr::from_ptr(text) }.to_str() else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.input_text(s).is_ok() { 0 } else { -3 }
}

/// Press Home (`Cmd+H` / bottom gesture).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_home(handle: *mut IscrcpyHandle) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.home().is_ok() { 0 } else { -3 }
}

/// Rotate the device 90 degrees (`clockwise != 0` rotates right).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_rotate(handle: *mut IscrcpyHandle, clockwise: c_int) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(ctrl) = h.session.as_ref().and_then(|s| s.control.as_ref()) else {
        return -2;
    };
    if ctrl.rotate(clockwise != 0).is_ok() {
        0
    } else {
        -3
    }
}

/// Poll the latest decoded video frame (if newer than `last_seq`) and copy tightly packed BGRA
/// pixels into `out_buf` (up to `out_cap` bytes).
///
/// Returns `1` when a new frame was written, `0` when no newer frame is ready, or negative on error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn iscrcpy_poll_frame_bgra(
    handle: *mut IscrcpyHandle,
    last_seq: u64,
    out_buf: *mut u8,
    out_cap: usize,
    out_info: *mut IscrcpyFrameInfo,
) -> c_int {
    let Some(h) = (unsafe { handle.as_ref() }) else {
        return -1;
    };
    let Some(sess) = h.session.as_ref() else {
        return -1;
    };
    let Some(frame) = sess.mailbox.take_if_newer(last_seq) else {
        return 0;
    };
    let bgra = frame.to_bgra();
    let stats = sess.mailbox.stats();
    if !out_info.is_null() {
        unsafe {
            *out_info = IscrcpyFrameInfo {
                width: frame.width,
                height: frame.height,
                seq: frame.seq,
                fps: stats.fps,
                data_len: bgra.len(),
            };
        }
    }
    if !out_buf.is_null() && out_cap >= bgra.len() {
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), out_buf, bgra.len());
        }
        1
    } else {
        -4
    }
}

/// Convenience helper for Rust tests: keep `Arc` usage clean.
#[allow(dead_code)]
fn _assert_send_sync() {
    fn check<T: Send + Sync>() {}
    check::<Arc<crate::video::FrameMailbox>>();
}
