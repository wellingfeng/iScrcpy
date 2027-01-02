//! XInput gamepad -> virtual touch mapping (left stick joystick, right stick look, buttons taps).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::control::{ControlCommand, ControlHandle, NormPoint};
use crate::input_map::GamepadConfig;

const DEADZONE_SCALE: f32 = 1.0;

/// Apply radial deadzone to a raw XInput thumbstick (`-1.0..=1.0`) and re-normalize to unit-ish.
pub fn normalize_stick(x: f32, y: f32, deadzone: f32) -> Option<(f32, f32)> {
    let dz = deadzone.clamp(0.0, 0.95);
    let mag = (x * x + y * y).sqrt();
    if mag <= dz {
        return None;
    }
    let scaled = ((mag - dz) / (1.0 - dz)).min(1.0);
    Some((x / mag * scaled, y / mag * scaled * DEADZONE_SCALE))
}

fn joystick_point(cfg: &GamepadConfig, nx: f32, ny: f32) -> (f32, f32) {
    let x = (cfg.stick_center[0] + nx * cfg.stick_radius).clamp(0.02, 0.98);
    let y = (cfg.stick_center[1] + ny * cfg.stick_radius).clamp(0.02, 0.98);
    (x, y)
}

/// Runtime handle that stops the polling thread on drop.
pub struct GamepadHandle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl GamepadHandle {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for GamepadHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start polling XInput controller #0 on a dedicated thread. Returns `Err` if XInput is not
/// available on this machine.
pub fn start_gamepad(
    handle: ControlHandle,
    cfg: GamepadConfig,
) -> std::result::Result<GamepadHandle, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let stop_thread = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("iscrcpy-xinput".into())
        .spawn(move || {
            let res = poll_loop(handle, cfg, stop_thread, tx);
            if let Err(e) = res {
                log::warn!("{}", crate::t!("XInput 手柄线程退出: {}", e));
            }
        })
        .map_err(|e| crate::t!("启动 XInput 线程失败: {}", e))?;
    match rx.recv_timeout(Duration::from_secs(1)) {
        Ok(Ok(())) => Ok(GamepadHandle {
            stop,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            stop.store(true, Ordering::SeqCst);
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            stop.store(true, Ordering::SeqCst);
            let _ = thread.join();
            Err(crate::t!("XInput 初始化超时"))
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::time::Instant;

    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::PCWSTR;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct XInputGamepad {
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct XInputState {
        packet_number: u32,
        gamepad: XInputGamepad,
    }

    type XInputGetState = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

    struct XInput {
        _module: HMODULE,
        get_state: XInputGetState,
    }

    unsafe impl Send for XInput {}

    fn load_xinput() -> Option<XInput> {
        for dll in ["xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"] {
            let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
            let module = match unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                Ok(m) => m,
                Err(_) => continue,
            };
            let proc = unsafe {
                GetProcAddress(module, windows::core::PCSTR(b"XInputGetState\0".as_ptr()))
            };
            if let Some(func) = proc {
                let f: XInputGetState = unsafe { std::mem::transmute(func) };
                return Some(XInput {
                    _module: module,
                    get_state: f,
                });
            }
        }
        None
    }

    const BTN_A: u16 = 0x1000;
    const BTN_B: u16 = 0x2000;
    const BTN_X: u16 = 0x4000;
    const BTN_Y: u16 = 0x8000;
    const BTN_LB: u16 = 0x0100;
    const BTN_RB: u16 = 0x0200;
    const BTN_BACK: u16 = 0x0020;
    const BTN_START: u16 = 0x0010;

    pub fn poll_loop(
        handle: ControlHandle,
        cfg: GamepadConfig,
        stop: Arc<AtomicBool>,
        init_tx: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<(), String> {
        let Some(xinput) = load_xinput() else {
            let _ = init_tx.send(Err(crate::t!("未找到 XInput 运行时（xinput1_4.dll 等）")));
            return Err(crate::t!("未找到 XInput 运行时"));
        };
        let _ = init_tx.send(Ok(()));
        let mut prev_buttons: u16 = 0;
        let mut stick_down = false;
        let mut look_down = false;
        let mut look_pos = cfg.look_center;
        let mut last_look_move = Instant::now();
        let mut connected = false;
        while !stop.load(Ordering::Relaxed) {
            let mut state = XInputState::default();
            let rc = unsafe { (xinput.get_state)(0, &mut state) };
            if rc != 0 {
                if connected {
                    connected = false;
                    if stick_down {
                        let _ = handle.touch_up(1, cfg.stick_center[0], cfg.stick_center[1]);
                        stick_down = false;
                    }
                    if look_down {
                        let _ = handle.touch_up(2, look_pos[0], look_pos[1]);
                        look_down = false;
                    }
                    prev_buttons = 0;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            connected = true;
            let pad = state.gamepad;

            // Left stick -> joystick contact id 1
            let lx = pad.thumb_lx as f32 / 32767.0;
            let ly = -(pad.thumb_ly as f32 / 32767.0);
            match normalize_stick(lx, ly, cfg.deadzone) {
                Some((nx, ny)) => {
                    let (x, y) = joystick_point(&cfg, nx, ny);
                    if stick_down {
                        let _ = handle.touch_move(1, x, y);
                    } else {
                        let _ = handle.touch_down(1, x, y);
                        stick_down = true;
                    }
                }
                None if stick_down => {
                    let _ = handle.touch_up(1, cfg.stick_center[0], cfg.stick_center[1]);
                    stick_down = false;
                }
                None => {}
            }

            // Right stick -> relative look drag contact id 2
            let rx = pad.thumb_rx as f32 / 32767.0;
            let ry = -(pad.thumb_ry as f32 / 32767.0);
            if let Some((nx, ny)) = normalize_stick(rx, ry, cfg.deadzone) {
                let dx = nx * cfg.look_sensitivity * 0.10;
                let dy = ny * cfg.look_sensitivity * 0.10;
                if !look_down {
                    look_pos = cfg.look_center;
                    look_down = true;
                    let _ = handle.touch_down(2, look_pos[0], look_pos[1]);
                }
                let next_x = look_pos[0] + dx;
                let next_y = look_pos[1] + dy;
                if !(0.05..=0.95).contains(&next_x) || !(0.05..=0.95).contains(&next_y) {
                    let _ = handle.touch_up(2, look_pos[0], look_pos[1]);
                    look_pos = cfg.look_center;
                    let _ = handle.touch_down(2, look_pos[0], look_pos[1]);
                } else {
                    look_pos = [next_x, next_y];
                    let _ = handle.touch_move(2, look_pos[0], look_pos[1]);
                }
                last_look_move = Instant::now();
            } else if look_down && last_look_move.elapsed() >= Duration::from_millis(180) {
                let _ = handle.touch_up(2, look_pos[0], look_pos[1]);
                look_down = false;
            }

            // Buttons (rising edges)
            let pressed = pad.buttons;
            let just = pressed & !prev_buttons;
            for (mask, name) in [
                (BTN_A, "a"),
                (BTN_B, "b"),
                (BTN_X, "x"),
                (BTN_Y, "y"),
                (BTN_LB, "lb"),
                (BTN_RB, "rb"),
            ] {
                if just & mask != 0 {
                    if let Some(&[bx, by]) = cfg.buttons.get(name) {
                        let _ = handle.send(ControlCommand::Tap {
                            point: NormPoint::new(bx, by),
                        });
                    } else if name == "lb" {
                        let _ = handle.volume_down();
                    } else if name == "rb" {
                        let _ = handle.volume_up();
                    }
                }
            }
            if just & BTN_START != 0 {
                let _ = handle.home();
            }
            if just & BTN_BACK != 0 {
                let _ = handle.app_switcher();
            }
            prev_buttons = pressed;
            std::thread::sleep(Duration::from_millis(16));
        }
        if stick_down {
            let _ = handle.touch_up(1, cfg.stick_center[0], cfg.stick_center[1]);
        }
        if look_down {
            let _ = handle.touch_up(2, look_pos[0], look_pos[1]);
        }
        Ok(())
    }
}

#[cfg(windows)]
use win::poll_loop;

#[cfg(not(windows))]
fn poll_loop(
    _handle: ControlHandle,
    _cfg: GamepadConfig,
    _stop: Arc<AtomicBool>,
    init_tx: std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    let msg = crate::t!("XInput 手柄映射仅支持 Windows");
    let _ = init_tx.send(Err(msg.clone()));
    Err(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadzone_suppresses_drift_and_scales_full_tilt() {
        assert!(normalize_stick(0.05, 0.05, 0.18).is_none());
        let (x, y) = normalize_stick(1.0, 0.0, 0.18).unwrap();
        assert!((x - 1.0).abs() < 1e-5);
        assert!(y.abs() < 1e-5);
        let (x, y) = normalize_stick(0.0, -0.5, 0.0).unwrap();
        assert!(x.abs() < 1e-5);
        assert!((y + 0.5).abs() < 1e-5);
    }

    #[test]
    fn joystick_point_clamps_inside_screen() {
        let cfg = GamepadConfig::default();
        let (x, y) = joystick_point(&cfg, 5.0, -5.0);
        assert!((0.02..=0.98).contains(&x));
        assert!((0.02..=0.98).contains(&y));
    }
}
