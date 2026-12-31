//! Native Windows Direct3D 11 interactive mirror & USB control window for `iScrcpy`.

#[cfg(windows)]
mod d3d11;

use std::sync::Arc;
use std::time::Instant;

use iscrcpy_core::control::ControlHandle;
use iscrcpy_core::device::{DeviceInfo, DisplayMetrics};
use iscrcpy_core::video::FrameMailbox;

/// Configuration for the desktop viewer window.
#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub initial_width: u32,
    pub initial_height: u32,
    pub always_on_top: bool,
}

impl WindowConfig {
    pub fn from_device(dev: &DeviceInfo, display: &DisplayMetrics) -> Self {
        let aspect = (display.width.max(1) as f64) / (display.height.max(1) as f64);
        let h = 900u32;
        let w = ((h as f64) * aspect).round().clamp(360.0, 1400.0) as u32;
        Self {
            title: format!("{} (iOS {})", dev.name, dev.product_version),
            initial_width: w,
            initial_height: h,
            always_on_top: false,
        }
    }
}

#[cfg(windows)]
pub fn run_window(
    cfg: WindowConfig,
    mailbox: Arc<FrameMailbox>,
    control: Option<ControlHandle>,
    rt_handle: tokio::runtime::Handle,
) -> Result<(), String> {
    use std::cell::RefCell;

    use iscrcpy_core::keymap::windows_vk_to_hid;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{HBRUSH, ValidateRect};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
        GWLP_USERDATA, GetClientRect, IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW,
        PostQuitMessage, RegisterClassW, SW_SHOW, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
        TranslateMessage, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
        WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL,
        WM_PAINT, WM_QUIT, WM_RBUTTONDOWN, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSW,
        WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::{PCWSTR, w};

    const CF_UNICODETEXT: u32 = 13;

    fn read_win_clipboard() -> Option<String> {
        unsafe {
            if OpenClipboard(None).is_err() {
                return None;
            }
            let out = (|| {
                let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
                let ptr = GlobalLock(windows::Win32::Foundation::HGLOBAL(handle.0)) as *const u16;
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

    struct AppState {
        renderer: RefCell<d3d11::D3D11Renderer>,
        mailbox: Arc<FrameMailbox>,
        control: Option<ControlHandle>,
        rt: tokio::runtime::Handle,
        dragging: RefCell<bool>,
        last_norm: RefCell<(f32, f32)>,
        base_title: String,
    }

    impl AppState {
        fn map_client_to_norm(&self, lparam: LPARAM) -> Option<(f32, f32)> {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let vp = self.renderer.borrow().viewport;
            if vp.w <= 1.0 || vp.h <= 1.0 {
                return None;
            }
            // Divide by (vp.w - 1, vp.h - 1) so the rightmost and bottommost client pixels
            // (`vp.x + vp.w - 1`, `vp.y + vp.h - 1`) reach exact `1.0` instead of stopping at
            // `0.9988`, enabling exact-edge iOS Home Indicator / Control Center gestures.
            let denom_w = (vp.w - 1.0).max(1.0);
            let denom_h = (vp.h - 1.0).max(1.0);
            let nx = ((x - vp.x) / denom_w).clamp(0.0, 1.0);
            let ny = ((y - vp.y) / denom_h).clamp(0.0, 1.0);
            Some((nx, ny))
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        } as *const AppState;

        if !ptr.is_null() {
            let state = unsafe { &*ptr };
            match msg {
                WM_ERASEBKGND => {
                    return LRESULT(1);
                }
                WM_PAINT => {
                    unsafe {
                        let _ = ValidateRect(Some(hwnd), None);
                    }
                    state.renderer.borrow().render();
                    return LRESULT(0);
                }
                WM_SIZE => {
                    let w = (lparam.0 & 0xFFFF) as u32;
                    let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                    state.renderer.borrow_mut().resize(w, h);
                    state.renderer.borrow().render();
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    unsafe { SetCapture(hwnd) };
                    *state.dragging.borrow_mut() = true;
                    if let (Some(ctrl), Some((nx, ny))) =
                        (&state.control, state.map_client_to_norm(lparam))
                    {
                        *state.last_norm.borrow_mut() = (nx, ny);
                        let _ = ctrl.touch_down(0, nx, ny);
                    }
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    if *state.dragging.borrow() {
                        if let (Some(ctrl), Some((nx, ny))) =
                            (&state.control, state.map_client_to_norm(lparam))
                        {
                            *state.last_norm.borrow_mut() = (nx, ny);
                            let _ = ctrl.touch_move(0, nx, ny);
                        }
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    if *state.dragging.borrow() {
                        *state.dragging.borrow_mut() = false;
                        unsafe { let _ = ReleaseCapture(); }
                        if let (Some(ctrl), Some((nx, ny))) =
                            (&state.control, state.map_client_to_norm(lparam))
                        {
                            *state.last_norm.borrow_mut() = (nx, ny);
                            let _ = ctrl.touch_up(0, nx, ny);
                        }
                    }
                    return LRESULT(0);
                }
                WM_CAPTURECHANGED => {
                    if *state.dragging.borrow() {
                        log::debug!("WM_CAPTURECHANGED 触发，释放当前触点");
                        *state.dragging.borrow_mut() = false;
                        if let Some(ctrl) = &state.control {
                            let (nx, ny) = *state.last_norm.borrow();
                            let _ = ctrl.touch_up(0, nx, ny);
                        }
                    }
                    return LRESULT(0);
                }
                WM_RBUTTONDOWN => {
                    if let Some(ctrl) = &state.control {
                        let _ = ctrl.home();
                    }
                    return LRESULT(0);
                }
                WM_MBUTTONDOWN => {
                    if let Some(ctrl) = &state.control {
                        let _ = ctrl.app_switcher();
                    }
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam.0 >> 16) as i16) as f32 / 120.0;
                    let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                    if let Some(ctrl) = &state.control {
                        if ctrl_down {
                            let _ = ctrl.pinch(0.5, 0.5, delta);
                        } else {
                            let _ = ctrl.scroll(0.5, 0.5, 0.0, delta);
                        }
                    }
                    return LRESULT(0);
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    let vk = wparam.0 as u16;
                    let alt_down = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
                    let ctrl_down = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;

                    // Alt shortcuts mirror Android scrcpy ergonomics
                    if alt_down {
                        match vk {
                            0x48 => {
                                // Alt+H -> Home
                                if let Some(c) = &state.control {
                                    let _ = c.home();
                                }
                                return LRESULT(0);
                            }
                            0x53 => {
                                // Alt+S -> App Switcher
                                if let Some(c) = &state.control {
                                    let _ = c.app_switcher();
                                }
                                return LRESULT(0);
                            }
                            0x43 => {
                                // Alt+C -> Control Center
                                if let Some(c) = &state.control {
                                    let _ = c.control_center();
                                }
                                return LRESULT(0);
                            }
                            0x52 => {
                                // Alt+R -> Rotate 90° clockwise
                                if let Some(c) = &state.control {
                                    let _ = c.rotate(true);
                                }
                                return LRESULT(0);
                            }
                            0x4D => {
                                // Alt+M -> Auto-connect Screen Mirroring
                                if let Some(c) = &state.control {
                                    let _ = c.auto_connect_mirroring();
                                }
                                return LRESULT(0);
                            }
                            0x4C => {
                                // Alt+L -> Lock Screen
                                if let Some(c) = &state.control {
                                    let _ = c.lock_screen();
                                }
                                return LRESULT(0);
                            }
                            0x50 => {
                                // Alt+P -> Save current frame PNG screenshot
                                if let Some(frame) = state.mailbox.latest() {
                                    let ts = std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map(|d| d.as_secs())
                                        .unwrap_or(0);
                                    let fname = format!("iscrcpy_shot_{ts}.png");
                                    match frame.save_png(&fname) {
                                        Ok(()) => log::info!("已保存截图: {fname}"),
                                        Err(e) => log::warn!("保存截图失败: {e}"),
                                    }
                                }
                                return LRESULT(0);
                            }
                            _ => {}
                        }
                    }

                    // Ctrl+V -> sync Windows clipboard (including Chinese/Unicode) to iPad & Cmd+V
                    if ctrl_down && vk == 0x56 {
                        if let (Some(ctrl), Some(text)) = (&state.control, read_win_clipboard()) {
                            let _ = ctrl.input_text(text);
                        }
                        return LRESULT(0);
                    }
                    // Ctrl+C -> Cmd+C on iPad and pull iPad pasteboard back to Windows
                    if ctrl_down && vk == 0x43 {
                        if let Some(ctrl) = state.control.clone() {
                            let _ = ctrl.send(iscrcpy_core::control::ControlCommand::KeyChord {
                                usages: vec![
                                    iscrcpy_core::keymap::hid_key::LEFT_GUI,
                                    iscrcpy_core::keymap::hid_key::C,
                                ],
                            });
                            state.rt.spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                                if let Ok(text) = ctrl.get_clipboard().await {
                                    if !text.is_empty() {
                                        write_win_clipboard(&text);
                                    }
                                }
                            });
                        }
                        return LRESULT(0);
                    }

                    if let (Some(ctrl), Some(usage)) = (&state.control, windows_vk_to_hid(vk)) {
                        let _ = ctrl.key_down(usage);
                    }
                    return LRESULT(0);
                }
                WM_KEYUP | WM_SYSKEYUP => {
                    let vk = wparam.0 as u16;
                    if let (Some(ctrl), Some(usage)) = (&state.control, windows_vk_to_hid(vk)) {
                        let _ = ctrl.key_up(usage);
                    }
                    return LRESULT(0);
                }
                WM_CLOSE | WM_DESTROY => {
                    unsafe { PostQuitMessage(0) };
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);
        let class_name = w!("iScrcpyD3D11Window");

        let wc = WNDCLASSW {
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
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: cfg.initial_width as i32,
            bottom: cfg.initial_height as i32,
        };
        let _ = AdjustWindowRectEx(&mut rect, WS_OVERLAPPEDWINDOW, false, ex_style);

        let title_wide: Vec<u16> = cfg.title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            PCWSTR(title_wide.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("CreateWindowExW 失败: {e}"))?;

        let mut client_rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut client_rect);
        let cw = (client_rect.right - client_rect.left).max(1) as u32;
        let ch = (client_rect.bottom - client_rect.top).max(1) as u32;

        let renderer = d3d11::D3D11Renderer::new(hwnd, cw, ch)?;
        let state = Box::new(AppState {
            renderer: RefCell::new(renderer),
            mailbox: Arc::clone(&mailbox),
            control,
            rt: rt_handle,
            dragging: RefCell::new(false),
            last_norm: RefCell::new((0.5, 0.5)),
            base_title: cfg.title.clone(),
        });
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let state_ref = &*state_ptr;
        let mut msg = MSG::default();
        let mut last_seq = 0u64;
        if let Some(frame) = mailbox.take_if_newer(last_seq) {
            last_seq = frame.seq;
            let mut r = state_ref.renderer.borrow_mut();
            r.upload_frame(&frame);
            r.render();
        } else {
            state_ref.renderer.borrow().render();
        }

        let mut last_hud = Instant::now();

        'main_loop: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'main_loop;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if let Some(frame) = mailbox.take_if_newer(last_seq) {
                last_seq = frame.seq;
                let mut r = state_ref.renderer.borrow_mut();
                r.upload_frame(&frame);
                r.render();
            } else {
                // Sleep briefly (2ms) when idle to keep CPU <1% while maintaining <2ms wake latency
                std::thread::sleep(std::time::Duration::from_millis(2));
            }

            if last_hud.elapsed().as_millis() >= 500 {
                let stats = mailbox.stats();
                let backend = mailbox.backend_name();
                let ctrl_tag = if state_ref.control.is_some() {
                    "USB"
                } else {
                    "只读"
                };
                let hud = if stats.decoded_frames > 0 && stats.width > 0 {
                    format!(
                        "iScrcpy | {:.1} FPS | {}x{} | {} | {} | {}",
                        stats.fps, stats.width, stats.height, backend, ctrl_tag, state_ref.base_title
                    )
                } else {
                    format!(
                        "iScrcpy | {} | {} | {}",
                        backend, ctrl_tag, state_ref.base_title
                    )
                };
                let wide: Vec<u16> = hud.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
                last_hud = Instant::now();
            }
        }

        // Clean up heap-allocated AppState after exiting message loop
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }

    Ok(())
}

#[cfg(not(windows))]
pub fn run_window(
    _cfg: WindowConfig,
    _mailbox: Arc<FrameMailbox>,
    _control: Option<ControlHandle>,
    _rt_handle: tokio::runtime::Handle,
) -> Result<(), String> {
    Err("D3D11 窗口渲染器仅支持 Windows；非 Windows 平台请通过 iscrcpy-core Rust/C ABI 嵌入自定义渲染器".into())
}
