# iScrcpy (iOS Screen Copy)

English | [简体中文](README.zh-CN.md)

A Windows-native, **zero iOS app, no signing, no Mac** pure-USB 60 FPS real-time screen mirroring and low-latency control tool for iOS / iPadOS, plus an open-source SDK (Rust + C ABI). It is modeled after Android's [scrcpy](https://github.com/genymobile/scrcpy).

## Demo

> The demo below was recorded on a real iPad connected over USB to Windows 11. Sensitive information (device name, desktop albums and location) has been blurred.

![iScrcpy (iOS Screen Copy) pure-USB real-time mirroring and iPad control demo](docs/assets/demo.gif)

---

## Key features

- **Zero iOS app / no signing / 100% screen parity**: no WebDriverAgent or self-signed app on the iPhone/iPad, no Mac, Apple's official USB drivers are untouched, no `wintun` required.
- **Pure-USB 60 FPS video pipeline (zero AirPlay by default)**:
  - **iOS 27.0+**: automatically uses the native pure-USB `CoreDevice DisplayStream` (HEVC RTP over a userspace IPv6 UDP tunnel).
  - **iOS 17–26 (default)**: pure-Rust **QuickTime USB (`0xFF/0x2A`, `Valeria=true`)** hardware H.264 60 FPS stream — no AirPlay at all; the device and PC displays stay 100% in sync when playing Bilibili / YouTube videos, and never trigger "This video is playing on an AirPlay device" or stream teardown (requires a one-time per-device `libusb-win32` filter driver mount).
  - **Optional AirPlay mirroring (`--video airplay`)**: opt-in only; supports native Windows Bonjour broadcast on a specific physical NIC and automatic screen-connect.
  - **Offline extensions and fallbacks**: built-in `usb-agent` (ReplayKit streamed over `usbmux` TCP) and a pure-USB `DVT / ScreenCapture` screenshot stream.
- **Pure-USB ultra-low-latency control (<5ms)**: based on Apple CoreDevice userspace RSD tunnels and `UniversalHidService` (`dtuhidd`), with native **5-finger multi-touch, real-time drag, native edge gestures (swipe up the Home bar, pull down Control Center from the top-right), inertial scrolling, two-finger pinch zoom, a virtual USB hardware keyboard, two-way clipboard (instant Chinese/Unicode paste) and 90° rotation**. Under the hidden QuickTime configuration a pure-Rust `0xFE` USBMux coexistence bridge is built in, so a single cable carries both the 60 FPS video and control.
- **Windows-native low-latency rendering pipeline**: Media Foundation `CODECAPI_AVLowLatencyMode` hardware H.264/HEVC decode straight to NV12 → Direct3D 11 HLSL GPU shader rendering + a **1-slot newest-frame-overwrite mailbox** that prevents frame queue buildup.
- **USB PCM audio playback (optional `--qt-audio`)**: off by default so the iPad/iPhone speaker keeps playing; with `--qt-audio`, QuickTime pure-USB `EAT!` audio packets are parsed into 48 kHz / 16-bit stereo LPCM and played through **Windows WASAPI** with low latency, including runtime mute and volume control.
- **MP4 audio+video hot recording**: pure-Rust MP4 muxing (`avcC`/`hvcC` + Media Foundation AAC-LC encoding); start/stop recording anytime, automatic `moov` writing, orientation-matrix support and automatic segmentation on video parameter changes.
- **MuMu-style dark slim top bar + multi-device tabs**: 36px self-drawn dark integrated top bar, device tabs (online/recording/muted status), frequent-action shortcut buttons and a `...` overflow menu, status HUD and toasts; multiple USB iOS devices are managed as tabs in one window with **multi-device sync control**.
- **Game-grade interaction**: cursor-center wheel/pinch, `Ctrl+drag` two-finger zoom+rotate, `Shift+drag` two-finger pan, double-click the black bars to fit the window, 1:1 pixels, fullscreen, OBS-friendly clean borderless capture mode; visual **key/mouse mapping** (WASD stick + mouse look + tap/hold binds) and a built-in FPS key layout; XInput gamepad mapping.
- **Desktop-grade experience**: automatic reconnect on disconnect, `config.toml` persistence, screenshots straight to the Windows clipboard plus PNG saving, drag-and-drop `.ipa` install / image to device clipboard, JSON action macro recording and replay, and a global boss key (`Ctrl+Alt+H` hides and mutes instantly).
- **Embeddable open-source SDK (Rust + C ABI)**: produces both a Rust crate and `iscrcpy_core.dll` (with the standard C header [`bindings/include/iscrcpy.h`](bindings/include/iscrcpy.h) and a Python `ctypes` example), for C++ / C# / Python / Electron / Tauri integration.
- **Bilingual UI (Chinese / English)**: the window UI, CLI help and messages support 中文 / English. The language follows the system UI language automatically and can be overridden with `--lang zh|en` or the `ISCRCPY_LANG` environment variable.

---

## Quick start

### Requirements

1. **OS**: Windows 10 / 11 (x64).
2. **Apple USB drivers**: Apple Mobile Device Service installed (install iTunes or Apple Devices).
3. **iOS / iPadOS device**: connect via USB, unlock and trust this computer, and enable Developer Mode in **Settings → Privacy & Security → Developer Mode**.
4. **Per-device USB filter driver (guided automatically on first run)**: launching `iscrcpy.exe` detects the per-device `libusb-win32` filter state of the current Apple device; if missing, a dialog offers one-click UAC elevation to install it (it only writes `UpperFilters` for the target Apple composite parent device — the stock driver is not replaced), and mirroring continues automatically afterwards. Manual management:
   ```powershell
   .\target\release\iscrcpy.exe driver status      # show driver and live stack status
   .\target\release\iscrcpy.exe driver install     # elevated per-device filter install
   .\target\release\iscrcpy.exe driver uninstall   # one-click uninstall, restore stock stack
   ```

### Download prebuilt packages

Get the latest builds from [GitHub Releases](https://github.com/wellingfeng/iScrcpy/releases):

- The `latest` Release: rebuilt automatically on every push to `main` or manual run of the `Build Windows EXE` workflow, containing:
  - `iscrcpy-windows-x86_64.zip` (recommended): full portable package. Unzip keeping the directory structure and run `iscrcpy.exe` inside (includes `iscrcpy_core.dll`, the `scripts/` driver install/uninstall scripts and `drivers/libusb-win32/` driver files, which the one-click elevated driver install depends on).
  - `iscrcpy.exe`: standalone main executable (automatic filter-driver installation is unavailable without the driver scripts).
- Pushing a `v*` tag (e.g. `git tag v0.1.0 && git push origin v0.1.0`) creates a proper versioned Release with the same zip and standalone exe.

Pushes to other branches or PRs against `main` also trigger a `windows-latest` build and upload 30-day artifacts (`iscrcpy-windows-x86_64` and `iscrcpy-exe-standalone`) to the Actions run page without updating Releases.

### Build from source

A [Rust toolchain](https://rustup.rs/) (MSVC target) is required:

```powershell
cargo build --release
```

Main build outputs:
- CLI and D3D11 mirroring client: `target\release\iscrcpy.exe`
- Dynamic library (C ABI): `target\release\iscrcpy_core.dll`

---

## Common commands

```powershell
# 1. List connected USB iOS devices and detailed capability status
.\target\release\iscrcpy.exe devices
.\target\release\iscrcpy.exe info

# 2. Start live mirroring + USB control window (default pure USB 60 FPS)
.\target\release\iscrcpy.exe
.\target\release\iscrcpy.exe --always-on-top        # keep window on top
.\target\release\iscrcpy.exe --no-driver-prompt     # unattended mode, no driver popup
.\target\release\iscrcpy.exe --auto-install-driver  # skip confirmation, elevate directly
.\target\release\iscrcpy.exe --lang en              # force English UI (zh / en / auto)

# 3. MP4 audio+video recording (Alt+E or the top-bar record button toggles it live)
.\target\release\iscrcpy.exe --record recordings\demo.mp4

# 3.1 transparency/fullscreen/borderless/keymap/multi-device sync
.\target\release\iscrcpy.exe --fullscreen --sharpen 0.45
.\target\release\iscrcpy.exe --borderless                 # OBS window-capture friendly
.\target\release\iscrcpy.exe --keymap profiles\fps.json --keymap-enable
.\target\release\iscrcpy.exe --sync                       # multi-device tabs + synced control
.\target\release\iscrcpy.exe --qt-audio                  # USB audio to PC (off by default)
.\target\release\iscrcpy.exe --gamepad                    # XInput gamepad mapping
.\target\release\iscrcpy.exe --no-reconnect --no-config   # disable reconnect / config IO

# 4. View-only (no control) or manual video backend selection
.\target\release\iscrcpy.exe --no-control
.\target\release\iscrcpy.exe --video quicktime
.\target\release\iscrcpy.exe --video airplay        # optional LAN AirPlay mirroring
.\target\release\iscrcpy.exe --video screenshot     # pure-USB screenshot fallback

# 5. Scripted USB control (millisecond latency, ideal for test automation)
.\target\release\iscrcpy.exe control tap 0.5 0.5
.\target\release\iscrcpy.exe control drag 0.5 0.7 0.5 0.3
.\target\release\iscrcpy.exe control text "Hello iScrcpy"
.\target\release\iscrcpy.exe control home
.\target\release\iscrcpy.exe control rotate
.\target\release\iscrcpy.exe control screenshot shot.png
.\target\release\iscrcpy.exe control volume-up            # volume up (volume-down / volume-mute)
.\target\release\iscrcpy.exe control notification         # Notification Center
.\target\release\iscrcpy.exe control power                # power button
.\target\release\iscrcpy.exe control clipboard-image pic.png

# 5.1 action macros / keymap templates / IPA install
.\target\release\iscrcpy.exe keymap init profiles\fps.json
.\target\release\iscrcpy.exe macro info recordings\macros\macro_xxx.json
.\target\release\iscrcpy.exe macro replay recordings\macros\macro_xxx.json --speed 1.5 --loops 3
.\target\release\iscrcpy.exe install app.ipa

# 6. On-device automated acceptance (continuous USB drag + FPS/hardware-decode/bitrate benchmark)
.\target\release\iscrcpy.exe bench --duration 5 --save-frame first_frame.png
```

---

## Window interactions & shortcuts

| Action / shortcut | Function |
| :--- | :--- |
| Left click / press and drag | Single-finger touch, drag and native edge gestures (swipe up the Home bar / pull down Control Center from the top-right) |
| Mouse wheel | Inertial vertical scrolling |
| `Ctrl + wheel` | Two-finger pinch zoom |
| `Shift + wheel` | Two-finger horizontal scroll |
| `Ctrl + left drag` | Two-finger pinch zoom + rotation (around the press point) |
| `Shift + left drag` | Two-finger parallel drag |
| Double-click the black bars | Fit the window to the current aspect ratio (remove black bars) |
| Right click | Home screen (Home / `Cmd+H`) |
| Middle click | App Switcher |
| Direct keyboard input | Forwarded to the virtual USB hardware keyboard (`mainKeyboard`) |
| `Ctrl + V` | Sync the Windows clipboard (incl. Chinese / Emoji) to iOS and paste |
| `Ctrl + C` | Copy selected iOS text back to the Windows clipboard |
| `Alt + H` | Home screen |
| `Alt + S` | App Switcher |
| `Alt + C` | Control Center |
| `Alt + R` / `Ctrl + Shift + R` | Rotate the screen 90° clockwise (`Ctrl + Shift + R` as a fallback when another app globally grabs `Alt + R`) |
| `Alt + M` | Auto-connect AirPlay screen mirroring over USB HID |
| `Alt + P` | Save a PNG screenshot **and copy it to the Windows clipboard** |
| `Alt + L` | Lock screen |
| `Alt + F` / `F11` | Fullscreen / exit fullscreen |
| `Alt + G` | Toggle 1:1 native pixels / fit window |
| `Alt + B` | Clean borderless capture mode (hides the top bar, OBS window capture friendly) |
| `Alt + E` | Start / stop MP4 audio+video recording |
| `Alt + V` | Mute / unmute (controls PC playback when `--qt-audio` is on, otherwise sends the iPad mute key) |
| `Alt + ↑` / `Alt + ↓` | Volume up / down |
| `Alt + Y` | Toggle multi-device sync control |
| `F7` | Start / stop action-macro recording (JSON saved to `recordings/macros/`) |
| `F10` | Replay the last action macro |
| `F8` / `F9` | Toggle key/mouse mapping / keymap overlay display |
| `Ctrl + Tab` / `Ctrl + 1..9` | Switch multi-device tabs |
| `Ctrl + Alt + H` | Global boss key: hide the window and mute, press again to restore |

### Key/mouse mapping config (JSON)

`iscrcpy keymap init profiles\fps.json` generates the built-in FPS profile template with four binding types — `tap`, `hold`, `stick` (WASD stick), `look` (mouse right button / a chosen key for relative view) — plus `gamepad` config:

```json
{
  "name": "Built-in FPS profile",
  "opacity": 0.55,
  "show_overlay": true,
  "bindings": [
    { "type": "stick", "center": [0.16, 0.78], "radius": 0.14,
      "up": "KeyW", "down": "KeyS", "left": "KeyA", "right": "KeyD" },
    { "type": "look", "x": 0.72, "y": 0.5, "mouse_button": "right", "sensitivity": 1.0 },
    { "type": "tap", "key": "Space", "x": 0.86, "y": 0.82 },
    { "type": "hold", "key": "KeyE", "x": 0.72, "y": 0.64 }
  ],
  "gamepad": { "enabled": true, "buttons": { "a": [0.86, 0.82], "b": [0.80, 0.74] } }
}
```

### Configuration file

Window position/size, always-on-top, fullscreen, borderless, sharpen, mute, volume, HUD, sync control, keymap path and last macro path are saved automatically to `%APPDATA%\iScrcpy\config.toml`; launch arguments temporarily override them, and `--no-config` disables all read/write.

> Note: for OBS capture use "Window Capture" with the `Alt+B` clean borderless mode; a Windows virtual camera output is not built in yet (to avoid registering COM driver components).

---

## SDK integration (C / Python / Rust)

After building, embed frame capture and USB control in other languages via `target\release\iscrcpy_core.dll` and [`bindings/include/iscrcpy.h`](bindings/include/iscrcpy.h). Run the built-in Python `ctypes` example:

```powershell
python bindings\python\example_control.py
```

Rust projects can depend directly on `crates/iscrcpy-core` in this workspace and obtain a `FrameMailbox` and `ControlHandle` via `Session::start(SessionConfig::default())`.

---

## Repository layout

| Directory / file | Description |
| :--- | :--- |
| `crates/iscrcpy-core` | Core SDK (USB RSD userspace tunnels, CoreDevice HID/keyboard/clipboard/rotation, multi-tier video pipeline, Media Foundation hardware decode, C ABI exports) |
| `crates/iscrcpy-render` | Windows-native Direct3D 11 zero-copy NV12 → BGRA shader and interactive window |
| `crates/iscrcpy-cli` | `iscrcpy` CLI entry point and driver detection/guidance |
| `bindings/` | C header [`iscrcpy.h`](bindings/include/iscrcpy.h) and Python example [`example_control.py`](bindings/python/example_control.py) |
| `drivers/libusb-win32/` | Bundled signed `libusb-win32` 1.2.6.0 per-device filter driver components (LGPL) |
| `scripts/` | Per-device USB filter install/uninstall scripts (with SHA-256 verification and rollback) |
| `agent-ios/` | Optional offline pure-USB ReplayKit recording extension source and build scripts |
| `docs/ARCHITECTURE.md` | Protocol research notes and anti-blue-screen low-latency architecture notes (Chinese) |
| `docs/assets/` | README demo GIF (sensitive information blurred) |

---

## License

This project is licensed under **GPL-3.0-or-later** (see [`LICENSE`](LICENSE) and `Cargo.toml`). The bundled `libusb-win32` components under `drivers/libusb-win32/` follow their own LGPL license (see `drivers/libusb-win32/COPYING_LGPL.txt`).
