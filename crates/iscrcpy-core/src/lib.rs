//! `iscrcpy-core` — Pure-Rust open-source SDK for low-latency iOS USB control & screen mirroring.
//!
//! # Architecture
//! - **Transport (`device`, `usb`)**:
//!   - Pure-userspace CoreDevice/RSD IPv6 tunnel over USB (`usbmuxd` + `jktcp`), requiring zero
//!     `wintun` and zero iOS companion apps.
//!   - Pure-USB QuickTime CMIO (`0xFF/0x2A`) + coexistent in-process USBMux (`0xFF/0xFE`) over
//!     Windows per-device `libusb-win32` upper filter (`libusb0.dll`), keeping Apple's official
//!     drivers intact while delivering 60 FPS video and USB HID control over ONE cable with ZERO AirPlay.
//! - **Control (`control`)**: Native Apple CoreDevice `UniversalHidService` (`dtuhidd`) for 5-finger
//!   real-time touch/drag, virtual USB hardware keyboard (`mainKeyboard`), two-way `PasteboardService`
//!   (instant Chinese/Unicode input), and `OrientationService` — requiring **zero iOS app & zero signing**.
//! - **Video (`video`)**: Pluggable multi-tier video ingestion with 1-slot drop-oldest `FrameMailbox`:
//!   1. `CoreDevice` (iOS 27.0+): Native pure-USB HEVC RTP stream over userspace UDP tunnel.
//!   2. `QuickTime` (iOS 17–26 default): Pure-USB CMIO (`Valeria=true`) 60 FPS H.264 stream with
//!      100% iOS screen parity (never triggers AirPlay external video playback in Bilibili/YouTube).
//!   3. `AirPlay` (opt-in only via `--video airplay`): Built-in pure-Rust AirPlay 1/2 60 FPS receiver.
//!   4. `UsbAgent` (offline ReplayKit over `usbmux` TCP) & `Screenshot` (pure-USB DVT fallback).
//! - **Decoder (`decoder`)**: Native Windows Media Foundation low-latency H.264/HEVC decoder outputting
//!   NV12 directly for GPU shaders.

pub mod audio;
pub mod config;
pub mod control;
pub mod decoder;
pub mod device;
pub mod error;
pub mod ffi;
pub mod gamepad;
pub mod i18n;
pub mod input_map;
pub mod keymap;
pub mod macro_tool;
pub mod recorder;
pub mod transfer;
pub mod usb;
pub mod video;

use std::net::Ipv4Addr;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use idevice::usbmuxd::UsbmuxdAddr;
use tokio::sync::watch;

use crate::control::{ControlHandle, CoreDeviceController, DeviceOrientation};
use crate::audio::{AudioControl, AudioOutput};
use crate::recorder::Recorder;
use crate::device::{
    DeviceInfo, DisplayMetrics, UsbRsdTunnel, connect_usb_tunnel, connect_usb_tunnel_fast_at,
    has_usb_device_on_system_usbmuxd,
};
use crate::error::Result;
use crate::usb::libusb0::{is_filter_ready, probe_apple_device};
use crate::usb::usbmux_bridge::LocalUsbMuxBridge;
use crate::video::airplay::AirPlayOptions;
use crate::video::quicktime::{
    QuickTimeOptions, activate_and_open_quicktime, restore_normal_usb_config, run_quicktime_stream,
};
use crate::video::{FrameMailbox, StreamSink, VideoBackendKind};

/// High-level session configuration for [`Session::start`].
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// Target device UDID (`None` auto-selects first USB iOS device).
    pub udid: Option<String>,
    /// Video backend selection (`Auto` picks CoreDevice on iOS 27+, else QuickTime pure USB 60 FPS).
    pub video_backend: VideoBackendKind,
    /// Enable USB CoreDevice HID control (set `false` for `--no-control` view-only mode).
    pub enable_control: bool,
    /// Attempt to auto-mount Personalized DDI if CoreDevice services are missing.
    pub auto_mount_ddi: bool,
    /// In QuickTime USB mode, request USB PCM audio (`false` by default so iPad speakers keep playing).
    pub quicktime_audio: bool,
    /// Request USB PCM audio and play it through Windows WASAPI (auto-disabled if no endpoint).
    pub audio: bool,
    /// Start with the WASAPI playback muted.
    pub audio_muted: bool,
    /// Initial WASAPI playback volume (`0.0..=2.0`, `1.0` = 100%).
    pub audio_volume: f32,
    /// Only used when explicitly selecting `--video airplay`: automatically tap Control Center -> Screen Mirroring.
    pub auto_mirror: bool,
    /// Capture an instant USB preview frame on startup (only for AirPlay mode).
    pub enable_usb_preview: bool,
    /// AirPlay receiver name advertised on LAN (only for explicit `--video airplay`).
    pub airplay_name: String,
    /// AirPlay TCP control port.
    pub airplay_port: u16,
    /// Explicit LAN IPv4 address for AirPlay mDNS advertisement.
    pub airplay_ip: Option<Ipv4Addr>,
    /// Max negotiated mirroring resolution and FPS.
    pub max_width: u64,
    pub max_height: u64,
    pub max_fps: u64,
    /// Optional ReplayKit USB agent TCP port (default `27183`).
    pub usb_agent_port: u16,
    /// Optional MP4 recording path; recording starts immediately and can be stopped/restarted at
    /// runtime via [`Session::recorder`] / [`Recorder`].
    pub record_path: Option<PathBuf>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            udid: None,
            video_backend: VideoBackendKind::Auto,
            enable_control: true,
            auto_mount_ddi: true,
            quicktime_audio: false,
            audio: false,
            audio_muted: false,
            audio_volume: 1.0,
            auto_mirror: true,
            enable_usb_preview: true,
            airplay_name: "iScrcpy".into(),
            airplay_port: 7000,
            airplay_ip: None,
            max_width: 1920,
            max_height: 1440,
            max_fps: 60,
            usb_agent_port: video::usb_agent::DEFAULT_USB_AGENT_VIDEO_PORT,
            record_path: None,
        }
    }
}

struct QuickTimeTeardownState {
    serial: String,
    quicktime_config: u8,
}

/// Reusable per-device media resources shared across reconnects and UI consumers.
#[derive(Clone)]
pub struct SessionResources {
    pub mailbox: Arc<FrameMailbox>,
    pub recorder: Arc<Recorder>,
    pub audio_output: Option<Arc<AudioOutput>>,
}

impl SessionResources {
    pub fn new(enable_audio: bool, muted: bool, volume: f32) -> Result<Self> {
        let mailbox = FrameMailbox::new(None)?;
        let recorder = Recorder::new_shared();
        let audio_output = if enable_audio {
            match AudioOutput::start(muted, volume) {
                Ok(out) => Some(Arc::new(out)),
                Err(e) => {
                    log::warn!(
                        "{}",
                        crate::t!("WASAPI 音频输出不可用，将保留 iOS 设备扬声器发声: {}", e)
                    );
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            mailbox,
            recorder,
            audio_output,
        })
    }

    pub fn audio_control(&self) -> Option<AudioControl> {
        self.audio_output.as_ref().map(|a| a.control.clone())
    }
}

/// Active mirroring + USB control session.
pub struct Session {
    pub device: DeviceInfo,
    pub display: DisplayMetrics,
    pub selected_video: VideoBackendKind,
    pub mailbox: Arc<FrameMailbox>,
    pub control: Option<ControlHandle>,
    pub recorder: Arc<Recorder>,
    pub audio: Option<Arc<AudioOutput>>,
    /// In-process USBMux bridge address (QuickTime mode) for IPA upload / transfer helpers.
    pub usbmux_addr: Option<SocketAddr>,
    resources: SessionResources,
    stop_tx: watch::Sender<bool>,
    video_task: Option<tokio::task::JoinHandle<()>>,
    control_task: Option<tokio::task::JoinHandle<()>>,
    orient_task: Option<tokio::task::JoinHandle<()>>,
    usbmux_bridge: Option<LocalUsbMuxBridge>,
    qt_teardown: Option<QuickTimeTeardownState>,
}

impl Session {
    /// Connect to a USB iOS device, spin up USB HID control and selected video backend,
    /// and return a live [`Session`].
    pub async fn start(cfg: SessionConfig) -> Result<Self> {
        let resources = SessionResources::new(
            cfg.audio || cfg.quicktime_audio,
            cfg.audio_muted,
            cfg.audio_volume,
        )?;
        if let Some(path) = &cfg.record_path {
            resources.recorder.start(path)?;
        }
        Self::start_with_resources(cfg, resources).await
    }

    /// Start a session reusing previously allocated mailbox/recorder/audio resources
    /// (used for automatic reconnect and multi-tab UI).
    pub async fn start_with_resources(cfg: SessionConfig, resources: SessionResources) -> Result<Self> {
        // Self-heal: if a previous killed run left the iPad stuck in QuickTime Config 5 so system
        // `usbmuxd` cannot see it yet, restore normal USB config first before initial discovery.
        // Also retry once after 1.5s in case Apple Mobile Device Service just restarted after driver install.
        let mut tunnel: UsbRsdTunnel = match connect_usb_tunnel(
            cfg.udid.as_deref(),
            cfg.auto_mount_ddi,
        )
        .await
        {
            Ok(t) => t,
            Err(initial_err) => {
                if is_filter_ready(cfg.udid.as_deref()) {
                    let serial_hint = cfg.udid.clone().unwrap_or_default();
                    let stale_qt = tokio::task::spawn_blocking(move || {
                        probe_apple_device(&serial_hint)
                            .ok()
                            .filter(|id| id.quicktime_active())
                            .map(|id| (id.serial, id.active_configuration))
                    })
                    .await
                    .ok()
                    .flatten();

                    if let Some((ser, qt_cfg)) = stale_qt {
                        log::info!(
                            "{}",
                            crate::t!(
                                "检测到上次会话遗留的 QuickTime USB 配置 {}，正在恢复正常配置后重连...",
                                qt_cfg
                            )
                        );
                        tokio::task::spawn_blocking(move || {
                            restore_normal_usb_config(&ser, qt_cfg);
                        })
                        .await
                        .ok();
                        tokio::time::sleep(Duration::from_millis(1200)).await;
                        connect_usb_tunnel(cfg.udid.as_deref(), cfg.auto_mount_ddi).await?
                    } else {
                        log::info!(
                            "{}",
                            crate::t!("首次连接 USB 隧道未就绪，等待 1.5 秒后自动重试一次...")
                        );
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                        connect_usb_tunnel(cfg.udid.as_deref(), cfg.auto_mount_ddi)
                            .await
                            .map_err(|_| initial_err)?
                    }
                } else {
                    return Err(initial_err);
                }
            }
        };

        let device = tunnel.info.clone();
        let display = tunnel.query_display_metrics().await.unwrap_or_default();
        let initial_orient = DeviceOrientation::from_wire(&display.orientation);

        let mailbox = Arc::clone(&resources.mailbox);
        let recorder = Arc::clone(&resources.recorder);
        let audio = resources.audio_output.clone();
        let audio_control = resources.audio_control();
        let request_usb_audio = cfg.quicktime_audio || (cfg.audio && audio.is_some());
        let (stop_tx, stop_rx) = watch::channel(false);

        // Select highest-performance pure-USB video backend (NEVER auto-select AirPlay!)
        let selected_video = match cfg.video_backend {
            VideoBackendKind::Auto => {
                if video::coredevice::probe_supported(&mut tunnel).await {
                    VideoBackendKind::CoreDevice
                } else {
                    VideoBackendKind::QuickTime
                }
            }
            explicit => explicit,
        };

        // ====================================================================
        // Pure-USB QuickTime CMIO (0xFF/0x2A) + Coexistent USBMux (0xFF/0xFE)
        // ====================================================================
        if selected_video == VideoBackendKind::QuickTime {
            // 1. Close the pre-switch tunnel cleanly BEFORE issuing 0x40/0x52 USB re-enumeration!
            drop(tunnel);
            tokio::time::sleep(Duration::from_millis(150)).await;

            // 2. Activate hidden QuickTime USB configuration via isolated child process and open 0x2A
            let target_udid = device.udid.clone();
            let activated =
                tokio::task::spawn_blocking(move || activate_and_open_quicktime(&target_udid))
                    .await
                    .map_err(|e| {
                        crate::error::IscrcpyError::Video(crate::t!("激活 QuickTime 任务异常: {}", e))
                    })??;

            let qt_serial = activated.serial.clone();
            let qt_cfg = activated.quicktime_config;
            let qt_pid = activated.product_id;

            // Determine portrait panel dimensions for HPD1 Valeria=true DisplaySize
            let (nat_w, nat_h) = if display.native_width <= display.native_height {
                (
                    display.native_width.max(720),
                    display.native_height.max(1280),
                )
            } else {
                (
                    display.native_height.max(720),
                    display.native_width.max(1280),
                )
            };
            let qt_opts = QuickTimeOptions {
                serial: qt_serial.clone(),
                native_width: nat_w,
                native_height: nat_h,
                request_audio: request_usb_audio,
            };

            // 3. Start QuickTime USB video reader + Media Foundation decoder immediately
            let mb_qt = Arc::clone(&mailbox);
            let mb_qt_status = Arc::clone(&mailbox);
            let stop_qt = stop_rx.clone();
            let qt_sink = StreamSink {
                audio: audio_control.clone(),
                recorder: Some(Arc::clone(&recorder)),
            };
            let video_task = Some(tokio::spawn(async move {
                match run_quicktime_stream(activated, qt_opts, mb_qt, stop_qt, qt_sink).await {
                    Ok(()) => log::info!("{}", crate::t!("QuickTime 纯 USB 视频流已结束")),
                    Err(e) => log::error!("{}", crate::t!("QuickTime 纯 USB 视频流退出: {}", e)),
                }
                mb_qt_status.set_backend_name("QuickTime USB 已断开");
            }));

            // 4. Re-establish USB HID control in QuickTime Config 5.
            //    Prefer our pure-Rust in-process `LocalUsbMuxBridge` (0xFF/0xFE) FIRST because
            //    Apple Mobile Device Service almost always fails on Config 5 (`device socket io failed`);
            //    fall back to system `usbmuxd` only if `0xFE` claim is unavailable.
            let mut usbmux_bridge: Option<LocalUsbMuxBridge> = None;
            let mut usbmux_addr: Option<SocketAddr> = None;
            let mut control: Option<ControlHandle> = None;
            let mut control_task: Option<tokio::task::JoinHandle<()>> = None;
            let mut orient_task: Option<tokio::task::JoinHandle<()>> = None;

            if cfg.enable_control {
                let mut ctl_tunnel_res: Option<UsbRsdTunnel> = None;

                match LocalUsbMuxBridge::start(&qt_serial, qt_cfg, qt_pid).await {
                    Ok(bridge) => {
                        let local_addr = UsbmuxdAddr::TcpSocket(bridge.addr);
                        let mut connected = None;
                        for attempt in 1..=3 {
                            match tokio::time::timeout(
                                Duration::from_secs(7),
                                connect_usb_tunnel_fast_at(local_addr.clone(), device.clone()),
                            )
                            .await
                            {
                                Ok(Ok(t)) => {
                                    connected = Some(t);
                                    break;
                                }
                                Ok(Err(e)) => {
                                    log::warn!(
                                        "{}",
                                        crate::t!(
                                            "通过内嵌 USBMux 共存桥连接 CoreDevice 失败 (第 {}/3 次): {}",
                                            attempt,
                                            e
                                        )
                                    );
                                    if attempt < 3 {
                                        tokio::time::sleep(Duration::from_millis(450)).await;
                                    }
                                }
                                Err(_) => {
                                    log::warn!(
                                        "{}",
                                        crate::t!(
                                            "通过内嵌 USBMux 共存桥连接 CoreDevice 超时 (第 {}/3 次)",
                                            attempt
                                        )
                                    );
                                    if attempt < 3 {
                                        tokio::time::sleep(Duration::from_millis(450)).await;
                                    }
                                }
                            }
                        }
                        if let Some(t) = connected {
                            usbmux_addr = Some(bridge.addr);
                            usbmux_bridge = Some(bridge);
                            ctl_tunnel_res = Some(t);
                        } else {
                            bridge.stop().await;
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "{}",
                            crate::t!("启动内嵌 0xFE USBMux 共存桥失败，尝试回退系统 usbmuxd: {}", e)
                        );
                    }
                }

                if ctl_tunnel_res.is_none() && has_usb_device_on_system_usbmuxd(&device.udid).await
                {
                    log::info!(
                        "{}",
                        crate::t!(
                            "回退尝试在 QuickTime 隐藏配置下直连系统 usbmuxd 进行 USB HID 反控..."
                        )
                    );
                    match connect_usb_tunnel(Some(&device.udid), false).await {
                        Ok(t) => ctl_tunnel_res = Some(t),
                        Err(e) => {
                            log::warn!(
                                "{}",
                                crate::t!("回退直连系统 usbmuxd 失败（将仅视频模式继续）: {}", e)
                            );
                        }
                    }
                }

                if let Some(mut ctl_tunnel) = ctl_tunnel_res {
                    let cur_metrics = tokio::time::timeout(
                        Duration::from_secs(3),
                        ctl_tunnel.query_display_metrics(),
                    )
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or_else(|| display.clone());
                    let cur_orient = DeviceOrientation::from_wire(&cur_metrics.orientation);
                    let mut ctrl_res = None;
                    for attempt in 1..=2 {
                        match CoreDeviceController::connect(&mut ctl_tunnel, cur_orient).await {
                            Ok(ctrl) => {
                                ctrl_res = Some(ctrl.with_display_metrics(&cur_metrics));
                                break;
                            }
                            Err(e) => {
                                log::warn!(
                                    "{}",
                                    crate::t!(
                                        "QuickTime 模式下连接 USB HID 控制器失败 (第 {}/2 次): {}",
                                        attempt,
                                        e
                                    )
                                );
                                if attempt < 2 {
                                    tokio::time::sleep(Duration::from_millis(400)).await;
                                }
                            }
                        }
                    }
                    if let Some(ctrl) = ctrl_res {
                        let (handle, join) = ctrl.spawn();
                        let orient_ctrl = handle.clone();
                        let orient_mb = Arc::clone(&mailbox);
                        let mut orient_stop = stop_rx.clone();

                        // Query device orientation only when the decoded frame geometry or the
                        // QuickTime display-orientation attachment changes. Polling deviceinfo
                        // continuously can stall its RSD service on some iOS versions.
                        orient_task = Some(tokio::spawn(async move {
                            let mut ctl_tunnel = ctl_tunnel;
                            let mut last_orient = cur_orient;
                            let mut last_signal: Option<(u32, u32, u8)> = None;
                            let mut pending_query = false;
                            let mut retry_at: Option<std::time::Instant> = None;
                            let mut retry_delay = Duration::from_secs(2);
                            while !*orient_stop.borrow() {
                                tokio::select! {
                                    _ = orient_stop.changed() => break,
                                    _ = tokio::time::sleep(Duration::from_millis(120)) => {}
                                }
                                let st = orient_mb.stats();
                                let signal =
                                    (st.width, st.height, orient_mb.display_rotation_turns());
                                if st.width > 0 && st.height > 0 && last_signal != Some(signal) {
                                    last_signal = Some(signal);
                                    pending_query = true;
                                    retry_at = None;
                                    retry_delay = Duration::from_secs(2);
                                }
                                let due = pending_query
                                    && retry_at
                                        .map(|t| std::time::Instant::now() >= t)
                                        .unwrap_or(true);
                                if !due || signal.0 == 0 || signal.1 == 0 {
                                    continue;
                                }
                                // Debounce the burst of geometry changes during a rotation animation.
                                tokio::time::sleep(Duration::from_millis(180)).await;
                                match tokio::time::timeout(
                                    Duration::from_millis(1800),
                                    ctl_tunnel.query_display_metrics(),
                                )
                                .await
                                {
                                    Ok(Ok(m)) => {
                                        let no = DeviceOrientation::from_wire(&m.orientation);
                                        if no != last_orient {
                                            last_orient = no;
                                            log::info!(
                                                "{}",
                                                crate::t!(
                                                    "设备方向变化: {}",
                                                    format!("{no:?}")
                                                )
                                            );
                                            let _ = orient_ctrl.set_orientation(no);
                                        }
                                        let after_st = orient_mb.stats();
                                        let after = (
                                            after_st.width,
                                            after_st.height,
                                            orient_mb.display_rotation_turns(),
                                        );
                                        if after == signal {
                                            pending_query = false;
                                            retry_at = None;
                                        }
                                        retry_delay = Duration::from_secs(2);
                                    }
                                    Ok(Err(e)) => {
                                        log::warn!(
                                            "{}",
                                            crate::t!(
                                                "查询设备方向失败，{} 秒后重试: {}",
                                                retry_delay.as_secs(),
                                                e
                                            )
                                        );
                                        retry_at = Some(std::time::Instant::now() + retry_delay);
                                        retry_delay =
                                            (retry_delay * 2).min(Duration::from_secs(10));
                                    }
                                    Err(_) => {
                                        log::warn!(
                                            "{}",
                                            crate::t!(
                                                "查询设备方向超时，{} 秒后重试",
                                                retry_delay.as_secs()
                                            )
                                        );
                                        retry_at = Some(std::time::Instant::now() + retry_delay);
                                        retry_delay =
                                            (retry_delay * 2).min(Duration::from_secs(10));
                                    }
                                }
                            }
                        }));

                        control = Some(handle);
                        control_task = Some(join);
                    }
                }
            }

            return Ok(Self {
                device,
                display,
                selected_video,
                mailbox,
                control,
                recorder,
                audio,
                usbmux_addr,
                resources,
                stop_tx,
                video_task,
                control_task,
                orient_task,
                usbmux_bridge,
                qt_teardown: Some(QuickTimeTeardownState {
                    serial: qt_serial,
                    quicktime_config: qt_cfg,
                }),
            });
        }

        // ====================================================================
        // Non-QuickTime backends (CoreDevice iOS 27+, explicit AirPlay, UsbAgent, Screenshot)
        // ====================================================================
        let (control, control_task) = if cfg.enable_control {
            match CoreDeviceController::connect(&mut tunnel, initial_orient).await {
                Ok(ctrl) => {
                    let (handle, join) = ctrl.with_display_metrics(&display).spawn();
                    (Some(handle), Some(join))
                }
                Err(e) => {
                    log::warn!(
                        "{}",
                        crate::t!("USB HID 控制初始化失败（将以降级只读模式继续）: {}", e)
                    );
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let mb_clone = Arc::clone(&mailbox);
        let device_id = device.device_id;
        let video_task = match selected_video {
            VideoBackendKind::CoreDevice => Some(tokio::spawn(async move {
                if let Err(e) =
                    video::coredevice::run_coredevice_display_stream(tunnel, mb_clone, stop_rx)
                        .await
                {
                    log::error!("{}", crate::t!("CoreDevice DisplayStream 退出: {}", e));
                }
            })),
            VideoBackendKind::AirPlay => {
                let opts = AirPlayOptions {
                    name: cfg.airplay_name.clone(),
                    port: cfg.airplay_port,
                    width: cfg.max_width,
                    height: cfg.max_height,
                    max_fps: cfg.max_fps,
                    advertise_ip: cfg.airplay_ip,
                    ..AirPlayOptions::default()
                };
                let auto_ctrl = if cfg.auto_mirror {
                    control.clone()
                } else {
                    None
                };
                let orient_ctrl = control.clone();
                let enable_preview_fallback = cfg.enable_usb_preview;
                let preview_mb = Arc::clone(&mb_clone);
                let mut preview_stop = stop_rx.clone();
                let mut last_landscape = initial_orient.is_landscape();

                if let Some(ctrl) = auto_ctrl {
                    let am_mb = Arc::clone(&mb_clone);
                    let mut am_stop = stop_rx.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            _ = am_stop.changed() => return,
                            _ = tokio::time::sleep(Duration::from_millis(700)) => {}
                        }
                        if am_mb.stats().decoded_frames == 0 {
                            let _ = ctrl.auto_connect_mirroring();
                        }
                    });
                }

                let supervisor = tokio::spawn(async move {
                    let mut tunnel = tunnel;

                    if enable_preview_fallback && preview_mb.stats().decoded_frames == 0 {
                        match tokio::time::timeout(
                            Duration::from_millis(2500),
                            video::screenshot::capture_single_png(&mut tunnel),
                        )
                        .await
                        {
                            Ok(Ok(png)) => {
                                if let Ok(frame) = video::screenshot::decode_png_to_bgra(&png, 0) {
                                    preview_mb.publish_preview(frame);
                                }
                            }
                            Ok(Err(e)) => log::debug!("启动预热截屏跳过: {e}"),
                            Err(_) => log::debug!("启动预热截屏超时跳过"),
                        }
                    }

                    if enable_preview_fallback {
                        tokio::select! {
                            _ = preview_stop.changed() => return,
                            _ = tokio::time::sleep(Duration::from_millis(5500)) => {}
                        }

                        if !*preview_stop.borrow() && preview_mb.stats().decoded_frames == 0 {
                            preview_mb.set_backend_name("USB 预览 (等待 AirPlay / 按 Alt+M 重试)");
                            video::screenshot::run_preview_fallback_until_live(
                                &mut tunnel,
                                &preview_mb,
                                &mut preview_stop,
                            )
                            .await;
                        }
                    }

                    while !*preview_stop.borrow() {
                        tokio::select! {
                            _ = preview_stop.changed() => break,
                            _ = tokio::time::sleep(Duration::from_millis(600)) => {}
                        }
                        let st = preview_mb.stats();
                        if st.width > 0 && st.height > 0 {
                            let now_land = st.width > st.height;
                            if now_land != last_landscape {
                                last_landscape = now_land;
                                if let Ok(metrics) = tunnel.query_display_metrics().await {
                                    let new_orient =
                                        DeviceOrientation::from_wire(&metrics.orientation);
                                    if let Some(c) = &orient_ctrl {
                                        let _ = c.set_orientation(new_orient);
                                    }
                                }
                            }
                        }
                    }
                });

                Some(tokio::spawn(async move {
                    if let Err(e) =
                        video::airplay::run_airplay_receiver(opts, mb_clone, stop_rx).await
                    {
                        log::error!("{}", crate::t!("AirPlay 接收器退出: {}", e));
                    }
                    supervisor.abort();
                }))
            }
            VideoBackendKind::UsbAgent => {
                let port = cfg.usb_agent_port;
                let _tunnel_keepalive = tunnel;
                Some(tokio::spawn(async move {
                    let _keep = _tunnel_keepalive;
                    if let Err(e) =
                        video::usb_agent::run_usb_agent_stream(device_id, port, mb_clone, stop_rx)
                            .await
                    {
                        log::error!("{}", crate::t!("ReplayKit USB 视频流退出: {}", e));
                    }
                }))
            }
            VideoBackendKind::Screenshot | VideoBackendKind::Auto | VideoBackendKind::QuickTime => {
                Some(tokio::spawn(async move {
                    if let Err(e) =
                        video::screenshot::run_screenshot_stream(tunnel, mb_clone, stop_rx).await
                    {
                        log::error!("{}", crate::t!("DVT 截屏回退流退出: {}", e));
                    }
                }))
            }
        };

        Ok(Self {
            device,
            display,
            selected_video,
            mailbox,
            control,
            recorder,
            audio,
            usbmux_addr: None,
            resources,
            stop_tx,
            video_task,
            control_task,
            orient_task: None,
            usbmux_bridge: None,
            qt_teardown: None,
        })
    }

    /// Gracefully stop control, USBMux coexistence bridge, video stream, and restore normal USB
    /// configuration in strict BSOD-safe order.
    pub async fn stop(mut self) {
        let _ = self.stop_tx.send(true);

        // 1. Stop HID control first (unmounts virtual keyboard before releasing USBMux)
        self.control.take();
        if let Some(t) = self.control_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), t).await;
        }
        if let Some(t) = self.orient_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
        }

        // 2. Stop in-process USBMux bridge (closes 0xFE libusb0 handle cleanly)
        if let Some(bridge) = self.usbmux_bridge.take() {
            bridge.stop().await;
        }

        // 3. Stop video stream (QuickTime sends HPA0/HPD0, drains RELS, closes 0x2A handle cleanly)
        if let Some(t) = self.video_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), t).await;
        }
        if self.recorder.is_recording() {
            if let Err(e) = self.recorder.stop() {
                log::warn!("{}", crate::t!("退出时结束 MP4 录制失败: {}", e));
            }
        }

        // 4. ONLY AFTER ALL `libusb0` HANDLES ARE CLOSED: restore normal Apple USB config via isolated subprocess!
        if let Some(qt) = self.qt_teardown.take() {
            let _ = tokio::task::spawn_blocking(move || {
                restore_normal_usb_config(&qt.serial, qt.quicktime_config);
            })
            .await;
        }
    }

    /// Clone the reusable media resources of this session.
    pub fn resources(&self) -> SessionResources {
        self.resources.clone()
    }
}
