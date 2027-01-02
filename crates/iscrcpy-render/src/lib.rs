//! Native Windows Direct3D 11 interactive mirror window for `iScrcpy`:
//! MuMu-style dark custom title bar, multi-device tabs, synchronized control, event-driven
//! zero-latency frame wake, key/mouse mapping, drag-and-drop, macro record/replay and hotkeys.

mod i18n_en;

#[cfg(windows)]
mod d3d11;
#[cfg(windows)]
mod overlay;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use iscrcpy_core::audio::AudioControl;
use iscrcpy_core::control::ControlHandle;
use iscrcpy_core::device::DisplayMetrics;
use iscrcpy_core::input_map::ResolvedKeymap;
use iscrcpy_core::recorder::Recorder;
use iscrcpy_core::t;
use iscrcpy_core::video::FrameMailbox;

/// Device target used by drag-and-drop IPA install (bridge address + UDID).
#[derive(Debug, Clone)]
pub struct TransferTarget {
    pub udid: String,
    pub bridge_addr: Arc<Mutex<Option<SocketAddr>>>,
}

/// Per-device tab data shared between the CLI session manager and the window.
#[derive(Clone)]
pub struct DeviceTab {
    pub title: String,
    pub detail: String,
    pub mailbox: Arc<FrameMailbox>,
    pub control: ControlHandle,
    pub recorder: Arc<Recorder>,
    pub audio: Option<AudioControl>,
    pub transfer: TransferTarget,
}

/// Configuration for the desktop viewer window.
#[derive(Clone)]
pub struct WindowConfig {
    pub title: String,
    pub initial_width: u32,
    pub initial_height: u32,
    pub initial_x: Option<i32>,
    pub initial_y: Option<i32>,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub borderless: bool,
    pub sharpen: f32,
    pub show_hud: bool,
    pub keymap: Option<ResolvedKeymap>,
    pub keymap_enabled: bool,
    pub keymap_overlay_visible: bool,
    pub sync_control: bool,
    pub audio_muted: bool,
    pub audio_volume: f32,
    pub screenshot_dir: PathBuf,
    pub record_dir: PathBuf,
    pub last_macro_path: Option<PathBuf>,
    pub tabs: Vec<DeviceTab>,
    pub shutdown: Arc<AtomicBool>,
}

impl WindowConfig {
    /// Compute a comfortable initial window size from display metrics.
    pub fn size_for_display(display: &DisplayMetrics) -> (u32, u32) {
        let aspect = (display.width.max(1) as f64) / (display.height.max(1) as f64);
        let h = 880u32;
        let w = ((h as f64) * aspect).round().clamp(380.0, 1500.0) as u32;
        (w, h)
    }
}

/// Window placement & persisted UI state returned when the window closes.
#[derive(Debug, Clone)]
pub struct WindowExit {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    pub fullscreen: bool,
    pub borderless: bool,
    pub always_on_top: bool,
    pub sharpen: f32,
    pub audio_muted: bool,
    pub audio_volume: f32,
    pub sync_control: bool,
    pub show_hud: bool,
    pub keymap_enabled: bool,
    pub keymap_overlay_visible: bool,
    pub last_macro_path: Option<PathBuf>,
}

#[cfg(windows)]
pub fn run_window(cfg: WindowConfig, rt_handle: tokio::runtime::Handle) -> Result<WindowExit, String> {
    iscrcpy_core::i18n::register(crate::i18n_en::RENDER_EN);

    use std::cell::{Cell, RefCell};

    use iscrcpy_core::control::{ControlCommand, NormPoint};
    use iscrcpy_core::input_map::ResolvedBinding;
    use iscrcpy_core::macro_tool::{replay_macro, MacroFile, MacroRecorder};
    use iscrcpy_core::keymap::windows_vk_to_hid;
    use windows::Win32::Foundation::{
        HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, HBRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow,
        ValidateRect,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey, VK_CONTROL,
        VK_MENU, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_DBLCLKS, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
        DispatchMessageW, GWLP_USERDATA, GWL_STYLE, GetClientRect, GetWindowLongPtrW,
        GetWindowRect, HTCAPTION, HTCLIENT, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT,
        HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, IsZoomed, LoadCursorW, MINMAXINFO, MSG,
        MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
        QS_ALLINPUT, RegisterClassW, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
        SWP_SHOWWINDOW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
        ShowWindow, TranslateMessage, WINDOW_STYLE, WM_APP, WM_CAPTURECHANGED,
        WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ERASEBKGND, WM_GETMINMAXINFO,
        WM_HOTKEY, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
        WM_NCLBUTTONDBLCLK,
        WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE,
        WM_NCHITTEST, WM_NCMOUSEMOVE, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE, WM_SYSKEYDOWN,
        WM_SYSKEYUP, WNDCLASSW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP,
        WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE, NCCALCSIZE_PARAMS, SIZE_MINIMIZED,
    };
    use windows::core::PCWSTR;

    use d3d11::{D3D11Renderer, ScaleMode};
    use overlay::{Action, HitRegion, MenuAction, OverlayModel, OverlayRenderer, TabBadge};

    const CF_UNICODETEXT: u32 = 13;
    const CF_DIB: u32 = 8;
    const WM_APP_TOAST: u32 = WM_APP + 1;
    const HOTKEY_BOSS: i32 = 1;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_NOREPEAT: u32 = 0x4000;

    type NormPointAlias = NormPoint;

    // ---------------- clipboard helpers ----------------

    fn read_win_clipboard() -> Option<String> {
        unsafe {
            if OpenClipboard(None).is_err() {
                return None;
            }
            let out = (|| {
                let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
                let ptr =
                    GlobalLock(windows::Win32::Foundation::HGLOBAL(handle.0)) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(windows::Win32::Foundation::HGLOBAL(handle.0));
                Some(text)
            })();
            let _ = CloseClipboard();
            out
        }
    }

    fn write_win_clipboard(text: &str) {
        unsafe {
            if OpenClipboard(None).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes = wide.len() * 2;
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let dst = GlobalLock(hmem) as *mut u16;
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(
                        CF_UNICODETEXT,
                        Some(windows::Win32::Foundation::HANDLE(hmem.0)),
                    );
                }
            }
            let _ = CloseClipboard();
        }
    }

    /// Copy a decoded frame to the Windows clipboard as a bottom-up 32bpp DIB.
    fn write_win_clipboard_dib(frame: &iscrcpy_core::video::DecodedFrame) -> bool {
        let bgra = frame.to_bgra();
        let w = frame.width as i32;
        let h = frame.height as i32;
        if w <= 0 || h <= 0 || bgra.len() < (w * h * 4) as usize {
            return false;
        }
        unsafe {
            if OpenClipboard(None).is_err() {
                return false;
            }
            let _ = EmptyClipboard();
            let header_size = 40usize;
            let total = header_size + (w * h * 4) as usize;
            let mut ok = false;
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, total) {
                let base = GlobalLock(hmem) as *mut u8;
                if !base.is_null() {
                    let header = std::slice::from_raw_parts_mut(base, header_size);
                    header[0..4].copy_from_slice(&(header_size as u32).to_le_bytes());
                    header[4..8].copy_from_slice(&w.to_le_bytes());
                    header[8..12].copy_from_slice(&h.to_le_bytes());
                    header[12..14].copy_from_slice(&1u16.to_le_bytes());
                    header[14..16].copy_from_slice(&32u16.to_le_bytes());
                    header[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
                    header[20..24].copy_from_slice(&(w * h * 4).to_le_bytes());
                    // remaining fields zero
                    let src_stride = w as usize * 4;
                    let dst = base.add(header_size);
                    for y in 0..h as usize {
                        let src_row = (h as usize - 1 - y) * src_stride;
                        std::ptr::copy_nonoverlapping(
                            bgra.as_ptr().add(src_row),
                            dst.add(y * src_stride),
                            src_stride,
                        );
                    }
                    let _ = GlobalUnlock(hmem);
                    if SetClipboardData(CF_DIB, Some(windows::Win32::Foundation::HANDLE(hmem.0)))
                        .is_ok()
                    {
                        ok = true;
                    }
                }
            }
            let _ = CloseClipboard();
            ok
        }
    }

    // ---------------- window geometry helpers ----------------

    fn fit_window_to_frame(
        hwnd: HWND,
        frame_w: u32,
        frame_h: u32,
        _previous_landscape: Option<bool>,
        titlebar_h: f64,
    ) {
        if frame_w < 2 || frame_h < 2 {
            return;
        }
        unsafe {
            if IsZoomed(hwnd).as_bool() {
                return;
            }
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client).is_err() {
                return;
            }
            let ch = (client.bottom - client.top).max(1) as f64;
            let tbh = titlebar_h.max(0.0);
            let video_ch = (ch - tbh).max(1.0);
            let mut win_rect = RECT::default();
            if GetWindowRect(hwnd, &mut win_rect).is_err() {
                return;
            }
            let frame_aspect = frame_w as f64 / frame_h as f64;

            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut monitor_info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let has_monitor = GetMonitorInfoW(monitor, &mut monitor_info).as_bool();
            let work = monitor_info.rcWork;
            let work_w = (work.right - work.left).max(1) as f64;
            let work_h = (work.bottom - work.top).max(1) as f64;
            let dpi = (GetDpiForWindow(hwnd) as f64 / 96.0).max(0.75);
            let max_outer_w = (work_w * 0.94).max(360.0);
            let max_outer_h = (work_h * 0.94).max(320.0);
            let min_outer_w = (420.0 * dpi).min(max_outer_w);
            let min_outer_h = (432.0 * dpi).min(max_outer_h);

            // Preserve current video height as the reference scale, then fit to work area and min track size.
            let mut new_h = video_ch;
            let mut new_w = new_h * frame_aspect;
            for _ in 0..3 {
                if new_w + 0.0 > max_outer_w {
                    new_w = max_outer_w;
                    new_h = new_w / frame_aspect;
                }
                if new_h + tbh > max_outer_h {
                    new_h = (max_outer_h - tbh).max(60.0);
                    new_w = new_h * frame_aspect;
                }
                if new_w < min_outer_w {
                    new_w = min_outer_w;
                    new_h = new_w / frame_aspect;
                }
                if new_h + tbh < min_outer_h {
                    new_h = (min_outer_h - tbh).max(60.0);
                    new_w = new_h * frame_aspect;
                }
            }
            if new_w > max_outer_w {
                new_w = max_outer_w;
                new_h = new_w / frame_aspect;
            }
            if new_h + tbh > max_outer_h {
                new_h = (max_outer_h - tbh).max(60.0);
                new_w = new_h * frame_aspect;
            }

            // Custom chrome (WM_NCCALCSIZE returns 0) means window size == client size.
            let outer_w = new_w.round().max(1.0) as i32;
            let outer_h = (new_h + tbh).round().max(1.0) as i32;
            let cx = (win_rect.left + win_rect.right) / 2;
            let cy = (win_rect.top + win_rect.bottom) / 2;
            let mut x = cx - outer_w / 2;
            let mut y = cy - outer_h / 2;
            if has_monitor {
                x = x.max(work.left);
                y = y.max(work.top);
                if x + outer_w > work.right {
                    x = (work.right - outer_w).max(work.left);
                }
                if y + outer_h > work.bottom {
                    y = (work.bottom - outer_h).max(work.top);
                }
            }
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                outer_w,
                outer_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
        (
            (lparam.0 & 0xFFFF) as i16 as i32,
            ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
        )
    }

    // ---------------- UI state ----------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum GestureKind {
        PinchRotate,
        TwoFingerDrag,
    }

    struct Gesture {
        kind: GestureKind,
        start_cursor: (i32, i32),
        last_cursor: (i32, i32),
        center: (f32, f32),
        v0_px: (f32, f32),
        last_contacts: [(f32, f32); 2],
        vp: (f32, f32),
    }

    struct TabView {
        title: String,
        detail: String,
        mailbox: Arc<FrameMailbox>,
        control: ControlHandle,
        recorder: Arc<Recorder>,
        audio: Option<AudioControl>,
        transfer: TransferTarget,
        last_seq: u64,
        last_orientation: Option<bool>,
        last_aspect: Option<f64>,
    }

    struct HoldContact {
        vk: u16,
        id: u8,
        x: f32,
        y: f32,
    }

    struct UiState {
        tabs: Vec<TabView>,
        active: usize,
        hover: Option<Action>,
        more_menu_open: bool,
        hits: Vec<HitRegion>,
        dragging: bool,
        gesture: Option<Gesture>,
        last_norm: (f32, f32),
        cursor: (i32, i32),
        keymap_enabled: bool,
        keymap_overlay_visible: bool,
        keymap_keys: std::collections::HashSet<u16>,
        active_stick: bool,
        stick_pos: (f32, f32),
        look_touch_active: bool,
        look_pos: (f32, f32),
        look_mouse_down: bool,
        look_key_active: bool,
        look_last_mouse: (i32, i32),
        holds: Vec<HoldContact>,
        macro_rec: Option<MacroRecorder>,
        macro_replaying: Option<Arc<AtomicBool>>,
        record_started: Option<Instant>,
        audio_muted: bool,
        audio_volume: f32,
        fullscreen: bool,
        borderless: bool,
        always_on_top: bool,
        maximized: bool,
        titlebar_visible: bool,
        one_to_one: bool,
        show_hud: bool,
        sharpen: f32,
        sync_control: bool,
        boss_hidden: bool,
        boss_prev_muted: bool,
        normal_rect: Option<(i32, i32, i32, i32)>,
        last_hud_update: Instant,
        hud_text: String,
        toast: Option<(String, Instant)>,
        overlay_dirty: bool,
        dpi: f32,
        last_mouse: (i32, i32),
    }

    #[derive(Default)]
    struct SharedUi {
        pending_toast: Option<String>,
    }

    struct AppState {
        hwnd: HWND,
        renderer: RefCell<D3D11Renderer>,
        overlay: RefCell<OverlayRenderer>,
        ui: RefCell<UiState>,
        keymap: Option<ResolvedKeymap>,
        rt: tokio::runtime::Handle,
        shared: Arc<Mutex<SharedUi>>,
        shutdown: Arc<AtomicBool>,
        last_macro_path: RefCell<Option<PathBuf>>,
        screenshot_dir: PathBuf,
        record_dir: PathBuf,
        dpi_cell: Cell<f32>,
    }

    impl AppState {
        fn dpi(&self) -> f32 {
            self.dpi_cell.get()
        }

        fn toast(&self, msg: impl Into<String>) {
            if let Ok(mut ui) = self.ui.try_borrow_mut() {
                ui.toast = Some((msg.into(), Instant::now()));
                ui.overlay_dirty = true;
            }
        }

        fn send_cmd(&self, cmd: ControlCommand) {
            let Ok(mut ui) = self.ui.try_borrow_mut() else {
                return;
            };
            if let Some(rec) = ui.macro_rec.as_mut() {
                rec.record(&cmd);
            }
            let active = ui.active;
            let sync = ui.sync_control;
            if sync {
                for tab in &ui.tabs {
                    let _ = tab.control.send(cmd.clone());
                }
            } else if let Some(tab) = ui.tabs.get(active) {
                let _ = tab.control.send(cmd.clone());
            }
        }

        fn touch_down(&self, id: u8, x: f32, y: f32) {
            self.send_cmd(ControlCommand::TouchDown {
                id,
                point: NormPointAlias::new(x, y),
            });
        }
        fn touch_move(&self, id: u8, x: f32, y: f32) {
            self.send_cmd(ControlCommand::TouchMove {
                id,
                point: NormPointAlias::new(x, y),
            });
        }
        fn touch_up(&self, id: u8, x: f32, y: f32) {
            self.send_cmd(ControlCommand::TouchUp {
                id,
                point: NormPointAlias::new(x, y),
            });
        }

        fn map_client_to_norm(&self, x: f32, y: f32) -> Option<(f32, f32)> {
            let vp = self.renderer.borrow().viewport;
            if vp.w <= 1.0 || vp.h <= 1.0 {
                return None;
            }
            let denom_w = (vp.w - 1.0).max(1.0);
            let denom_h = (vp.h - 1.0).max(1.0);
            let nx = ((x - vp.x) / denom_w).clamp(0.0, 1.0);
            let ny = ((y - vp.y) / denom_h).clamp(0.0, 1.0);
            Some((nx, ny))
        }

        fn refresh_overlay(&self) {
            // Phase 1: read UI state with a scoped immutable borrow; never borrow renderer mutably here.
            let (tbh, dpi, active, badges, hud_text, recorder_active, recorder_text, toast, banner,
                audio_active, audio_muted, borderless, maximized, titlebar_visible, show_hud,
                sync_control, keymap_enabled, keymap_overlay_visible, more_menu_open, hover,
                macro_recording, one_to_one) = {
                let Ok(ui) = self.ui.try_borrow() else {
                    return;
                };
                let tbh = if ui.titlebar_visible {
                    (36.0 * ui.dpi).round()
                } else {
                    0.0
                };
                let active = ui.active.min(ui.tabs.len().saturating_sub(1));
                let tab = ui.tabs.get(active);
                let st = tab.map(|t| t.mailbox.stats()).unwrap_or_default();
                let backend = tab.map(|t| t.mailbox.backend_name()).unwrap_or_default();
                let backend_disp = iscrcpy_core::i18n::tr(&backend);
                let hud = if ui.hud_text.is_empty() {
                    if st.width > 0 {
                        format!("{:.1} FPS · {}×{} · {}", st.fps, st.width, st.height, backend_disp)
                    } else {
                        backend_disp
                    }
                } else {
                    ui.hud_text.clone()
                };
                let badges: Vec<TabBadge> = ui
                    .tabs
                    .iter()
                    .map(|t| {
                        let bn = t.mailbox.backend_name();
                        let online = !bn.contains("断开");
                        let muted = if let Some(a) = &t.audio {
                            a.is_muted()
                        } else {
                            ui.audio_muted
                        };
                        TabBadge {
                            title: t.title.clone(),
                            online,
                            recording: t.recorder.is_recording(),
                            audio_muted: muted,
                            has_audio: t.audio.is_some(),
                        }
                    })
                    .collect();
                let rec_active = tab.map(|t| t.recorder.is_recording()).unwrap_or(false);
                let rec_text = if rec_active {
                    let secs = ui
                        .record_started
                        .map(|t| t.elapsed().as_secs())
                        .unwrap_or(0);
                    format!("REC {:02}:{:02}", secs / 60, secs % 60)
                } else {
                    String::new()
                };
                let toast_text = ui.toast.as_ref().map(|(m, _)| m.clone());
                let banner_text = tab.and_then(|t| {
                    let bn = t.mailbox.backend_name();
                    if bn.contains("断开") || bn.contains("异常") {
                        Some(t!("设备连接已断开，正在尝试重连…"))
                    } else if bn.contains("等待") || bn.contains("连接中") {
                        Some(t!("正在连接 iPad / iPhone 纯 USB 画面…"))
                    } else {
                        None
                    }
                });
                (
                    tbh,
                    ui.dpi,
                    active,
                    badges,
                    hud,
                    rec_active,
                    rec_text,
                    toast_text,
                    banner_text,
                    ui.tabs.get(active).and_then(|t| t.audio.as_ref()).is_some(),
                    ui.audio_muted,
                    ui.borderless,
                    ui.maximized,
                    ui.titlebar_visible,
                    ui.show_hud,
                    ui.sync_control,
                    ui.keymap_enabled,
                    ui.keymap_overlay_visible,
                    ui.more_menu_open,
                    ui.hover,
                    ui.macro_rec.is_some(),
                    ui.one_to_one,
                )
            };

            // Phase 2: touch renderer only after the UI borrow has been released.
            if let Ok(mut r) = self.renderer.try_borrow_mut() {
                r.set_top_inset(tbh);
            }
            let (vp, width, height) = {
                let Ok(r) = self.renderer.try_borrow() else {
                    return;
                };
                let vp = r.viewport;
                (vp, r.client_w, r.client_h)
            };
            if width == 0 || height == 0 {
                return;
            }
            let keymap = self.keymap.as_ref();
            let model = OverlayModel {
                client_w: width,
                client_h: height,
                dpi,
                tabs: &badges,
                active_tab: active,
                titlebar_visible,
                borderless,
                maximized,
                hud_text,
                show_hud: show_hud && !borderless,
                status_banner: banner,
                audio_active,
                audio_muted,
                recorder_active,
                recorder_text,
                sync_control,
                keymap_enabled,
                keymap_overlay_visible: keymap_enabled && keymap_overlay_visible,
                has_keymap: keymap.is_some(),
                more_menu_open,
                hover,
                toast,
                macro_recording,
                one_to_one,
                viewport: (vp.x, vp.y, vp.w, vp.h),
                keymap,
                keymap_opacity: keymap.map(|k| k.opacity).unwrap_or(0.35),
            };
            let draw_result = {
                let Ok(mut ov) = self.overlay.try_borrow_mut() else {
                    return;
                };
                ov.draw(&model).map(|frame| (frame.hits.clone(), frame.pixels.to_vec()))
            };
            match draw_result {
                Ok((hits, pixels)) => {
                    if let Ok(mut r) = self.renderer.try_borrow_mut() {
                        r.set_overlay(width, height, &pixels);
                    }
                    if let Ok(mut ui) = self.ui.try_borrow_mut() {
                        ui.hits = hits;
                        ui.overlay_dirty = false;
                    }
                }
                Err(e) => log::warn!("{}", t!("绘制覆盖层失败: {}", e)),
            }
            if let Ok(r) = self.renderer.try_borrow() {
                r.render();
            }
        }

        fn update_hud(&self) {
            let Ok(mut ui) = self.ui.try_borrow_mut() else {
                return;
            };
            let Some(tab) = ui.tabs.get(ui.active) else {
                return;
            };
            let st = tab.mailbox.stats();
            let backend = iscrcpy_core::i18n::tr(&tab.mailbox.backend_name());
            let mut text = if st.width > 0 {
                format!(
                    "{:.1} FPS · {}×{} · {}",
                    st.fps, st.width, st.height, backend
                )
            } else {
                backend
            };
            if ui.sync_control && ui.tabs.len() > 1 {
                text.push_str(&t!(" · 同步 {} 台", ui.tabs.len()));
            }
            let recording = tab.recorder.is_recording();
            let changed = text != ui.hud_text || recording;
            ui.hud_text = text;
            if changed {
                ui.overlay_dirty = true;
            }
        }

        // ---------------- actions ----------------

        fn handle_action(&self, hwnd: HWND, action: Action) {
            match action {
                Action::Tab(idx) => {
                    let mut ui = self.ui.borrow_mut();
                    if idx < ui.tabs.len() {
                        if ui.active != idx {
                            ui.active = idx;
                            if let Some(t) = ui.tabs.get_mut(idx) {
                                t.last_seq = 0;
                            }
                            ui.more_menu_open = false;
                            ui.overlay_dirty = true;
                        }
                    }
                }
                Action::Sync => {
                    let on = {
                        let mut ui = self.ui.borrow_mut();
                        ui.sync_control = !ui.sync_control;
                        ui.more_menu_open = false;
                        ui.overlay_dirty = true;
                        ui.sync_control
                    };
                    self.toast(if on {
                        t!("已开启多设备同步控制")
                    } else {
                        t!("已关闭多设备同步控制")
                    });
                }
                Action::Mute => self.toggle_audio_mute(),
                Action::Screenshot => self.take_screenshot(),
                Action::Record => self.toggle_record(),
                Action::KeymapToggle => self.toggle_keymap_enabled(),
                Action::More => {
                    let mut ui = self.ui.borrow_mut();
                    ui.more_menu_open = !ui.more_menu_open;
                    ui.overlay_dirty = true;
                }
                Action::Minimize => unsafe {
                    let _ = ShowWindow(hwnd, SW_MINIMIZE);
                },
                Action::Maximize => unsafe {
                    let zoomed = IsZoomed(hwnd).as_bool();
                    let _ = ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                },
                Action::Close => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
                Action::MenuItem(m) => {
                    let mut ui = self.ui.borrow_mut();
                    ui.more_menu_open = false;
                    ui.overlay_dirty = true;
                    drop(ui);
                    match m {
                        MenuAction::OneToOne => {
                            let (one, mode) = {
                                let mut ui = self.ui.borrow_mut();
                                ui.one_to_one = !ui.one_to_one;
                                let mode = if ui.one_to_one {
                                    ScaleMode::OneToOne
                                } else {
                                    ScaleMode::Fit
                                };
                                ui.overlay_dirty = true;
                                (ui.one_to_one, mode)
                            };
                            if let Ok(mut r) = self.renderer.try_borrow_mut() {
                                r.set_scale_mode(mode);
                            }
                            self.toast(if one { t!("1:1 原始像素") } else { t!("自适应窗口") });
                        }
                        MenuAction::Borderless => self.toggle_borderless(hwnd),
                        MenuAction::Hud => {
                            let on = {
                                let mut ui = self.ui.borrow_mut();
                                ui.show_hud = !ui.show_hud;
                                ui.overlay_dirty = true;
                                ui.show_hud
                            };
                            self.toast(if on { t!("已显示状态 HUD") } else { t!("已隐藏状态 HUD") });
                        }
                        MenuAction::KeymapOverlay => {
                            if !self.ui.borrow().keymap_enabled {
                                self.toast(t!("键位叠加层仅在开启键鼠映射时可用（F8 开启）"));
                                return;
                            }
                            let on = {
                                let mut ui = self.ui.borrow_mut();
                                ui.keymap_overlay_visible = !ui.keymap_overlay_visible;
                                ui.overlay_dirty = true;
                                ui.keymap_overlay_visible
                            };
                            self.toast(if on { t!("已显示键位叠加层") } else { t!("已隐藏键位叠加层") });
                        }
                        MenuAction::MacroRecord => self.toggle_macro_recording(),
                        MenuAction::MacroReplay => self.replay_last_macro(),
                        MenuAction::VolumeUp => self.adjust_audio_volume(0.1),
                        MenuAction::VolumeDown => self.adjust_audio_volume(-0.1),
                        MenuAction::NotificationCenter => {
                            self.send_cmd(ControlCommand::NotificationCenter);
                            self.toast(t!("通知中心"));
                        }
                        MenuAction::LockScreen => {
                            self.send_cmd(ControlCommand::LockScreen);
                            self.toast(t!("锁屏"));
                        }
                        MenuAction::Rotate => {
                            self.send_cmd(ControlCommand::Rotate { clockwise: true });
                            self.toast(t!("旋转屏幕"));
                        }
                        MenuAction::Reconnect => {
                            let ui = self.ui.borrow();
                            if let Some(t) = ui.tabs.get(ui.active) {
                                t.mailbox.request_reconnect();
                            }
                            drop(ui);
                            self.toast(t!("已请求重新连接设备"));
                        }
                    }
                }
            }
        }

        fn toggle_audio_mute(&self) {
            let (has_audio, next) = {
                let mut ui = self.ui.borrow_mut();
                let has = ui
                    .tabs
                    .get(ui.active)
                    .and_then(|t| t.audio.as_ref())
                    .is_some();
                ui.audio_muted = !ui.audio_muted;
                if has {
                    let next = ui.audio_muted;
                    for tab in &ui.tabs {
                        if let Some(a) = &tab.audio {
                            a.set_muted(next);
                        }
                    }
                }
                ui.overlay_dirty = true;
                (has, ui.audio_muted)
            };
            if !has_audio {
                self.send_cmd(ControlCommand::VolumeMute);
                self.toast(if next {
                    t!("已发送 iPad 静音键（电脑播放 USB 音频请加 --qt-audio）")
                } else {
                    t!("已发送 iPad 音量恢复键")
                });
            } else {
                self.toast(if next { t!("已静音电脑播放") } else { t!("已取消电脑静音") });
            }
        }

        fn adjust_audio_volume(&self, delta: f32) {
            let (has_audio, vol) = {
                let mut ui = self.ui.borrow_mut();
                let has = ui
                    .tabs
                    .get(ui.active)
                    .and_then(|t| t.audio.as_ref())
                    .is_some();
                if has {
                    ui.audio_volume = (ui.audio_volume + delta).clamp(0.0, 2.0);
                    let v = ui.audio_volume;
                    for tab in &ui.tabs {
                        if let Some(a) = &tab.audio {
                            a.set_volume(v);
                        }
                    }
                    ui.overlay_dirty = true;
                }
                (has, ui.audio_volume)
            };
            if !has_audio {
                if delta >= 0.0 {
                    self.send_cmd(ControlCommand::VolumeUp);
                    self.toast(t!("iPad 音量 +（电脑播放 USB 音频请加 --qt-audio）"));
                } else {
                    self.send_cmd(ControlCommand::VolumeDown);
                    self.toast(t!("iPad 音量 -（电脑播放 USB 音频请加 --qt-audio）"));
                }
            } else {
                let pct = format!("{:.0}", vol * 100.0);
                self.toast(t!("电脑播放音量 {}%", pct));
            }
        }

        fn take_screenshot(&self) {
            let frame = {
                let ui = self.ui.borrow();
                ui.tabs.get(ui.active).and_then(|t| t.mailbox.latest())
            };
            let Some(frame) = frame else {
                self.toast(t!("暂无画面可截图"));
                return;
            };
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let dir = &self.screenshot_dir;
            let _ = std::fs::create_dir_all(dir);
            let path = dir.join(format!("iscrcpy_shot_{ts}.png"));
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let copied = write_win_clipboard_dib(&frame);
            let saved = frame.save_png(&path);
            match (saved, copied) {
                (Ok(()), true) => self.toast(t!("截图已保存并复制到剪贴板: {}", file_name)),
                (Ok(()), false) => self.toast(t!("截图已保存: {}", file_name)),
                (Err(e), true) => self.toast(t!("截图已复制到剪贴板（保存失败: {}）", e)),
                (Err(e), false) => self.toast(t!("截图失败: {}", e)),
            }
        }

        fn toggle_record(&self) {
            let (recorder, is_rec, label) = {
                let ui = self.ui.borrow();
                let Some(tab) = ui.tabs.get(ui.active) else {
                    return;
                };
                (
                    Arc::clone(&tab.recorder),
                    tab.recorder.is_recording(),
                    tab.title.clone(),
                )
            };
            if is_rec {
                match recorder.stop() {
                    Ok(Some(path)) => {
                        self.ui.borrow_mut().record_started = None;
                        self.ui.borrow_mut().overlay_dirty = true;
                        self.toast(t!("录制已保存: {}", path.display()));
                    }
                    Ok(None) => self.toast(t!("录制已停止")),
                    Err(e) => self.toast(t!("停止录制失败: {}", e)),
                }
            } else {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let safe_title: String = label
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let path = self
                    .record_dir
                    .join(format!("iscrcpy_rec_{}_{ts}.mp4", safe_title));
                match recorder.start(&path) {
                    Ok(()) => {
                        let mut ui = self.ui.borrow_mut();
                        ui.record_started = Some(Instant::now());
                        ui.overlay_dirty = true;
                        drop(ui);
                        self.toast(t!("开始录制 MP4: {}", path.display()));
                    }
                    Err(e) => self.toast(t!("启动录制失败: {}", e)),
                }
            }
        }

        fn toggle_keymap_enabled(&self) {
            if self.keymap.is_none() {
                self.toast(t!("未加载键位配置（--keymap profile.json）"));
                return;
            }
            let (on, overlay) = {
                let mut ui = self.ui.borrow_mut();
                ui.keymap_enabled = !ui.keymap_enabled;
                if ui.keymap_enabled {
                    ui.keymap_overlay_visible = true;
                }
                ui.overlay_dirty = true;
                (ui.keymap_enabled, ui.keymap_overlay_visible)
            };
            let _ = overlay;
            self.toast(if on {
                t!("键鼠映射已开启（F8 关闭 / F9 切换叠加层）")
            } else {
                t!("键鼠映射已关闭")
            });
        }

        fn toggle_macro_recording(&self) {
            let finished = {
                let mut ui = self.ui.borrow_mut();
                ui.macro_rec.take()
            };
            if let Some(rec) = finished {
                let count = rec.event_count();
                let file = rec.finish(Some("UI 宏".into()));
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let dir = self.record_dir.join("macros");
                let path = dir.join(format!("macro_{ts}.json"));
                match file.save(&path) {
                    Ok(()) => {
                        *self.last_macro_path.borrow_mut() = Some(path.clone());
                        self.toast(t!("宏已保存（{} 事件）: {}", count, path.display()));
                    }
                    Err(e) => self.toast(t!("保存宏失败: {}", e)),
                }
            } else {
                let mut ui = self.ui.borrow_mut();
                ui.macro_rec = Some(MacroRecorder::new());
                ui.overlay_dirty = true;
                drop(ui);
                self.toast(t!("开始录制操作宏（F7 结束）"));
            }
        }

        fn replay_last_macro(&self) {
            let path = self.last_macro_path.borrow().clone();
            let Some(path) = path else {
                self.toast(t!("暂无宏文件，请先按 F7 录制"));
                return;
            };
            let file = match MacroFile::load(&path) {
                Ok(f) => f,
                Err(e) => {
                    self.toast(t!("读取宏失败: {}", e));
                    return;
                }
            };
            let handle = {
                let ui = self.ui.borrow();
                ui.tabs.get(ui.active).map(|t| t.control.clone())
            };
            let Some(handle) = handle else {
                return;
            };
            let stop = {
                let mut ui = self.ui.borrow_mut();
                if let Some(old) = ui.macro_replaying.take() {
                    old.store(true, Ordering::Relaxed);
                }
                let flag = Arc::new(AtomicBool::new(false));
                ui.macro_replaying = Some(Arc::clone(&flag));
                flag
            };
            let events = file.events.len();
            let shared = Arc::clone(&self.shared);
            let hwnd_raw = self.hwnd.0 as isize;
            self.rt.spawn(async move {
                let _ = replay_macro(&handle, &file, 1.0, 1, Some(stop)).await;
                if let Ok(mut s) = shared.lock() {
                    s.pending_toast = Some(t!("宏回放完成（{} 事件）", events));
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut _)),
                        WM_APP_TOAST,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
            self.toast(t!("开始回放宏（{} 事件）", events));
        }

        fn toggle_fullscreen(&self, hwnd: HWND) {
            let was_fullscreen = self.ui.borrow().fullscreen;
            if !was_fullscreen {
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rect);
                }
                {
                    let mut ui = self.ui.borrow_mut();
                    ui.normal_rect = Some((
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    ));
                    ui.fullscreen = true;
                    ui.titlebar_visible = false;
                    ui.more_menu_open = false;
                    ui.overlay_dirty = true;
                }
                unsafe {
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    let _ = GetMonitorInfoW(monitor, &mut mi);
                    SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP.0 | WS_VISIBLE.0) as isize);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        mi.rcMonitor.left,
                        mi.rcMonitor.top,
                        mi.rcMonitor.right - mi.rcMonitor.left,
                        mi.rcMonitor.bottom - mi.rcMonitor.top,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                    );
                }
                self.toast(t!("全屏（F11 / Alt+F / Esc 退出）"));
            } else {
                let (borderless, saved) = {
                    let mut ui = self.ui.borrow_mut();
                    let b = ui.borderless;
                    ui.fullscreen = false;
                    ui.titlebar_visible = !b;
                    ui.overlay_dirty = true;
                    (b, ui.normal_rect)
                };
                unsafe {
                    let style = if borderless {
                        (WS_POPUP.0 | WS_VISIBLE.0) as isize
                    } else {
                        custom_normal_style().0 as isize
                    };
                    SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                    if let Some((x, y, w, h)) = saved {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            x,
                            y,
                            w,
                            h,
                            SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                        );
                    } else {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            0,
                            0,
                            0,
                            0,
                            SWP_FRAMECHANGED
                                | SWP_NOMOVE
                                | SWP_NOSIZE
                                | SWP_NOZORDER
                                | SWP_NOOWNERZORDER
                                | SWP_SHOWWINDOW,
                        );
                    }
                }
                self.toast(t!("已退出全屏"));
            }
        }

        fn toggle_borderless(&self, hwnd: HWND) {
            if self.ui.borrow().fullscreen {
                self.toggle_fullscreen(hwnd);
            }
            let next_borderless = {
                let mut ui = self.ui.borrow_mut();
                ui.borderless = !ui.borderless;
                ui.titlebar_visible = !ui.borderless && !ui.fullscreen;
                ui.more_menu_open = false;
                ui.overlay_dirty = true;
                ui.borderless
            };
            unsafe {
                let style = if next_borderless {
                    (WS_POPUP.0 | WS_VISIBLE.0) as isize
                } else {
                    custom_normal_style().0 as isize
                };
                SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER,
                );
            }
            self.toast(if next_borderless {
                t!("纯净无边框模式（Alt+B 退出，适合 OBS 窗口采集）")
            } else {
                t!("已恢复窗口边框")
            });
        }

        // ---------------- key/mouse mapping ----------------

        fn binding_for_mouse(&self, button: u8) -> Option<(f32, f32, f32)> {
            let km = self.keymap.as_ref()?;
            if !self.ui.borrow().keymap_enabled {
                return None;
            }
            for b in &km.bindings {
                if let ResolvedBinding::Look {
                    x,
                    y,
                    mouse_button,
                    sensitivity,
                    ..
                } = b
                {
                    if *mouse_button == Some(button) {
                        return Some((*x, *y, *sensitivity));
                    }
                }
            }
            None
        }

        fn start_look(&self, bx: f32, by: f32) {
            let mut ui = self.ui.borrow_mut();
            if !ui.look_touch_active {
                ui.look_pos = (bx, by);
                ui.look_touch_active = true;
                ui.look_last_mouse = ui.cursor;
                drop(ui);
                self.touch_down(2, bx, by);
            } else {
                ui.look_last_mouse = ui.cursor;
            }
        }

        fn end_look_if_idle(&self) {
            let should_end = {
                let ui = self.ui.borrow();
                ui.look_touch_active && !ui.look_mouse_down && !ui.look_key_active
            };
            if should_end {
                let pos = {
                    let mut ui = self.ui.borrow_mut();
                    ui.look_touch_active = false;
                    ui.look_pos
                };
                self.touch_up(2, pos.0, pos.1);
            }
        }

        fn find_stick(&self) -> Option<(f32, f32, f32, Option<u16>, Option<u16>, Option<u16>, Option<u16>)> {
            let km = self.keymap.as_ref()?;
            for b in &km.bindings {
                if let ResolvedBinding::Stick {
                    center,
                    radius,
                    up,
                    down,
                    left,
                    right,
                } = b
                {
                    return Some((center[0], center[1], *radius, *up, *down, *left, *right));
                }
            }
            None
        }

        fn update_stick(&self) {
            let Some((cx, cy, radius, up, down, left, right)) = self.find_stick() else {
                return;
            };
            let (pressed, was_active, last_pos) = {
                let mut ui = self.ui.borrow_mut();
                let keys = &ui.keymap_keys;
                let dx = (right.is_some_and(|k| keys.contains(&k)) as i8
                    - left.is_some_and(|k| keys.contains(&k)) as i8) as f32;
                let dy = (down.is_some_and(|k| keys.contains(&k)) as i8
                    - up.is_some_and(|k| keys.contains(&k)) as i8) as f32;
                if dx == 0.0 && dy == 0.0 {
                    let was = ui.active_stick;
                    ui.active_stick = false;
                    if was {
                        (None, true, ui.stick_pos)
                    } else {
                        (None, false, ui.stick_pos)
                    }
                } else {
                    let len = (dx * dx + dy * dy).sqrt().max(1.0);
                    let nx = dx / len;
                    let ny = dy / len;
                    let px = (cx + nx * radius).clamp(0.01, 0.99);
                    let py = (cy + ny * radius).clamp(0.01, 0.99);
                    let was = ui.active_stick;
                    ui.active_stick = true;
                    ui.stick_pos = (px, py);
                    (Some((px, py)), was, (px, py))
                }
            };
            match pressed {
                Some((px, py)) => {
                    if was_active {
                        self.touch_move(1, px, py);
                    } else {
                        self.touch_down(1, px, py);
                    }
                }
                None => {
                    if was_active {
                        self.touch_up(1, last_pos.0, last_pos.1);
                    }
                }
            }
        }

        fn handle_keymap_key(&self, vk: u16, down: bool) -> bool {
            if self.keymap.is_none() || !self.ui.borrow().keymap_enabled {
                return false;
            }
            let bindings = match self.keymap.as_ref() {
                Some(k) => &k.bindings,
                None => return false,
            };
            let mut any = false;
            if down {
                let first_press = self.ui.borrow_mut().keymap_keys.insert(vk);
                for b in bindings {
                    match b {
                        ResolvedBinding::Tap {
                            vk: k,
                            x,
                            y,
                            ..
                        } => {
                            if *k == vk {
                                any = true;
                                if first_press {
                                    self.send_cmd(ControlCommand::Tap {
                                        point: NormPointAlias::new(*x, *y),
                                    });
                                }
                            }
                        }
                        ResolvedBinding::Hold {
                            vk: k,
                            x,
                            y,
                            ..
                        } => {
                            if *k == vk {
                                any = true;
                                if first_press {
                                    let mut ui = self.ui.borrow_mut();
                                    let mut used_id = None;
                                    for id in [3u8, 4u8] {
                                        if !ui.holds.iter().any(|h| h.id == id) {
                                            used_id = Some(id);
                                            break;
                                        }
                                    }
                                    if let Some(id) = used_id {
                                        ui.holds.push(HoldContact {
                                            vk,
                                            id,
                                            x: *x,
                                            y: *y,
                                        });
                                        drop(ui);
                                        self.touch_down(id, *x, *y);
                                    }
                                }
                            }
                        }
                        ResolvedBinding::Stick {
                            up,
                            down,
                            left,
                            right,
                            ..
                        } => {
                            if [up, down, left, right]
                                .into_iter()
                                .flatten()
                                .any(|&k| k == vk)
                            {
                                any = true;
                            }
                        }
                        ResolvedBinding::Look { vk: Some(k), x, y, .. } => {
                            if *k == vk {
                                any = true;
                                if first_press {
                                    self.ui.borrow_mut().look_key_active = true;
                                    self.start_look(*x, *y);
                                }
                            }
                        }
                        ResolvedBinding::Look { vk: None, .. } => {}
                    }
                }
                if any {
                    self.update_stick();
                }
                any
            } else {
                let had_key = self.ui.borrow_mut().keymap_keys.remove(&vk);
                for b in bindings {
                    match b {
                        ResolvedBinding::Hold { vk: k, .. } if *k == vk => {
                            any = true;
                            let removed = {
                                let mut ui = self.ui.borrow_mut();
                                if let Some(pos) = ui.holds.iter().position(|h| h.vk == vk) {
                                    Some(ui.holds.remove(pos))
                                } else {
                                    None
                                }
                            };
                            if let Some(h) = removed {
                                self.touch_up(h.id, h.x, h.y);
                            }
                        }
                        ResolvedBinding::Stick {
                            up,
                            down,
                            left,
                            right,
                            ..
                        } => {
                            if [up, down, left, right]
                                .into_iter()
                                .flatten()
                                .any(|&k| k == vk)
                            {
                                any = true;
                            }
                        }
                        ResolvedBinding::Look { vk: Some(k), .. } if *k == vk => {
                            any = true;
                            self.ui.borrow_mut().look_key_active = false;
                            self.end_look_if_idle();
                        }
                        ResolvedBinding::Tap { vk: k, .. } if *k == vk => any = true,
                        _ => {}
                    }
                }
                if any {
                    self.update_stick();
                }
                any && (had_key || any)
            }
        }

        fn update_look_mouse(&self, cursor: (i32, i32)) {
            let (sensitivity, bx, by, active, last, pos) = {
                let ui = self.ui.borrow();
                if !ui.look_touch_active {
                    return;
                }
                let km = match self.keymap.as_ref() {
                    Some(k) => k,
                    None => return,
                };
                let mut sens = 1.0f32;
                let mut bx = 0.72f32;
                let mut by = 0.5f32;
                for b in &km.bindings {
                    if let ResolvedBinding::Look {
                        x, y, sensitivity, ..
                    } = b
                    {
                        bx = *x;
                        by = *y;
                        sens = *sensitivity;
                        break;
                    }
                }
                (
                    sens,
                    bx,
                    by,
                    ui.look_touch_active,
                    ui.look_last_mouse,
                    ui.look_pos,
                )
            };
            if !active {
                return;
            }
            let dx = (cursor.0 - last.0) as f32;
            let dy = (cursor.1 - last.1) as f32;
            if dx == 0.0 && dy == 0.0 {
                return;
            }
            let vp = self.renderer.borrow().viewport;
            let w = vp.w.max(1.0);
            let h = vp.h.max(1.0);
            let mut nx = pos.0 + dx / w * sensitivity * 1.4;
            let mut ny = pos.1 + dy / h * sensitivity * 1.4;
            let mut reset = false;
            if !(0.03..=0.97).contains(&nx) || !(0.03..=0.97).contains(&ny) {
                self.touch_up(2, pos.0, pos.1);
                nx = bx;
                ny = by;
                reset = true;
            }
            nx = nx.clamp(0.02, 0.98);
            ny = ny.clamp(0.02, 0.98);
            {
                let mut ui = self.ui.borrow_mut();
                ui.look_pos = (nx, ny);
                ui.look_last_mouse = cursor;
            }
            if reset {
                self.touch_down(2, nx, ny);
            } else {
                self.touch_move(2, nx, ny);
            }
        }

        fn handle_mouse_move(&self, _hwnd: HWND, cursor: (i32, i32)) {
            self.ui.borrow_mut().cursor = cursor;
            self.ui.borrow_mut().last_mouse = cursor;

            // hover state
            let hover = {
                let ui = self.ui.borrow();
                overlay::hit_test(&ui.hits, cursor.0, cursor.1)
            };
            {
                let mut ui = self.ui.borrow_mut();
                if ui.hover != hover {
                    ui.hover = hover;
                    ui.overlay_dirty = true;
                }
            }

            // active look (keymap)
            self.update_look_mouse(cursor);

            let dragging = self.ui.borrow().dragging;
            if !dragging {
                return;
            }
            let gesture_kind = self.ui.borrow().gesture.as_ref().map(|g| g.kind);
            match gesture_kind {
                Some(GestureKind::PinchRotate) => {
                    let (center, v0, start_cursor, vp) = {
                        let ui = self.ui.borrow();
                        let Some(g) = ui.gesture.as_ref() else {
                            return;
                        };
                        (g.center, g.v0_px, g.start_cursor, g.vp)
                    };
                    let dmouse = (
                        (cursor.0 - start_cursor.0) as f32,
                        (cursor.1 - start_cursor.1) as f32,
                    );
                    let mut v = (v0.0 + dmouse.0, v0.1 + dmouse.1);
                    let len = (v.0 * v.0 + v.1 * v.1).sqrt();
                    if len < 12.0 {
                        let k = 12.0 / len.max(0.001);
                        v = (v.0 * k, v.1 * k);
                    }
                    let ox = v.0 / vp.0.max(1.0);
                    let oy = v.1 / vp.1.max(1.0);
                    let c3 = ((center.0 - ox).clamp(0.0, 1.0), (center.1 - oy).clamp(0.0, 1.0));
                    let c4 = ((center.0 + ox).clamp(0.0, 1.0), (center.1 + oy).clamp(0.0, 1.0));
                    if let Some(g) = self.ui.borrow_mut().gesture.as_mut() {
                        g.last_contacts = [c3, c4];
                    }
                    self.touch_move(3, c3.0, c3.1);
                    self.touch_move(4, c4.0, c4.1);
                }
                Some(GestureKind::TwoFingerDrag) => {
                    let (delta, last_contacts) = {
                        let mut ui = self.ui.borrow_mut();
                        let Some(g) = ui.gesture.as_mut() else {
                            return;
                        };
                        let dx = (cursor.0 - g.last_cursor.0) as f32 / g.vp.0.max(1.0);
                        let dy = (cursor.1 - g.last_cursor.1) as f32 / g.vp.1.max(1.0);
                        g.last_cursor = cursor;
                        (
                            (dx, dy),
                            g.last_contacts,
                        )
                    };
                    let c3 = (
                        (last_contacts[0].0 + delta.0).clamp(0.0, 1.0),
                        (last_contacts[0].1 + delta.1).clamp(0.0, 1.0),
                    );
                    let c4 = (
                        (last_contacts[1].0 + delta.0).clamp(0.0, 1.0),
                        (last_contacts[1].1 + delta.1).clamp(0.0, 1.0),
                    );
                    if let Some(g) = self.ui.borrow_mut().gesture.as_mut() {
                        g.last_contacts = [c3, c4];
                    }
                    self.touch_move(3, c3.0, c3.1);
                    self.touch_move(4, c4.0, c4.1);
                }
                None => {
                    if let Some((nx, ny)) = self.map_client_to_norm(cursor.0 as f32, cursor.1 as f32) {
                        self.ui.borrow_mut().last_norm = (nx, ny);
                        self.touch_move(0, nx, ny);
                    }
                }
            }
        }

        fn end_drag(&self, hwnd: HWND, cursor: (i32, i32)) {
            let (dragging, gesture_kind) = {
                let ui = self.ui.borrow();
                (ui.dragging, ui.gesture.as_ref().map(|g| g.kind))
            };
            if !dragging {
                return;
            }
            match gesture_kind {
                Some(_) => {
                    let contacts = {
                        let mut ui = self.ui.borrow_mut();
                        let last = ui
                            .gesture
                            .take()
                            .map(|g| g.last_contacts)
                            .unwrap_or([(0.5, 0.5), (0.5, 0.5)]);
                        last
                    };
                    self.touch_up(3, contacts[0].0, contacts[0].1);
                    self.touch_up(4, contacts[1].0, contacts[1].1);
                }
                None => {
                    let (nx, ny) = self
                        .map_client_to_norm(cursor.0 as f32, cursor.1 as f32)
                        .unwrap_or(self.ui.borrow().last_norm);
                    self.ui.borrow_mut().last_norm = (nx, ny);
                    self.touch_up(0, nx, ny);
                }
            }
            {
                let mut ui = self.ui.borrow_mut();
                ui.dragging = false;
                ui.gesture = None;
            }
            unsafe {
                let _ = ReleaseCapture();
            }
            let _ = hwnd;
        }

        fn handle_lbutton_down(&self, hwnd: HWND, cursor: (i32, i32)) {
            let (hit, menu_open, hover) = {
                let ui = self.ui.borrow();
                (
                    overlay::hit_test(&ui.hits, cursor.0, cursor.1),
                    ui.more_menu_open,
                    ui.hover,
                )
            };
            let _ = hover;
            if menu_open {
                match hit {
                    Some(Action::MenuItem(_)) | Some(Action::More) => {
                        if let Some(action) = hit {
                            self.handle_action(hwnd, action);
                        }
                    }
                    _ => {
                        let mut ui = self.ui.borrow_mut();
                        ui.more_menu_open = false;
                        ui.overlay_dirty = true;
                    }
                }
                return;
            }
            if let Some(action) = hit {
                self.handle_action(hwnd, action);
                return;
            }
            // Check horizontal/vertical position inside viewport for double click handled elsewhere
            let (ctrl_down, shift_down) = unsafe {
                (
                    GetKeyState(VK_CONTROL.0 as i32) < 0,
                    GetKeyState(VK_SHIFT.0 as i32) < 0,
                )
            };
            let Some((nx, ny)) = self.map_client_to_norm(cursor.0 as f32, cursor.1 as f32) else {
                return;
            };
            // release any active keymap hold contacts when starting a two-finger gesture
            if ctrl_down || shift_down {
                let holds: Vec<HoldContact> = {
                    let mut ui = self.ui.borrow_mut();
                    std::mem::take(&mut ui.holds)
                };
                for h in holds {
                    self.touch_up(h.id, h.x, h.y);
                }
                let vp = self.renderer.borrow().viewport;
                let vp_dims = (vp.w, vp.h);
                let scale = self.dpi();
                unsafe {
                    SetCapture(hwnd);
                }
                if ctrl_down {
                    let v0 = (80.0 * scale, 0.0);
                    let ox = v0.0 / vp_dims.0.max(1.0);
                    let oy = v0.1 / vp_dims.1.max(1.0);
                    let c3 = ((nx - ox).clamp(0.0, 1.0), (ny - oy).clamp(0.0, 1.0));
                    let c4 = ((nx + ox).clamp(0.0, 1.0), (ny + oy).clamp(0.0, 1.0));
                    self.touch_down(3, c3.0, c3.1);
                    self.touch_down(4, c4.0, c4.1);
                    let mut ui = self.ui.borrow_mut();
                    ui.dragging = true;
                    ui.gesture = Some(Gesture {
                        kind: GestureKind::PinchRotate,
                        start_cursor: cursor,
                        last_cursor: cursor,
                        center: (nx, ny),
                        v0_px: v0,
                        last_contacts: [c3, c4],
                        vp: vp_dims,
                    });
                } else {
                    let oy_px = 55.0 * scale;
                    let oy = oy_px / vp_dims.1.max(1.0);
                    let c3 = (nx.clamp(0.0, 1.0), (ny - oy).clamp(0.0, 1.0));
                    let c4 = (nx.clamp(0.0, 1.0), (ny + oy).clamp(0.0, 1.0));
                    self.touch_down(3, c3.0, c3.1);
                    self.touch_down(4, c4.0, c4.1);
                    let mut ui = self.ui.borrow_mut();
                    ui.dragging = true;
                    ui.gesture = Some(Gesture {
                        kind: GestureKind::TwoFingerDrag,
                        start_cursor: cursor,
                        last_cursor: cursor,
                        center: (nx, ny),
                        v0_px: (0.0, oy_px),
                        last_contacts: [c3, c4],
                        vp: vp_dims,
                    });
                }
                return;
            }
            unsafe {
                SetCapture(hwnd);
            }
            {
                let mut ui = self.ui.borrow_mut();
                ui.dragging = true;
                ui.gesture = None;
                ui.last_norm = (nx, ny);
            }
            self.touch_down(0, nx, ny);
        }

        fn handle_wheel(&self, wparam: WPARAM, lparam: LPARAM) {
            let delta = ((wparam.0 >> 16) as i16) as f32 / 120.0;
            let (screen_x, screen_y) = lparam_xy(lparam);
            let mut pt = POINT {
                x: screen_x,
                y: screen_y,
            };
            let (cx, cy) = unsafe {
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut pt);
                (pt.x, pt.y)
            };
            let (nx, ny) = self
                .map_client_to_norm(cx as f32, cy as f32)
                .unwrap_or((0.5, 0.5));
            let (ctrl_down, shift_down) = unsafe {
                (
                    GetKeyState(VK_CONTROL.0 as i32) < 0,
                    GetKeyState(VK_SHIFT.0 as i32) < 0,
                )
            };
            if ctrl_down {
                self.send_cmd(ControlCommand::Pinch {
                    center: NormPointAlias::new(nx, ny),
                    delta,
                });
            } else if shift_down {
                self.send_cmd(ControlCommand::Scroll {
                    origin: NormPointAlias::new(nx, ny),
                    delta_x: delta,
                    delta_y: 0.0,
                });
            } else {
                self.send_cmd(ControlCommand::Scroll {
                    origin: NormPointAlias::new(nx, ny),
                    delta_x: 0.0,
                    delta_y: delta,
                });
            }
        }

        fn handle_drop(&self, hdrop: HDROP) {
            let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) };
            let mut paths = Vec::new();
            for i in 0..count {
                let len = unsafe { DragQueryFileW(hdrop, i, None) };
                let mut buf = vec![0u16; (len + 1) as usize];
                unsafe {
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                }
                while buf.last() == Some(&0) {
                    buf.pop();
                }
                paths.push(PathBuf::from(String::from_utf16_lossy(&buf)));
            }
            unsafe { DragFinish(hdrop) };
            for path in paths {
                let ext = path
                    .extension()
                    .map(|s| s.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                match ext.as_str() {
                    "ipa" => {
                        let (udid, bridge_addr) = {
                            let ui = self.ui.borrow();
                            match ui.tabs.get(ui.active) {
                                Some(t) => {
                                    let addr = t
                                        .transfer
                                        .bridge_addr
                                        .lock()
                                        .ok()
                                        .and_then(|g| *g);
                                    (t.transfer.udid.clone(), addr)
                                }
                                None => continue,
                            }
                        };
                        let shared = Arc::clone(&self.shared);
                        let hwnd_raw = self.hwnd.0 as isize;
                        let file_name = path
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.toast(t!("正在安装 IPA: {} ...", file_name));
                        self.rt.spawn(async move {
                            let msg = match iscrcpy_core::transfer::install_ipa(
                                bridge_addr, &udid, &path,
                            )
                            .await
                            {
                                Ok(_) => t!("IPA 安装成功: {}", file_name),
                                Err(e) => t!("IPA 安装失败: {}", e),
                            };
                            if let Ok(mut s) = shared.lock() {
                                s.pending_toast = Some(msg);
                            }
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(hwnd_raw as *mut _)),
                                    WM_APP_TOAST,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        });
                    }
                    "png" | "jpg" | "jpeg" | "tif" | "tiff" => {
                        match std::fs::read(&path) {
                            Ok(bytes) => {
                                let uti = iscrcpy_core::transfer::image_uti_for_path(&path);
                                self.send_cmd(ControlCommand::SetClipboardImage {
                                    data: bytes,
                                    uti: uti.to_string(),
                                });
                                self.toast(t!(
                                    "已将图片写入设备剪贴板: {}",
                                    path.file_name().unwrap_or_default().to_string_lossy()
                                ));
                            }
                            Err(e) => self.toast(t!("读取图片失败: {}", e)),
                        }
                    }
                    _ => {
                        self.toast(t!(
                            "不支持拖放此文件类型: {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ));
                    }
                }
            }
        }

        // ---------------- hotkeys / keyboard ----------------

        fn handle_key_down(
            &self,
            hwnd: HWND,
            vk: u16,
            alt_down: bool,
            ctrl_down: bool,
            shift_down: bool,
        ) -> bool {
            if vk == 0x1B {
                let (closed_menu, exit_fs) = {
                    let mut ui = self.ui.borrow_mut();
                    if ui.more_menu_open {
                        ui.more_menu_open = false;
                        ui.overlay_dirty = true;
                        (true, false)
                    } else if ui.fullscreen {
                        (false, true)
                    } else {
                        (false, false)
                    }
                };
                if closed_menu {
                    return true;
                }
                if exit_fs {
                    self.toggle_fullscreen(hwnd);
                    return true;
                }
            }
            // Global-ish shortcuts
            if alt_down {
                match vk {
                    0x48 => {
                        self.send_cmd(ControlCommand::Home);
                        return true;
                    }
                    0x53 => {
                        self.send_cmd(ControlCommand::AppSwitcher);
                        return true;
                    }
                    0x43 => {
                        self.send_cmd(ControlCommand::ControlCenter);
                        return true;
                    }
                    0x52 => {
                        self.send_cmd(ControlCommand::Rotate { clockwise: true });
                        return true;
                    }
                    0x4D => {
                        self.send_cmd(ControlCommand::AutoConnectMirroring);
                        return true;
                    }
                    0x4C => {
                        self.send_cmd(ControlCommand::LockScreen);
                        return true;
                    }
                    0x50 => {
                        self.take_screenshot();
                        return true;
                    }
                    0x46 => {
                        self.toggle_fullscreen(hwnd);
                        return true;
                    }
                    0x47 => {
                        let (one, mode) = {
                            let mut ui = self.ui.borrow_mut();
                            ui.one_to_one = !ui.one_to_one;
                            let mode = if ui.one_to_one {
                                ScaleMode::OneToOne
                            } else {
                                ScaleMode::Fit
                            };
                            ui.overlay_dirty = true;
                            (ui.one_to_one, mode)
                        };
                        if let Ok(mut r) = self.renderer.try_borrow_mut() {
                            r.set_scale_mode(mode);
                        }
                        self.toast(if one { t!("1:1 原始像素") } else { t!("自适应窗口") });
                        return true;
                    }
                    0x42 => {
                        self.toggle_borderless(hwnd);
                        return true;
                    }
                    0x56 => {
                        self.toggle_audio_mute();
                        return true;
                    }
                    0x26 => {
                        self.adjust_audio_volume(0.1);
                        return true;
                    }
                    0x28 => {
                        self.adjust_audio_volume(-0.1);
                        return true;
                    }
                    0x45 => {
                        self.toggle_record();
                        return true;
                    }
                    0x59 => {
                        let on = {
                            let mut ui = self.ui.borrow_mut();
                            ui.sync_control = !ui.sync_control;
                            ui.overlay_dirty = true;
                            ui.sync_control
                        };
                        self.toast(if on {
                            t!("已开启多设备同步控制")
                        } else {
                            t!("已关闭多设备同步控制")
                        });
                        return true;
                    }
                    0x73 => {
                        // Alt+F4 close
                        unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            if ctrl_down && shift_down && vk == 0x52 {
                self.send_cmd(ControlCommand::Rotate { clockwise: true });
                return true;
            }
            if ctrl_down && vk == 0x56 {
                // Ctrl+V clipboard sync
                if let Some(text) = read_win_clipboard() {
                    self.send_cmd(ControlCommand::InputText { text });
                }
                return true;
            }
            if ctrl_down && vk == 0x43 {
                // Ctrl+C
                let handle = {
                    let ui = self.ui.borrow();
                    ui.tabs.get(ui.active).map(|t| t.control.clone())
                };
                if let Some(ctrl) = handle {
                    let _ = ctrl.send(ControlCommand::KeyChord {
                        usages: vec![
                            iscrcpy_core::keymap::hid_key::LEFT_GUI,
                            iscrcpy_core::keymap::hid_key::C,
                        ],
                    });
                    let rt = self.rt.clone();
                    rt.spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        if let Ok(text) = ctrl.get_clipboard().await {
                            if !text.is_empty() {
                                write_win_clipboard(&text);
                            }
                        }
                    });
                }
                return true;
            }
            if ctrl_down {
                // Ctrl+Tab / Ctrl+1..9 switch tabs
                if vk == 0x09 {
                    let mut ui = self.ui.borrow_mut();
                    if ui.tabs.len() > 1 {
                        let next = (ui.active + 1) % ui.tabs.len();
                        ui.active = next;
                        if let Some(t) = ui.tabs.get_mut(next) {
                            t.last_seq = 0;
                        }
                        ui.overlay_dirty = true;
                    }
                    return true;
                }
                if (0x31..=0x39).contains(&vk) {
                    let idx = (vk - 0x31) as usize;
                    let mut ui = self.ui.borrow_mut();
                    if idx < ui.tabs.len() {
                        ui.active = idx;
                        if let Some(t) = ui.tabs.get_mut(idx) {
                            t.last_seq = 0;
                        }
                        ui.overlay_dirty = true;
                        return true;
                    }
                }
            }
            match vk {
                0x7B => {
                    // F12? no-op
                }
                0x76 => {
                    // F7 macro record toggle
                    self.toggle_macro_recording();
                    return true;
                }
                0x77 => {
                    // F8 keymap enable
                    self.toggle_keymap_enabled();
                    return true;
                }
                0x78 => {
                    // F9 keymap overlay visibility
                    if self.keymap.is_some() {
                        let on = {
                            let mut ui = self.ui.borrow_mut();
                            ui.keymap_overlay_visible = !ui.keymap_overlay_visible;
                            ui.overlay_dirty = true;
                            ui.keymap_overlay_visible
                        };
                        self.toast(if on { t!("显示键位叠加层") } else { t!("隐藏键位叠加层") });
                    } else {
                        self.toast(t!("未加载键位配置"));
                    }
                    return true;
                }
                0x79 => {
                    // F10 replay last macro
                    self.replay_last_macro();
                    return true;
                }
                0x7A => {
                    // F11 fullscreen
                    self.toggle_fullscreen(hwnd);
                    return true;
                }
                _ => {}
            }

            // Keymapping (skip when Ctrl/Alt are held so shortcuts still work)
            if !ctrl_down && !alt_down {
                if self.handle_keymap_key(vk, true) {
                    return true;
                }
            }
            let _ = shift_down;
            false
        }

        fn handle_key_up(&self, vk: u16) -> bool {
            if self.keymap.is_some() && self.ui.borrow().keymap_enabled {
                if self.handle_keymap_key(vk, false) {
                    return true;
                }
            }
            false
        }
    }

    // normal window style: borderless-look custom frame with resizable thick frame and shadow
    fn custom_normal_style() -> WINDOW_STYLE {
        WINDOW_STYLE(
            WS_POPUP.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_SYSMENU.0
                | WS_VISIBLE.0,
        )
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wnd_proc_inner(hwnd, msg, wparam, lparam)
        }));
        match result {
            Ok(res) => res,
            Err(_) => {
                log::error!(
                    "{}",
                    t!("wnd_proc 捕获内部 panic，已安全拦截 (msg=0x{})", format!("{msg:x}"))
                );
                if msg == WM_NCCALCSIZE && wparam.0 != 0 {
                    LRESULT(0)
                } else if msg == WM_ERASEBKGND {
                    LRESULT(1)
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
        }
    }

    fn wnd_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const AppState;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        let state = unsafe { &*ptr };
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                if let Ok(r) = state.renderer.try_borrow() {
                    r.render();
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if wparam.0 as u32 != SIZE_MINIMIZED && w > 0 && h > 0 {
                    if let Ok(mut r) = state.renderer.try_borrow_mut() {
                        r.resize(w, h);
                    }
                    let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
                    if let Ok(mut ui) = state.ui.try_borrow_mut() {
                        ui.maximized = zoomed;
                        ui.overlay_dirty = true;
                    }
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
                state.dpi_cell.set(new_dpi.max(0.75));
                if let Ok(mut ui) = state.ui.try_borrow_mut() {
                    ui.dpi = new_dpi.max(0.75);
                    ui.overlay_dirty = true;
                }
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                let dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
                let (borderless, fullscreen) = state
                    .ui
                    .try_borrow()
                    .map(|ui| (ui.borderless, ui.fullscreen))
                    .unwrap_or((false, false));
                if borderless || fullscreen {
                    mmi.ptMinTrackSize.x = (320.0 * dpi) as i32;
                    mmi.ptMinTrackSize.y = (240.0 * dpi) as i32;
                } else {
                    // Leave enough room for the full "more" menu below the title bar.
                    mmi.ptMinTrackSize.x = (420.0 * dpi) as i32;
                    mmi.ptMinTrackSize.y = (432.0 * dpi) as i32;
                }
                unsafe {
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                        let mon = mi.rcMonitor;
                        let work = mi.rcWork;
                        mmi.ptMaxPosition.x = work.left - mon.left;
                        mmi.ptMaxPosition.y = work.top - mon.top;
                        mmi.ptMaxSize.x = work.right - work.left;
                        mmi.ptMaxSize.y = work.bottom - work.top;
                    }
                }
                LRESULT(0)
            }
            WM_NCCALCSIZE => {
                if wparam.0 != 0 {
                    let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
                    if zoomed {
                        unsafe {
                            let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                            let mut mi = MONITORINFO {
                                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                                ..Default::default()
                            };
                            if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                                params.rgrc[0] = mi.rcWork;
                            }
                        }
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCLBUTTONDBLCLK => {
                if wparam.0 as u32 == HTCAPTION {
                    if !state.ui.try_borrow().map(|ui| ui.fullscreen).unwrap_or(false) {
                        unsafe {
                            let zoomed = IsZoomed(hwnd).as_bool();
                            let _ = ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
                        }
                    }
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCHITTEST => {
                let (sx, sy) = lparam_xy(lparam);
                let mut pt = POINT { x: sx, y: sy };
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                let (px, py) = (pt.x, pt.y);
                let (titlebar_visible, borderless, fullscreen, dpi) = state
                    .ui
                    .try_borrow()
                    .map(|ui| (ui.titlebar_visible, ui.borderless, ui.fullscreen, ui.dpi))
                    .unwrap_or((true, false, false, 1.0));
                let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
                // Resize borders in normal mode
                if !borderless && !fullscreen && !zoomed {
                    let b = (6.0 * dpi).round().max(3.0) as i32;
                    let mut cw = RECT::default();
                    let mut ch = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut cw);
                        let _ = GetWindowRect(hwnd, &mut ch);
                    }
                    let w = cw.right - cw.left;
                    let h = cw.bottom - cw.top;
                    let left = px < b;
                    let right = px >= w - b;
                    let bottom = py >= h - b;
                    let top = py < (3.0 * dpi).round().max(2.0) as i32;
                    if top && left {
                        return LRESULT(HTTOPLEFT as isize);
                    }
                    if top && right {
                        return LRESULT(HTTOPRIGHT as isize);
                    }
                    if bottom && left {
                        return LRESULT(HTBOTTOMLEFT as isize);
                    }
                    if bottom && right {
                        return LRESULT(HTBOTTOMRIGHT as isize);
                    }
                    if left {
                        return LRESULT(HTLEFT as isize);
                    }
                    if right {
                        return LRESULT(HTRIGHT as isize);
                    }
                    if bottom {
                        return LRESULT(HTBOTTOM as isize);
                    }
                    if top {
                        return LRESULT(HTTOP as isize);
                    }
                }
                if let Ok(ui) = state.ui.try_borrow() {
                    if ui.hits.iter().any(|h| h.contains(px, py)) {
                        return LRESULT(HTCLIENT as isize);
                    }
                }
                if titlebar_visible {
                    let tbh = (36.0 * dpi).round() as i32;
                    if py < tbh {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_MOUSEMOVE => {
                let cursor = lparam_xy(lparam);
                state.handle_mouse_move(hwnd, cursor);
                LRESULT(0)
            }
            WM_NCMOUSEMOVE => {
                if let Ok(mut ui) = state.ui.try_borrow_mut() {
                    if ui.hover.take().is_some() {
                        ui.overlay_dirty = true;
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_LBUTTONDOWN => {
                let cursor = lparam_xy(lparam);
                if let Ok(mut ui) = state.ui.try_borrow_mut() {
                    ui.cursor = cursor;
                }
                state.handle_lbutton_down(hwnd, cursor);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let cursor = lparam_xy(lparam);
                state.end_drag(hwnd, cursor);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let cursor = lparam_xy(lparam);
                let in_viewport = {
                    let vp = state.renderer.borrow().viewport;
                    let x = cursor.0 as f32;
                    let y = cursor.1 as f32;
                    x >= vp.x && x <= vp.x + vp.w && y >= vp.y && y <= vp.y + vp.h
                };
                let (can_fit, prev_orient, tbh) = state
                    .ui
                    .try_borrow()
                    .map(|ui| {
                        let fit_ok = !ui.fullscreen
                            && !ui.borderless
                            && !unsafe { IsZoomed(hwnd) }.as_bool();
                        let t = ui.tabs.get(ui.active);
                        (
                            fit_ok,
                            t.and_then(|t| t.last_orientation),
                            if ui.titlebar_visible {
                                (36.0 * ui.dpi) as f64
                            } else {
                                0.0
                            },
                        )
                    })
                    .unwrap_or((false, None, 36.0));
                if !in_viewport && can_fit {
                    let frame = state
                        .ui
                        .try_borrow()
                        .ok()
                        .and_then(|ui| ui.tabs.get(ui.active).and_then(|t| t.mailbox.latest()));
                    if let Some(f) = frame {
                        fit_window_to_frame(hwnd, f.width, f.height, prev_orient, tbh);
                        if let Ok(mut ui) = state.ui.try_borrow_mut() {
                            ui.overlay_dirty = true;
                        }
                    }
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                let cursor = state.ui.try_borrow().map(|ui| ui.cursor).unwrap_or((0, 0));
                state.end_drag(hwnd, cursor);
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                if state
                    .ui
                    .try_borrow()
                    .map(|ui| ui.more_menu_open)
                    .unwrap_or(false)
                {
                    if let Ok(mut ui) = state.ui.try_borrow_mut() {
                        ui.more_menu_open = false;
                        ui.overlay_dirty = true;
                    }
                    return LRESULT(0);
                }
                let cursor = lparam_xy(lparam);
                if let Ok(mut ui) = state.ui.try_borrow_mut() {
                    ui.cursor = cursor;
                }
                if let Some((bx, by, _)) = state.binding_for_mouse(2) {
                    {
                        let mut ui = state.ui.borrow_mut();
                        ui.look_mouse_down = true;
                    }
                    state.start_look(bx, by);
                } else {
                    state.send_cmd(ControlCommand::Home);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let was_look = {
                    let mut ui = state.ui.borrow_mut();
                    let w = ui.look_mouse_down;
                    ui.look_mouse_down = false;
                    w
                };
                if was_look {
                    state.end_look_if_idle();
                }
                LRESULT(0)
            }
            WM_MBUTTONDOWN => {
                state.send_cmd(ControlCommand::AppSwitcher);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                state.handle_wheel(wparam, lparam);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wparam.0 as u16;
                let (alt_down, ctrl_down, shift_down) = unsafe {
                    (
                        msg == WM_SYSKEYDOWN || GetKeyState(VK_MENU.0 as i32) < 0,
                        GetKeyState(VK_CONTROL.0 as i32) < 0,
                        GetKeyState(VK_SHIFT.0 as i32) < 0,
                    )
                };
                if state.handle_key_down(hwnd, vk, alt_down, ctrl_down, shift_down) {
                    return LRESULT(0);
                }
                // Never forward Windows Alt menu keys or Alt+key combos to iPad: avoids stuck
                // LeftAlt modifier on iOS and iPad shortcut-HUD popups after Alt+H/Alt+S shortcuts.
                if msg == WM_SYSKEYDOWN
                    || matches!(vk, 0x12 | 0xA4 | 0xA5 | 0x5B | 0x5C)
                    || alt_down
                {
                    return LRESULT(0);
                }
                if let Some(usage) = windows_vk_to_hid(vk) {
                    state.send_cmd(ControlCommand::KeyDown { usage });
                }
                LRESULT(0)
            }
            WM_KEYUP | WM_SYSKEYUP => {
                let vk = wparam.0 as u16;
                if state.handle_key_up(vk) {
                    return LRESULT(0);
                }
                if msg == WM_SYSKEYUP || matches!(vk, 0x12 | 0xA4 | 0xA5 | 0x5B | 0x5C) {
                    // Still release non-modifier keys in case they went down before Alt was pressed.
                    if let Some(usage) = windows_vk_to_hid(vk) {
                        if (0x04..=0x65).contains(&usage) {
                            state.send_cmd(ControlCommand::KeyUp { usage });
                        }
                    }
                    return LRESULT(0);
                }
                if let Some(usage) = windows_vk_to_hid(vk) {
                    state.send_cmd(ControlCommand::KeyUp { usage });
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                let cursor = state.ui.try_borrow().map(|ui| ui.cursor).unwrap_or((0, 0));
                state.end_drag(hwnd, cursor);
                // Release any held keymap contacts so they don't get stuck when alt-tabbing.
                let holds: Vec<HoldContact> = if let Ok(mut ui) = state.ui.try_borrow_mut() {
                    ui.keymap_keys.clear();
                    ui.look_key_active = false;
                    ui.look_mouse_down = false;
                    std::mem::take(&mut ui.holds)
                } else {
                    Vec::new()
                };
                for h in holds {
                    state.touch_up(h.id, h.x, h.y);
                }
                state.end_look_if_idle();
                state.update_stick();
                LRESULT(0)
            }
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_BOSS {
                    let (hidden, prev_mute) = {
                        let ui = state.ui.borrow();
                        (ui.boss_hidden, ui.boss_prev_muted)
                    };
                    if !hidden {
                        let prev = {
                            let mut ui = state.ui.borrow_mut();
                            ui.boss_hidden = true;
                            ui.boss_prev_muted = ui.audio_muted;
                            for tab in &mut ui.tabs {
                                if let Some(a) = &tab.audio {
                                    a.set_muted(true);
                                }
                            }
                            ui.audio_muted = true;
                            ui.boss_prev_muted
                        };
                        let _ = prev;
                        unsafe {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        }
                    } else {
                        {
                            let mut ui = state.ui.borrow_mut();
                            ui.boss_hidden = false;
                            ui.audio_muted = prev_mute;
                            for tab in &mut ui.tabs {
                                if let Some(a) = &tab.audio {
                                    a.set_muted(prev_mute);
                                }
                            }
                            ui.overlay_dirty = true;
                        }
                        unsafe {
                            let _ = ShowWindow(hwnd, SW_SHOW);
                            let _ = SetForegroundWindow(hwnd);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_DROPFILES => {
                state.handle_drop(HDROP(wparam.0 as *mut _));
                LRESULT(0)
            }
            WM_APP_TOAST => {
                let msg = state.shared.lock().ok().and_then(|mut s| s.pending_toast.take());
                if let Some(msg) = msg {
                    state.toast(msg);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                // Hide immediately so the user sees instant close feedback while USB teardown runs.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    let _ = PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                state.shutdown.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn last_macro_path_owned(state: &AppState) -> Option<PathBuf> {
        state.last_macro_path.borrow().clone()
    }

    fn maybe_auto_resize(hwnd: HWND, ui_cell: &RefCell<UiState>, frame: &iscrcpy_core::video::DecodedFrame) {
        let fw = frame.width;
        let fh = frame.height;
        if fw == 0 || fh == 0 {
            return;
        }
        // Compute & update orientation bookkeeping inside a scoped borrow, then drop it BEFORE
        // calling fit_window_to_frame (SetWindowPos synchronously dispatches WM_GETMINMAXINFO/WM_SIZE,
        // whose handlers borrow ui again -> holding borrow_mut across SetWindowPos aborts the process).
        let resize_args: Option<(Option<bool>, f64)> = {
            let Ok(mut ui) = ui_cell.try_borrow_mut() else {
                return;
            };
            let titlebar_h = if ui.titlebar_visible {
                (36.0 * ui.dpi) as f64
            } else {
                0.0
            };
            let active = ui.active;
            let Some(tab) = ui.tabs.get_mut(active) else {
                return;
            };
            let orientation = fw > fh;
            let aspect = fw as f64 / fh as f64;
            let first = tab.last_orientation.is_none();
            let orientation_changed = tab.last_orientation.is_some_and(|o| o != orientation);
            let aspect_changed = tab
                .last_aspect
                .is_some_and(|a| (a - aspect).abs() / a.max(0.001) > 0.02);
            let should_resize = if first {
                let mut c = RECT::default();
                unsafe {
                    if GetClientRect(hwnd, &mut c).is_err() {
                        false
                    } else {
                        let cw = (c.right - c.left).max(1) as f64;
                        let video_ch = ((c.bottom - c.top) as f64 - titlebar_h).max(1.0);
                        let cur_aspect = cw / video_ch;
                        ((cw > video_ch) != orientation)
                            || (cur_aspect - aspect).abs() / aspect.max(0.001) > 0.04
                    }
                }
            } else {
                orientation_changed || aspect_changed
            };
            let prev = tab.last_orientation;
            if first || orientation_changed || aspect_changed {
                tab.last_orientation = Some(orientation);
                tab.last_aspect = Some(aspect);
            }
            if should_resize {
                Some((prev, titlebar_h))
            } else {
                None
            }
        };
        if let Some((prev, titlebar_h)) = resize_args {
            fit_window_to_frame(hwnd, fw, fh, prev, titlebar_h);
        }
    }

    // ---------------- window bootstrap ----------------

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);
        let class_name = windows::core::w!("iScrcpyD3D11Window");

        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH::default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ex_style = if cfg.always_on_top {
            WS_EX_TOPMOST
        } else {
            Default::default()
        };
        let style = if cfg.borderless || cfg.fullscreen {
            WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0)
        } else {
            custom_normal_style()
        };
        let initial_w = cfg.initial_width.max(380) as i32;
        let initial_h = cfg.initial_height.max(280) as i32;
        // custom chrome uses the whole window as client area (no AdjustWindowRect needed)

        let title_wide: Vec<u16> = cfg.title.encode_utf16().chain(std::iter::once(0)).collect();
        let (win_x, win_y) = match (cfg.initial_x, cfg.initial_y) {
            (Some(x), Some(y)) => (x, y),
            _ => (CW_USEDEFAULT, CW_USEDEFAULT),
        };
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            PCWSTR(title_wide.as_ptr()),
            style,
            win_x,
            win_y,
            initial_w,
            initial_h,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| t!("CreateWindowExW 失败: {}", e))?;

        // DWM dark mode + rounded corners
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner: i32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );

        let mut client_rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut client_rect);
        let cw = (client_rect.right - client_rect.left).max(1) as u32;
        let ch = (client_rect.bottom - client_rect.top).max(1) as u32;

        let mut renderer = D3D11Renderer::new(hwnd, cw, ch)?;
        renderer.sharpen = cfg.sharpen.clamp(0.0, 1.0);

        let dpi = (GetDpiForWindow(hwnd) as f32 / 96.0).max(0.75);
        renderer.set_top_inset(if !(cfg.fullscreen || cfg.borderless) {
            (36.0 * dpi).round()
        } else {
            0.0
        });
        let tabs: Vec<TabView> = cfg
            .tabs
            .into_iter()
            .map(|t| {
                if let Some(a) = &t.audio {
                    a.set_muted(cfg.audio_muted);
                    a.set_volume(cfg.audio_volume);
                }
                TabView {
                    title: t.title,
                    detail: t.detail,
                    mailbox: t.mailbox,
                    control: t.control,
                    recorder: t.recorder,
                    audio: t.audio,
                    transfer: t.transfer,
                    last_seq: 0,
                    last_orientation: None,
                    last_aspect: None,
                }
            })
            .collect();
        if tabs.is_empty() {
            return Err(t!("没有可显示的设备 Tab"));
        }
        let keymap = cfg.keymap;
        let keymap_enabled = cfg.keymap_enabled && keymap.is_some();
        let keymap_overlay_visible = cfg.keymap_overlay_visible && keymap.is_some();
        let ui = UiState {
            tabs,
            active: 0,
            hover: None,
            more_menu_open: false,
            hits: Vec::new(),
            dragging: false,
            gesture: None,
            last_norm: (0.5, 0.5),
            cursor: (0, 0),
            keymap_enabled,
            keymap_overlay_visible,
            keymap_keys: std::collections::HashSet::new(),
            active_stick: false,
            stick_pos: (0.5, 0.5),
            look_touch_active: false,
            look_pos: (0.72, 0.5),
            look_mouse_down: false,
            look_key_active: false,
            look_last_mouse: (0, 0),
            holds: Vec::new(),
            macro_rec: None,
            macro_replaying: None,
            record_started: None,
            audio_muted: cfg.audio_muted,
            audio_volume: cfg.audio_volume,
            fullscreen: cfg.fullscreen,
            borderless: cfg.borderless,
            always_on_top: cfg.always_on_top,
            maximized: false,
            titlebar_visible: !(cfg.fullscreen || cfg.borderless),
            one_to_one: false,
            show_hud: cfg.show_hud,
            sharpen: cfg.sharpen,
            sync_control: cfg.sync_control,
            boss_hidden: false,
            boss_prev_muted: false,
            normal_rect: None,
            last_hud_update: Instant::now() - std::time::Duration::from_secs(1),
            hud_text: String::new(),
            toast: None,
            overlay_dirty: true,
            dpi,
            last_mouse: (0, 0),
        };
        let last_macro_path = RefCell::new(cfg.last_macro_path.clone());
        let screenshot_dir = cfg.screenshot_dir.clone();
        let record_dir = cfg.record_dir.clone();
        let shutdown = Arc::clone(&cfg.shutdown);
        let state = Box::new(AppState {
            hwnd,
            renderer: RefCell::new(renderer),
            overlay: RefCell::new(OverlayRenderer::new()),
            ui: RefCell::new(ui),
            keymap,
            rt: rt_handle,
            shared: Arc::new(Mutex::new(SharedUi::default())),
            shutdown,
            last_macro_path,
            screenshot_dir,
            record_dir,
            dpi_cell: Cell::new(dpi),
        });
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let state_ref = &*state_ptr;

        // Drag & drop + global boss-key hotkey
        DragAcceptFiles(hwnd, true);
        let _ = RegisterHotKey(
            Some(hwnd),
            HOTKEY_BOSS,
            windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            ),
            0x48,
        );

        let _ = ShowWindow(hwnd, SW_SHOW);

        // Enter fullscreen immediately if configured
        if cfg.fullscreen {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            let _ = SetWindowPos(
                hwnd,
                None,
                mi.rcMonitor.left,
                mi.rcMonitor.top,
                mi.rcMonitor.right - mi.rcMonitor.left,
                mi.rcMonitor.bottom - mi.rcMonitor.top,
                SWP_FRAMECHANGED | SWP_SHOWWINDOW,
            );
            state_ref.ui.borrow_mut().titlebar_visible = false;
        }

        // Initial frame upload + overlay
        {
            let frame = {
                let ui = state_ref.ui.borrow();
                ui.tabs.get(ui.active).and_then(|t| t.mailbox.latest())
            };
            if let Some(frame) = frame {
                let seq = frame.seq;
                {
                    let mut ui = state_ref.ui.borrow_mut();
                    if let Some(t) = ui.tabs.get_mut(0) {
                        t.last_seq = seq;
                    }
                }
                if !cfg.fullscreen && !cfg.borderless {
                    maybe_auto_resize(hwnd, &state_ref.ui, &frame);
                }
                if let Ok(mut r) = state_ref.renderer.try_borrow_mut() {
                    r.upload_frame(&frame);
                }
            }
            state_ref.refresh_overlay();
        }

        let mut msg = MSG::default();
        let mut last_title_update = Instant::now() - std::time::Duration::from_secs(10);
        let mut shown_title = String::new();
        'main_loop: loop {
            // Event-driven wait: wake immediately when the active tab publishes a frame.
            let wake_handle = {
                let ui = state_ref.ui.borrow();
                ui.tabs.get(ui.active).and_then(|t| t.mailbox.wake_handle())
            };
            let handles: Vec<windows::Win32::Foundation::HANDLE> =
                wake_handle.into_iter().collect();
            let wait_timeout_ms = 100u32;
            let _ = MsgWaitForMultipleObjects(
                if handles.is_empty() {
                    None
                } else {
                    Some(&handles)
                },
                false,
                wait_timeout_ms,
                QS_ALLINPUT,
            );
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'main_loop;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // New frame for active tab?
            let active = state_ref.ui.borrow().active;
            let frame_opt = {
                let ui = state_ref.ui.borrow();
                let tab = ui.tabs.get(active);
                tab.and_then(|t| {
                    t.mailbox
                        .take_if_newer(t.last_seq)
                        .map(|f| (f, t.last_seq))
                })
            };
            if let Some((frame, _)) = frame_opt {
                let seq = frame.seq;
                {
                    let mut ui = state_ref.ui.borrow_mut();
                    if let Some(t) = ui.tabs.get_mut(active) {
                        t.last_seq = seq;
                    }
                }
                if !state_ref.ui.borrow().fullscreen && !state_ref.ui.borrow().borderless {
                    maybe_auto_resize(hwnd, &state_ref.ui, &frame);
                }
                let mut r = state_ref.renderer.borrow_mut();
                r.upload_frame(&frame);
                r.render();
            }

            // Shared async toast
            {
                let pending = state_ref
                    .shared
                    .lock()
                    .ok()
                    .and_then(|mut s| s.pending_toast.take());
                if let Some(text) = pending {
                    state_ref.toast(text);
                }
            }

            // Toast expiry + HUD periodic refresh
            {
                let expired = {
                    let mut ui = state_ref.ui.borrow_mut();
                    if let Some((_, t)) = &ui.toast {
                        if t.elapsed().as_millis() >= 2800 {
                            ui.toast = None;
                            ui.overlay_dirty = true;
                        }
                    }
                    ui.last_hud_update.elapsed().as_millis() >= 500
                };
                if expired {
                    state_ref.update_hud();
                    state_ref.ui.borrow_mut().last_hud_update = Instant::now();
                }
            }

            // Window title reflects active tab (only updated on change to avoid flicker)
            if last_title_update.elapsed().as_millis() >= 600 {
                let title = {
                    let ui = state_ref.ui.borrow();
                    let t = ui.tabs.get(ui.active);
                    match t {
                        Some(t) => format!("iScrcpy — {} ({})", t.title, t.detail),
                        None => "iScrcpy".to_string(),
                    }
                };
                if title != shown_title {
                    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
                    shown_title = title;
                }
                last_title_update = Instant::now();
            }

            if state_ref.ui.borrow().overlay_dirty {
                state_ref.refresh_overlay();
            }
        }

        // Cleanup
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_BOSS);
        let ui = state_ref.ui.borrow();
        let (x, y, w, h, maximized) = if ui.fullscreen {
            ui.normal_rect.map(|(x, y, w, h)| (x, y, w.max(1) as u32, h.max(1) as u32, false)).unwrap_or_else(|| {
                (0, 0, 900, 640, false)
            })
        } else {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            (
                r.left,
                r.top,
                (r.right - r.left).max(1) as u32,
                (r.bottom - r.top).max(1) as u32,
                IsZoomed(hwnd).as_bool(),
            )
        };
        let exit = WindowExit {
            x,
            y,
            width: w,
            height: h,
            maximized,
            fullscreen: ui.fullscreen,
            borderless: ui.borderless,
            always_on_top: ui.always_on_top,
            sharpen: ui.sharpen,
            audio_muted: ui.audio_muted,
            audio_volume: ui.audio_volume,
            sync_control: ui.sync_control,
            show_hud: ui.show_hud,
            keymap_enabled: ui.keymap_enabled,
            keymap_overlay_visible: ui.keymap_overlay_visible,
            last_macro_path: last_macro_path_owned(state_ref),
        };
        drop(ui);
        state_ref.shutdown.store(true, Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
        Ok(exit)
    }

}

#[cfg(not(windows))]
pub fn run_window(cfg: WindowConfig, _rt_handle: tokio::runtime::Handle) -> Result<WindowExit, String> {
    let _ = cfg;
    Err(t!("D3D11 窗口渲染器仅支持 Windows；非 Windows 平台请通过 iscrcpy-core Rust/C ABI 嵌入自定义渲染器"))
}
