//! High-speed USB control engine built on Apple CoreDevice `UniversalHidService` (`dtuhidd`),
//! `PasteboardService`, and `OrientationService` — zero iOS app and zero signing required.

use std::time::{Duration, Instant};

use idevice::services::core_device::hid::{
    ButtonState, DigitizerEdge, DigitizerEventType, DigitizerTarget, IndigoHidClient, KeyboardUsage,
    MainKeyboardService, TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE, TouchscreenContact,
    UniversalHidServiceClient,
};
use idevice::services::core_device::{
    GENERAL_PASTEBOARD, Orientation as DeviceControlOrientation, OrientationServiceClient,
    PasteboardServiceClient, RotationDirection,
};
use idevice::{ReadWrite, RsdService};
use tokio::sync::mpsc;

use crate::device::{DisplayMetrics, UsbRsdTunnel};
use crate::error::{IscrcpyError, Result};
use crate::keymap::{ascii_to_hid, hid_key};

/// Device UI orientation used to map visible UI coordinates `(ux, uy)` onto the iOS hardware
/// portrait digitizer panel coordinates `(px, py)` consumed by `UniversalHidService`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceOrientation {
    #[default]
    Portrait,
    LandscapeLeft,
    LandscapeRight,
    PortraitUpsideDown,
}

impl DeviceOrientation {
    pub fn from_wire(s: &str) -> Self {
        match s {
            "landscapeLeft" => Self::LandscapeLeft,
            "landscapeRight" => Self::LandscapeRight,
            "portraitUpsideDown" => Self::PortraitUpsideDown,
            _ => Self::Portrait,
        }
    }

    pub fn is_landscape(self) -> bool {
        matches!(self, Self::LandscapeLeft | Self::LandscapeRight)
    }

    /// Map visible UI-normalized `(ux, uy)` in `[0.0, 1.0]` to physical portrait normalized
    /// coordinates `(px, py)` in `[0.0, 1.0]` (used by both `UniversalHidService` and `IndigoHidClient`).
    pub fn ui_to_phys_norm(self, ux: f32, uy: f32) -> (f64, f64) {
        let ux = ux.clamp(0.0, 1.0) as f64;
        let uy = uy.clamp(0.0, 1.0) as f64;
        match self {
            Self::Portrait => (ux, uy),
            Self::LandscapeLeft => (1.0 - uy, ux),
            Self::LandscapeRight => (uy, 1.0 - ux),
            Self::PortraitUpsideDown => (1.0 - ux, 1.0 - uy),
        }
    }

    /// Map visible UI-normalized `(ux, uy)` in `[0.0, 1.0]` to physical portrait HID `0..=65535`.
    pub fn ui_to_hid(self, ux: f32, uy: f32) -> (u16, u16) {
        let (px, py) = self.ui_to_phys_norm(ux, uy);
        let hx = (px.clamp(0.0, 1.0) * 65535.0).round() as u16;
        let hy = (py.clamp(0.0, 1.0) * 65535.0).round() as u16;
        (hx, hy)
    }

    /// Map a logical UI screen edge (Bottom Home Indicator, Top Control Center, etc.) into the
    /// physical portrait `DigitizerEdge` expected by `IndigoDigitizerEvent`.
    pub fn ui_edge_to_phys(self, ui_edge: DigitizerEdge) -> DigitizerEdge {
        match (self, ui_edge) {
            (_, DigitizerEdge::None) => DigitizerEdge::None,
            (Self::Portrait, e) => e,
            (Self::LandscapeLeft, DigitizerEdge::Bottom) => DigitizerEdge::Left,
            (Self::LandscapeLeft, DigitizerEdge::Top) => DigitizerEdge::Right,
            (Self::LandscapeLeft, DigitizerEdge::Left) => DigitizerEdge::Top,
            (Self::LandscapeLeft, DigitizerEdge::Right) => DigitizerEdge::Bottom,
            (Self::LandscapeRight, DigitizerEdge::Bottom) => DigitizerEdge::Right,
            (Self::LandscapeRight, DigitizerEdge::Top) => DigitizerEdge::Left,
            (Self::LandscapeRight, DigitizerEdge::Left) => DigitizerEdge::Bottom,
            (Self::LandscapeRight, DigitizerEdge::Right) => DigitizerEdge::Top,
            (Self::PortraitUpsideDown, DigitizerEdge::Bottom) => DigitizerEdge::Top,
            (Self::PortraitUpsideDown, DigitizerEdge::Top) => DigitizerEdge::Bottom,
            (Self::PortraitUpsideDown, DigitizerEdge::Left) => DigitizerEdge::Right,
            (Self::PortraitUpsideDown, DigitizerEdge::Right) => DigitizerEdge::Left,
        }
    }

    pub fn rotated(self, clockwise: bool) -> Self {
        if clockwise {
            match self {
                Self::Portrait => Self::LandscapeRight,
                Self::LandscapeRight => Self::PortraitUpsideDown,
                Self::PortraitUpsideDown => Self::LandscapeLeft,
                Self::LandscapeLeft => Self::Portrait,
            }
        } else {
            match self {
                Self::Portrait => Self::LandscapeLeft,
                Self::LandscapeLeft => Self::PortraitUpsideDown,
                Self::PortraitUpsideDown => Self::LandscapeRight,
                Self::LandscapeRight => Self::Portrait,
            }
        }
    }
}

/// Normalized screen coordinate in `[0.0, 1.0]` along the current visible display axes.
#[derive(Debug, Clone, Copy)]
pub struct NormPoint {
    pub x: f32,
    pub y: f32,
}

impl NormPoint {
    pub fn new(x: f32, y: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        }
    }

    /// Convert to 16-bit unsigned touchscreen HID coordinates (`0..=65535`) for a given orientation.
    pub fn to_hid_for(self, orient: DeviceOrientation) -> (u16, u16) {
        orient.ui_to_hid(self.x, self.y)
    }
}

/// Control commands dispatched to the iOS device over USB with sub-5ms latency.
#[derive(Debug, Clone)]
pub enum ControlCommand {
    /// Touch down or move at normalized `(x, y)` for contact `id` (0..5).
    TouchDown { id: u8, point: NormPoint },
    /// Move active touch contact `id` to normalized `(x, y)`.
    TouchMove { id: u8, point: NormPoint },
    /// Lift touch contact `id` at normalized `(x, y)`.
    TouchUp { id: u8, point: NormPoint },
    /// Full single-finger tap at normalized `(x, y)`.
    Tap { point: NormPoint },
    /// Smooth drag/swipe from `from` to `to` over `steps` frames with `step_delay_ms`.
    Drag {
        from: NormPoint,
        to: NormPoint,
        steps: u32,
        step_delay_ms: u64,
    },
    /// Two-finger pinch centered at `center` (`delta > 0` zooms in, `delta < 0` zooms out).
    Pinch { center: NormPoint, delta: f32 },
    /// Mouse wheel vertical/horizontal scroll simulated as a crisp low-latency gesture.
    Scroll {
        origin: NormPoint,
        delta_x: f32,
        delta_y: f32,
    },
    /// Raw USB HID Keyboard usage down (Page 0x07, `0x01..=0xE7`).
    KeyDown { usage: u16 },
    /// Raw USB HID Keyboard usage up (Page 0x07, `0x01..=0xE7`).
    KeyUp { usage: u16 },
    /// Press and release a key chord (e.g. `[LEFT_GUI, H]` for Home).
    KeyChord { usages: Vec<u16> },
    /// Inject UTF-8 text (ASCII typed directly or Unicode/Chinese via Pasteboard + Cmd+V).
    InputText { text: String },
    /// Set device pasteboard text directly.
    SetClipboard { text: String },
    /// Request device pasteboard text (returned via oneshot channel).
    GetClipboard {
        reply: std::sync::Arc<
            tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<String>>>>,
        >,
    },
    /// Return to Home Screen (`Cmd+H` on virtual keyboard + bottom-edge fallback).
    Home,
    /// Open App Switcher (slow swipe from bottom edge).
    AppSwitcher,
    /// Open Control Center (swipe from top-right corner).
    ControlCenter,
    /// Lock screen (`Ctrl+Cmd+Q`).
    LockScreen,
    /// Rotate device 90 degrees clockwise (`clockwise=true`) or counter-clockwise.
    Rotate { clockwise: bool },
    /// Update tracked UI orientation for accurate UI -> physical digitizer coordinate mapping.
    SetOrientation { orientation: DeviceOrientation },
    /// Automatically open Control Center -> Screen Mirroring -> tap target AirPlay receiver.
    AutoConnectMirroring,
    /// Increase device output volume (Consumer HID 0x0C / 0xE9).
    VolumeUp,
    /// Decrease device output volume (Consumer HID 0x0C / 0xEA).
    VolumeDown,
    /// Toggle device mute (Consumer HID 0x0C / 0xE2).
    VolumeMute,
    /// Pull down Notification Center from the top-left edge.
    NotificationCenter,
    /// Press the hardware Power button (Generic Desktop 0x01 / 0x30).
    PowerButton,
    /// Replace device pasteboard with an encoded image (PNG/JPEG/TIFF bytes + UTI).
    SetClipboardImage { data: Vec<u8>, uti: String },
}

/// Asynchronous, thread-safe handle for sending control commands from UI / CLI / C ABI threads.
#[derive(Clone)]
pub struct ControlHandle {
    tx: mpsc::UnboundedSender<ControlCommand>,
}

impl ControlHandle {
    /// Build a handle backed by an externally-owned unbounded channel (used by UI command
    /// routers that survive session reconnect).
    pub fn from_sender(tx: tokio::sync::mpsc::UnboundedSender<ControlCommand>) -> Self {
        Self { tx }
    }

    pub fn send(&self, cmd: ControlCommand) -> Result<()> {
        self.tx
            .send(cmd)
            .map_err(|_| IscrcpyError::Control(crate::t!("控制通道已关闭")))
    }

    pub fn touch_down(&self, id: u8, x: f32, y: f32) -> Result<()> {
        self.send(ControlCommand::TouchDown {
            id,
            point: NormPoint::new(x, y),
        })
    }

    pub fn touch_move(&self, id: u8, x: f32, y: f32) -> Result<()> {
        self.send(ControlCommand::TouchMove {
            id,
            point: NormPoint::new(x, y),
        })
    }

    pub fn touch_up(&self, id: u8, x: f32, y: f32) -> Result<()> {
        self.send(ControlCommand::TouchUp {
            id,
            point: NormPoint::new(x, y),
        })
    }

    pub fn tap(&self, x: f32, y: f32) -> Result<()> {
        self.send(ControlCommand::Tap {
            point: NormPoint::new(x, y),
        })
    }

    pub fn drag(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        steps: u32,
        step_delay_ms: u64,
    ) -> Result<()> {
        self.send(ControlCommand::Drag {
            from: NormPoint::new(x1, y1),
            to: NormPoint::new(x2, y2),
            steps,
            step_delay_ms,
        })
    }

    pub fn scroll(&self, x: f32, y: f32, dx: f32, dy: f32) -> Result<()> {
        self.send(ControlCommand::Scroll {
            origin: NormPoint::new(x, y),
            delta_x: dx,
            delta_y: dy,
        })
    }

    pub fn pinch(&self, x: f32, y: f32, delta: f32) -> Result<()> {
        self.send(ControlCommand::Pinch {
            center: NormPoint::new(x, y),
            delta,
        })
    }

    pub fn key_down(&self, usage: u16) -> Result<()> {
        self.send(ControlCommand::KeyDown { usage })
    }

    pub fn key_up(&self, usage: u16) -> Result<()> {
        self.send(ControlCommand::KeyUp { usage })
    }

    pub fn input_text(&self, text: impl Into<String>) -> Result<()> {
        self.send(ControlCommand::InputText { text: text.into() })
    }

    pub fn set_clipboard(&self, text: impl Into<String>) -> Result<()> {
        self.send(ControlCommand::SetClipboard { text: text.into() })
    }

    pub async fn get_clipboard(&self) -> Result<String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.send(ControlCommand::GetClipboard {
            reply: std::sync::Arc::new(tokio::sync::Mutex::new(Some(tx))),
        })?;
        rx.await
            .map_err(|_| IscrcpyError::Control(crate::t!("读取剪贴板超时或通道中断")))?
    }

    pub fn home(&self) -> Result<()> {
        self.send(ControlCommand::Home)
    }

    pub fn app_switcher(&self) -> Result<()> {
        self.send(ControlCommand::AppSwitcher)
    }

    pub fn control_center(&self) -> Result<()> {
        self.send(ControlCommand::ControlCenter)
    }

    pub fn lock_screen(&self) -> Result<()> {
        self.send(ControlCommand::LockScreen)
    }

    pub fn rotate(&self, clockwise: bool) -> Result<()> {
        self.send(ControlCommand::Rotate { clockwise })
    }

    pub fn set_orientation(&self, orientation: DeviceOrientation) -> Result<()> {
        self.send(ControlCommand::SetOrientation { orientation })
    }

    pub fn auto_connect_mirroring(&self) -> Result<()> {
        self.send(ControlCommand::AutoConnectMirroring)
    }

    pub fn volume_up(&self) -> Result<()> {
        self.send(ControlCommand::VolumeUp)
    }

    pub fn volume_down(&self) -> Result<()> {
        self.send(ControlCommand::VolumeDown)
    }

    pub fn volume_mute(&self) -> Result<()> {
        self.send(ControlCommand::VolumeMute)
    }

    pub fn notification_center(&self) -> Result<()> {
        self.send(ControlCommand::NotificationCenter)
    }

    pub fn power_button(&self) -> Result<()> {
        self.send(ControlCommand::PowerButton)
    }

    pub fn set_clipboard_image(&self, data: Vec<u8>, uti: impl Into<String>) -> Result<()> {
        self.send(ControlCommand::SetClipboardImage {
            data,
            uti: uti.into(),
        })
    }
}

/// Active screen-edge gesture state for a single touch contact.
///
/// On iOS/iPadOS, `UniversalHidService` (`mainTouchscreen`, 58-byte HID reports) carries NO
/// originating screen-edge metadata (`DigitizerEdge`). On iPadOS 26 Windowed Apps, dragging up
/// from the bottom of a full-screen window via raw `UniversalHidService` grabs the window's bottom
/// resize border instead of invoking SpringBoard's Home Indicator gesture (Home / App Switcher /
/// Dock / App Switch).
///
/// Routing single-finger touches that originate on the Home Indicator bar (or top/left screen
/// edges) through `IndigoDigitizerEvent` (`com.apple.coredevice.hid.indigo`) with the
/// orientation-rotated physical `DigitizerEdge` and exact boundary snap restores 100% native
/// iOS/iPadOS edge gestures while keeping bottom corners free for intentional window resizing.
#[derive(Debug, Clone, Copy, PartialEq)]
enum EdgeSnap {
    Bottom { y_down: f32, offset: f32 },
    Top { y_down: f32, offset: f32 },
    Left { x_down: f32, offset: f32 },
}

const EDGE_SNAP_BLEND_TRAVEL: f32 = 0.15;

impl EdgeSnap {
    fn detect(point: NormPoint, width_pt: f32, height_pt: f32) -> Option<Self> {
        let w_pt = width_pt.max(320.0);
        let h_pt = height_pt.max(320.0);

        // Bottom Home Indicator bar (`x` in 0.15..=0.85, bottom 18 pt safe area):
        // - Covers the visible 5 pt Home Indicator pill (~8..13 pt above bottom edge) across all
        //   iPads & iPhones, while staying safely below app bottom bars and the iPad Dock.
        // - Deliberately leaves outer corners (`x < 0.15 || x > 0.85`) untouched so iPadOS 26's
        //   bottom-right curved window resize handle and corner controls continue working normally.
        if (0.15..=0.85).contains(&point.x) {
            let bottom_band = (18.0 / h_pt).clamp(0.016, 0.045);
            if point.y >= 1.0 - bottom_band {
                return Some(Self::Bottom {
                    y_down: point.y,
                    offset: (1.0 - point.y).max(0.0),
                });
            }
        }

        // Top edge (Control Center / Notification Center): narrow 6 pt strip above window controls.
        let top_band = (6.0 / h_pt).clamp(0.005, 0.012);
        if point.y <= top_band {
            return Some(Self::Top {
                y_down: point.y,
                offset: point.y.max(0.0),
            });
        }

        // Left edge (iOS interactive swipe-back): narrow 4 pt strip on the leftmost border.
        let left_band = (4.0 / w_pt).clamp(0.003, 0.010);
        if point.x <= left_band {
            return Some(Self::Left {
                x_down: point.x,
                offset: point.x.max(0.0),
            });
        }

        None
    }

    fn ui_edge(self) -> DigitizerEdge {
        match self {
            Self::Bottom { .. } => DigitizerEdge::Bottom,
            Self::Top { .. } => DigitizerEdge::Top,
            Self::Left { .. } => DigitizerEdge::Left,
        }
    }

    fn apply(self, point: NormPoint) -> NormPoint {
        match self {
            Self::Bottom { y_down, offset } => {
                let upward = (y_down - point.y).max(0.0);
                let blend = (1.0 - upward / EDGE_SNAP_BLEND_TRAVEL).clamp(0.0, 1.0);
                NormPoint::new(point.x, point.y + offset * blend)
            }
            Self::Top { y_down, offset } => {
                let downward = (point.y - y_down).max(0.0);
                let blend = (1.0 - downward / EDGE_SNAP_BLEND_TRAVEL).clamp(0.0, 1.0);
                NormPoint::new(point.x, point.y - offset * blend)
            }
            Self::Left { x_down, offset } => {
                let rightward = (point.x - x_down).max(0.0);
                let blend = (1.0 - rightward / EDGE_SNAP_BLEND_TRAVEL).clamp(0.0, 1.0);
                NormPoint::new(point.x - offset * blend, point.y)
            }
        }
    }
}

/// Active single-finger system edge gesture routed through `IndigoDigitizerEvent`.
#[derive(Debug, Clone, Copy)]
struct ActiveIndigoEdge {
    slot: u8,
    snap: EdgeSnap,
    orient: DeviceOrientation,
    phys_edge: DigitizerEdge,
    last_phys: (f64, f64),
}

/// CoreDevice USB HID + Indigo Edge Digitizer + Pasteboard + Orientation worker driving live input.
pub struct CoreDeviceController {
    uhid: UniversalHidServiceClient<Box<dyn ReadWrite>>,
    indigo: Option<IndigoHidClient<Box<dyn ReadWrite>>>,
    keyboard: Option<MainKeyboardService>,
    pasteboard: Option<PasteboardServiceClient<Box<dyn ReadWrite>>>,
    orientation_svc: Option<OrientationServiceClient<Box<dyn ReadWrite>>>,
    orientation: DeviceOrientation,
    short_side_pt: f32,
    long_side_pt: f32,
    active_contacts: [Option<(u16, u16)>; 5],
    edge_snaps: [Option<EdgeSnap>; 5],
    indigo_edge: Option<ActiveIndigoEdge>,
    last_contact_sent: Instant,
}

impl CoreDeviceController {
    /// Connect to CoreDevice HID, Indigo edge digitizer, virtual keyboard, pasteboard, and
    /// orientation services over RSD.
    pub async fn connect(
        tunnel: &mut UsbRsdTunnel,
        initial_orientation: DeviceOrientation,
    ) -> Result<Self> {
        if !tunnel.has_service("com.apple.coredevice.hid.universalhidservice") {
            return Err(IscrcpyError::DdiUnavailable(crate::t!(
                "设备未暴露 com.apple.coredevice.hid.universalhidservice，请确认已开启开发者模式并挂载 Personalized DDI"
            )));
        }

        let mut uhid = tokio::time::timeout(
            Duration::from_secs(8),
            UniversalHidServiceClient::connect_rsd(&mut tunnel.adapter, &mut tunnel.handshake),
        )
        .await
        .map_err(|_| IscrcpyError::Control(crate::t!("连接 UniversalHid 超时")))?
        .map_err(|e| IscrcpyError::Control(crate::t!("连接 UniversalHid 失败: {}", e)))?;

        let indigo = if tunnel.has_service("com.apple.coredevice.hid.indigo") {
            match tokio::time::timeout(
                Duration::from_secs(4),
                IndigoHidClient::connect_rsd(&mut tunnel.adapter, &mut tunnel.handshake),
            )
            .await
            {
                Ok(Ok(client)) => {
                    log::info!(
                        "{}",
                        crate::t!("已连接原生边缘手势通道 (IndigoDigitizerEvent)")
                    );
                    Some(client)
                }
                Ok(Err(e)) => {
                    log::warn!(
                        "{}",
                        crate::t!("连接 Indigo 边缘手势通道失败（将回退普通触控）: {}", e)
                    );
                    None
                }
                Err(_) => {
                    log::warn!(
                        "{}",
                        crate::t!("连接 Indigo 边缘手势通道超时（将回退普通触控）")
                    );
                    None
                }
            }
        } else {
            None
        };

        let keyboard =
            match tokio::time::timeout(Duration::from_secs(5), uhid.create_main_keyboard()).await {
                Ok(Ok(kb)) => {
                    log::info!("{}", crate::t!("已挂载虚拟 USB 硬件键盘 (mainKeyboard)"));
                    Some(kb)
                }
                Ok(Err(e)) => {
                    log::warn!(
                        "{}",
                        crate::t!("创建 mainKeyboard 失败（触控仍可用）: {}", e)
                    );
                    None
                }
                Err(_) => {
                    log::warn!("{}", crate::t!("创建 mainKeyboard 超时（触控仍可用）"));
                    None
                }
            };

        let pasteboard = tokio::time::timeout(
            Duration::from_secs(3),
            PasteboardServiceClient::connect_rsd(&mut tunnel.adapter, &mut tunnel.handshake),
        )
        .await
        .ok()
        .and_then(|r| r.ok());
        let mut orientation_svc = None;
        for attempt in 1..=2 {
            match tokio::time::timeout(
                Duration::from_secs(3),
                OrientationServiceClient::connect_rsd(&mut tunnel.adapter, &mut tunnel.handshake),
            )
            .await
            {
                Ok(Ok(client)) => {
                    log::info!("{}", crate::t!("已连接硬件方向控制服务 (devicecontrol)"));
                    orientation_svc = Some(client);
                    break;
                }
                Ok(Err(e)) => {
                    log::warn!(
                        "{}",
                        crate::t!("连接硬件方向控制服务失败 (第 {}/2 次): {}", attempt, e)
                    );
                }
                Err(_) => {
                    log::warn!(
                        "{}",
                        crate::t!("连接硬件方向控制服务超时 (第 {}/2 次)", attempt)
                    );
                }
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }

        Ok(Self {
            uhid,
            indigo,
            keyboard,
            pasteboard,
            orientation_svc,
            orientation: initial_orientation,
            short_side_pt: 744.0,
            long_side_pt: 1133.0,
            active_contacts: [None; 5],
            edge_snaps: [None; 5],
            indigo_edge: None,
            last_contact_sent: Instant::now(),
        })
    }

    /// Calibrate Home Indicator & screen-edge gesture hit zones from the device's real display points.
    pub fn with_display_metrics(mut self, metrics: &DisplayMetrics) -> Self {
        let scale = metrics.scale.max(1) as f32;
        let nw = metrics.native_width.max(metrics.width).max(1) as f32;
        let nh = metrics.native_height.max(metrics.height).max(1) as f32;
        let short_px = metrics.native_width.min(metrics.native_height);
        let long_px = metrics.native_width.max(metrics.native_height);
        if short_px > 0 && long_px > 0 {
            self.short_side_pt = (short_px as f32 / scale).max(320.0);
            self.long_side_pt = (long_px as f32 / scale).max(480.0);
        } else {
            self.short_side_pt = (nw.min(nh) / scale).max(320.0);
            self.long_side_pt = (nw.max(nh) / scale).max(480.0);
        }
        self
    }

    fn current_size_pt(&self) -> (f32, f32) {
        if self.orientation.is_landscape() {
            (self.long_side_pt, self.short_side_pt)
        } else {
            (self.short_side_pt, self.long_side_pt)
        }
    }

    fn has_active_contacts(&self) -> bool {
        self.active_contacts.iter().any(Option::is_some)
    }

    /// Spawn background control loop and return a cloneable [`ControlHandle`].
    pub fn spawn(mut self) -> (ControlHandle, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<ControlCommand>();
        let join = tokio::spawn(async move {
            let mut keepalive = tokio::time::interval(Duration::from_millis(250));
            keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let maybe_cmd = if self.has_active_contacts() {
                    tokio::select! {
                        cmd = rx.recv() => cmd,
                        _ = keepalive.tick() => {
                            // Refresh stationary held touches (e.g. holding the Home Indicator drag
                            // halfway up to enter App Switcher) so backboardd never lifts the contact.
                            if self.last_contact_sent.elapsed() >= Duration::from_millis(220) {
                                if let Err(e) = self.flush_contacts(None).await {
                                    log::debug!("触点保活刷新失败: {e}");
                                }
                            }
                            continue;
                        }
                    }
                } else {
                    rx.recv().await
                };

                let Some(mut current) = maybe_cmd else {
                    break;
                };

                // Coalesce bursty TouchMove events for the same contact so mouse drags stay zero-lag.
                if let ControlCommand::TouchMove { id, .. } = current {
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            ControlCommand::TouchMove { id: nid, .. } if nid == id => {
                                current = next;
                            }
                            other => {
                                if let Err(e) = self.execute(current).await {
                                    log::warn!("{}", crate::t!("控制指令执行失败: {}", e));
                                }
                                current = other;
                                break;
                            }
                        }
                    }
                }
                if let Err(e) = self.execute(current).await {
                    log::warn!("{}", crate::t!("控制指令执行失败: {}", e));
                }
            }
            self.shutdown().await;
        });
        (ControlHandle { tx }, join)
    }

    /// Execute a single control command immediately.
    pub async fn execute(&mut self, cmd: ControlCommand) -> Result<()> {
        let orient = self.orientation;
        match cmd {
            ControlCommand::TouchDown { id, point } => {
                let slot = (id as usize).min(4);
                // Release any orphaned Indigo edge contact before starting a new touch.
                if self.indigo_edge.is_some() {
                    self.release_active_indigo_edge().await;
                }
                let is_fresh_single = !self.has_active_contacts();
                let snap = if is_fresh_single {
                    let (w_pt, h_pt) = self.current_size_pt();
                    EdgeSnap::detect(point, w_pt, h_pt)
                } else {
                    None
                };

                if let (Some(snap), Some(indigo)) = (snap, self.indigo.as_mut()) {
                    let mapped = snap.apply(point);
                    let phys = orient.ui_to_phys_norm(mapped.x, mapped.y);
                    let phys_edge = orient.ui_edge_to_phys(snap.ui_edge());
                    log::debug!(
                        "TouchDown(Indigo) slot={slot} raw=({:.4},{:.4}) mapped=({:.4},{:.4}) phys=({:.4},{:.4}) edge={phys_edge:?} orient={orient:?}",
                        point.x,
                        point.y,
                        mapped.x,
                        mapped.y,
                        phys.0,
                        phys.1
                    );
                    indigo
                        .send_digitizer(
                            phys,
                            None,
                            DigitizerEventType::Start,
                            phys_edge,
                            DigitizerTarget::MainScreen,
                        )
                        .await?;
                    self.indigo_edge = Some(ActiveIndigoEdge {
                        slot: slot as u8,
                        snap,
                        orient,
                        phys_edge,
                        last_phys: phys,
                    });
                    return Ok(());
                }

                self.edge_snaps[slot] = snap;
                let mapped = snap.map_or(point, |s| s.apply(point));
                let hid = mapped.to_hid_for(orient);
                log::debug!(
                    "TouchDown slot={slot} raw=({:.4},{:.4}) mapped=({:.4},{:.4}) hid={hid:?} orient={orient:?} snap={snap:?}",
                    point.x,
                    point.y,
                    mapped.x,
                    mapped.y
                );
                self.active_contacts[slot] = Some(hid);
                self.flush_contacts(None).await?;
            }
            ControlCommand::TouchMove { id, point } => {
                let slot = (id as usize).min(4);
                if let Some(active) = self.indigo_edge.as_mut().filter(|a| a.slot == slot as u8) {
                    let mapped = active.snap.apply(point);
                    let phys = active.orient.ui_to_phys_norm(mapped.x, mapped.y);
                    active.last_phys = phys;
                    let phys_edge = active.phys_edge;
                    if let Some(indigo) = self.indigo.as_mut() {
                        indigo
                            .send_digitizer(
                                phys,
                                None,
                                DigitizerEventType::Position,
                                phys_edge,
                                DigitizerTarget::MainScreen,
                            )
                            .await?;
                    }
                    return Ok(());
                }
                let mapped = self.edge_snaps[slot].map_or(point, |s| s.apply(point));
                self.active_contacts[slot] = Some(mapped.to_hid_for(orient));
                self.flush_contacts(None).await?;
            }
            ControlCommand::TouchUp { id, point } => {
                let slot = (id as usize).min(4);
                if self.indigo_edge.is_some_and(|a| a.slot == slot as u8) {
                    let active = self.indigo_edge.take().unwrap();
                    let mapped = active.snap.apply(point);
                    let phys = active.orient.ui_to_phys_norm(mapped.x, mapped.y);
                    log::debug!(
                        "TouchUp(Indigo) slot={slot} raw=({:.4},{:.4}) mapped=({:.4},{:.4}) phys=({:.4},{:.4}) edge={:?}",
                        point.x,
                        point.y,
                        mapped.x,
                        mapped.y,
                        phys.0,
                        phys.1,
                        active.phys_edge
                    );
                    if let Some(indigo) = self.indigo.as_mut() {
                        indigo
                            .send_digitizer(
                                phys,
                                None,
                                DigitizerEventType::End,
                                active.phys_edge,
                                DigitizerTarget::MainScreen,
                            )
                            .await?;
                    }
                    return Ok(());
                }
                let mapped = self.edge_snaps[slot].map_or(point, |s| s.apply(point));
                let coords = mapped.to_hid_for(orient);
                log::debug!(
                    "TouchUp slot={slot} raw=({:.4},{:.4}) mapped=({:.4},{:.4}) hid={coords:?}",
                    point.x,
                    point.y,
                    mapped.x,
                    mapped.y
                );
                self.flush_contacts(Some((slot as u8, coords))).await?;
                self.active_contacts[slot] = None;
                self.edge_snaps[slot] = None;
            }
            ControlCommand::Tap { point } => {
                let (x, y) = point.to_hid_for(orient);
                self.uhid.tap(x, y).await?;
            }
            ControlCommand::Drag {
                from,
                to,
                steps,
                step_delay_ms,
            } => {
                let (x1, y1) = from.to_hid_for(orient);
                let (x2, y2) = to.to_hid_for(orient);
                self.uhid
                    .drag(x1, y1, x2, y2, steps.max(2), step_delay_ms)
                    .await?;
            }
            ControlCommand::Scroll {
                origin,
                delta_x,
                delta_y,
            } => {
                // Convert scroll delta into a snappy touch drag so iOS inertia kicks in naturally.
                let dx = (delta_x * 0.14).clamp(-0.35, 0.35);
                let dy = (delta_y * 0.16).clamp(-0.35, 0.35);
                let target = NormPoint::new(origin.x + dx, origin.y + dy);
                let (x1, y1) = origin.to_hid_for(orient);
                let (x2, y2) = target.to_hid_for(orient);
                self.uhid.drag(x1, y1, x2, y2, 6, 8).await?;
            }
            ControlCommand::Pinch { center, delta } => {
                let half_start = if delta >= 0.0 { 0.06 } else { 0.18 };
                let half_end = if delta >= 0.0 { 0.18 } else { 0.06 };
                let steps = 8u32;
                for i in 0..=steps {
                    let t = i as f32 / steps as f32;
                    let r = half_start + (half_end - half_start) * t;
                    let p1 = NormPoint::new(center.x - r, center.y - r * 0.5).to_hid_for(orient);
                    let p2 = NormPoint::new(center.x + r, center.y + r * 0.5).to_hid_for(orient);
                    let contacts = [
                        TouchscreenContact {
                            identity: 0,
                            touching: true,
                            x: p1.0,
                            y: p1.1,
                        },
                        TouchscreenContact {
                            identity: 1,
                            touching: true,
                            x: p2.0,
                            y: p2.1,
                        },
                    ];
                    self.uhid.send_multitouch(&contacts, None).await?;
                    tokio::time::sleep(Duration::from_millis(12)).await;
                }
                let p1 = NormPoint::new(center.x - half_end, center.y - half_end * 0.5)
                    .to_hid_for(orient);
                let p2 = NormPoint::new(center.x + half_end, center.y + half_end * 0.5)
                    .to_hid_for(orient);
                let release = [
                    TouchscreenContact {
                        identity: 0,
                        touching: false,
                        x: p1.0,
                        y: p1.1,
                    },
                    TouchscreenContact {
                        identity: 1,
                        touching: false,
                        x: p2.0,
                        y: p2.1,
                    },
                ];
                self.uhid.send_multitouch(&release, None).await?;
            }
            ControlCommand::KeyDown { usage } => {
                if let (Some(kb), Ok(u)) = (self.keyboard.as_mut(), KeyboardUsage::new(usage)) {
                    if let Err(e) = self.uhid.main_keyboard_key_down(kb, u).await {
                        log::debug!("mainKeyboard key_down({usage:#x}) 未生效: {e}");
                    }
                }
            }
            ControlCommand::KeyUp { usage } => {
                if let (Some(kb), Ok(u)) = (self.keyboard.as_mut(), KeyboardUsage::new(usage)) {
                    if let Err(e) = self.uhid.main_keyboard_key_up(kb, u).await {
                        log::debug!("mainKeyboard key_up({usage:#x}) 未生效: {e}");
                    }
                }
            }
            ControlCommand::KeyChord { usages } => {
                self.press_chord(&usages).await?;
            }
            ControlCommand::InputText { text } => {
                if text.is_ascii() && text.len() <= 48 && self.keyboard.is_some() {
                    for ch in text.chars() {
                        if let Some((usage, shift)) = ascii_to_hid(ch) {
                            if shift {
                                self.press_chord(&[hid_key::LEFT_SHIFT, usage]).await?;
                            } else {
                                self.press_chord(&[usage]).await?;
                            }
                            tokio::time::sleep(Duration::from_millis(12)).await;
                        }
                    }
                } else {
                    // Unicode / Chinese / long text: instant pasteboard write + Cmd+V!
                    if let Some(pb) = self.pasteboard.as_mut() {
                        pb.set_text(&text, GENERAL_PASTEBOARD).await?;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        self.press_chord(&[hid_key::LEFT_GUI, hid_key::V]).await?;
                    }
                }
            }
            ControlCommand::SetClipboard { text } => {
                if let Some(pb) = self.pasteboard.as_mut() {
                    pb.set_text(&text, GENERAL_PASTEBOARD).await?;
                }
            }
            ControlCommand::GetClipboard { reply } => {
                let res = if let Some(pb) = self.pasteboard.as_mut() {
                    pb.get(GENERAL_PASTEBOARD)
                        .await
                        .map(|snap| snap.text().unwrap_or_default())
                        .map_err(IscrcpyError::from)
                } else {
                    Err(IscrcpyError::Unsupported(crate::t!("Pasteboard 服务不可用")))
                };
                if let Some(tx) = reply.lock().await.take() {
                    let _ = tx.send(res);
                }
            }
            ControlCommand::Home => {
                if self.indigo.is_some() {
                    match self
                        .indigo_edge_drag(
                            orient,
                            DigitizerEdge::Bottom,
                            (0.5, 1.0),
                            (0.5, 0.32),
                            10,
                            10,
                            0,
                        )
                        .await
                    {
                        Ok(()) => return Ok(()),
                        Err(e) => log::warn!(
                            "{}",
                            crate::t!("Indigo 底部上滑回主屏失败，尝试回退方案: {}", e)
                        ),
                    }
                }
                if self.keyboard.is_some()
                    && self
                        .press_chord(&[hid_key::LEFT_GUI, hid_key::H])
                        .await
                        .is_ok()
                {
                    return Ok(());
                }
                let (x1, y1) = orient.ui_to_hid(0.5, 1.0);
                let (x2, y2) = orient.ui_to_hid(0.5, 0.30);
                self.uhid.drag(x1, y1, x2, y2, 10, 12).await?;
            }
            ControlCommand::AppSwitcher => {
                if self.indigo.is_some() {
                    match self
                        .indigo_edge_drag(
                            orient,
                            DigitizerEdge::Bottom,
                            (0.5, 0.995),
                            (0.5, 0.70),
                            24,
                            22,
                            500,
                        )
                        .await
                    {
                        Ok(()) => return Ok(()),
                        Err(e) => log::warn!(
                            "{}",
                            crate::t!("Indigo 底部慢拉停顿打开多任务失败，尝试回退方案: {}", e)
                        ),
                    }
                }
                let (x1, y1) = orient.ui_to_hid(0.5, 0.995);
                let (x2, y2) = orient.ui_to_hid(0.5, 0.70);
                let steps = 24u32;
                for i in 0..=steps {
                    let t = i as f64 / steps as f64;
                    let x = (x1 as f64 + (x2 as f64 - x1 as f64) * t).round() as u16;
                    let y = (y1 as f64 + (y2 as f64 - y1 as f64) * t).round() as u16;
                    self.uhid
                        .send_touchscreen(TOUCHSCREEN_STATE_CONTACT, x, y, None)
                        .await?;
                    tokio::time::sleep(Duration::from_millis(22)).await;
                }
                let hold_start = Instant::now();
                while hold_start.elapsed() < Duration::from_millis(500) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    self.uhid
                        .send_touchscreen(TOUCHSCREEN_STATE_CONTACT, x2, y2, None)
                        .await?;
                }
                self.uhid
                    .send_touchscreen(TOUCHSCREEN_STATE_RELEASE, x2, y2, None)
                    .await?;
            }
            ControlCommand::ControlCenter => {
                if self.indigo.is_some() {
                    self.indigo_edge_drag(
                        orient,
                        DigitizerEdge::Top,
                        (0.92, 0.0),
                        (0.92, 0.35),
                        10,
                        14,
                        0,
                    )
                    .await?;
                } else {
                    let (x1, y1) = orient.ui_to_hid(0.92, 0.0);
                    let (x2, y2) = orient.ui_to_hid(0.92, 0.30);
                    self.uhid.drag(x1, y1, x2, y2, 12, 15).await?;
                }
            }
            ControlCommand::LockScreen => {
                if self.keyboard.is_some() {
                    self.press_chord(&[hid_key::LEFT_CTRL, hid_key::LEFT_GUI, hid_key::Q])
                        .await?;
                }
            }
            ControlCommand::Rotate { clockwise } => {
                let Some(ori) = self.orientation_svc.as_mut() else {
                    return Err(IscrcpyError::Unsupported(crate::t!(
                        "硬件方向控制服务不可用（无法执行 Alt+R 旋转）"
                    )));
                };
                let dir = if clockwise {
                    RotationDirection::Right
                } else {
                    RotationDirection::Left
                };
                let state = ori.rotate(dir).await?;
                self.orientation = match state.orientation {
                    DeviceControlOrientation::Portrait => DeviceOrientation::Portrait,
                    DeviceControlOrientation::PortraitUpsideDown => {
                        DeviceOrientation::PortraitUpsideDown
                    }
                    DeviceControlOrientation::LandscapeLeft => DeviceOrientation::LandscapeLeft,
                    DeviceControlOrientation::LandscapeRight => DeviceOrientation::LandscapeRight,
                    _ => self.orientation.rotated(clockwise),
                };
                log::info!(
                    "{}",
                    crate::t!(
                        "硬件旋转成功: {} -> {} (非平面={}, 方向锁定={})",
                        format!("{:?}", dir),
                        format!("{:?}", state.orientation),
                        format!("{:?}", state.non_flat_orientation),
                        state.locked
                    )
                );
                if state.locked {
                    log::warn!(
                        "{}",
                        crate::t!("设备方向锁定已开启，系统可能会把画面恢复为原方向")
                    );
                }
            }
            ControlCommand::SetOrientation { orientation } => {
                if self.orientation != orientation {
                    log::info!(
                        "{}",
                        crate::t!("触控坐标系已同步至方向: {}", format!("{orientation:?}"))
                    );
                    self.orientation = orientation;
                }
            }
            ControlCommand::AutoConnectMirroring => {
                // 1. Swipe down Control Center from UI top-right (orientation-aware!)
                let (cc_x1, cc_y1) = orient.ui_to_hid(0.92, 0.0);
                let (cc_x2, cc_y2) = orient.ui_to_hid(0.92, 0.30);
                self.uhid.drag(cc_x1, cc_y1, cc_x2, cc_y2, 12, 15).await?;
                tokio::time::sleep(Duration::from_millis(750)).await;

                // 2. Tap Screen Mirroring tile (coordinates calibrated for both Portrait & Landscape)
                let (tile_ux, tile_uy) = if orient.is_landscape() {
                    (0.790, 0.388)
                } else {
                    (0.685, 0.258)
                };
                let (tx, ty) = orient.ui_to_hid(tile_ux, tile_uy);
                self.uhid.tap(tx, ty).await?;
                tokio::time::sleep(Duration::from_millis(1100)).await;

                // 3. Tap first AirPlay receiver row ('iScrcpy') in the Screen Mirroring sheet
                let (row_ux, row_uy) = if orient.is_landscape() {
                    (0.800, 0.480)
                } else {
                    (0.679, 0.315)
                };
                let (rx, ry) = orient.ui_to_hid(row_ux, row_uy);
                self.uhid.tap(rx, ry).await?;
                tokio::time::sleep(Duration::from_millis(850)).await;

                // 4. Cleanly dismiss the Screen Mirroring sheet & Control Center by tapping
                //    the empty leftmost dimming margin (no app icons underneath in either orientation).
                let (dx, dy) = orient.ui_to_hid(0.04, 0.50);
                self.uhid.tap(dx, dy).await?;
                tokio::time::sleep(Duration::from_millis(250)).await;
                self.uhid.tap(dx, dy).await?;
            }
            ControlCommand::VolumeUp => {
                self.send_indigo_button(0x0C, 0xE9).await?;
            }
            ControlCommand::VolumeDown => {
                self.send_indigo_button(0x0C, 0xEA).await?;
            }
            ControlCommand::VolumeMute => {
                self.send_indigo_button(0x0C, 0xE2).await?;
            }
            ControlCommand::NotificationCenter => {
                if self.indigo.is_some() {
                    self.indigo_edge_drag(
                        orient,
                        DigitizerEdge::Top,
                        (0.06, 0.0),
                        (0.06, 0.82),
                        14,
                        14,
                        0,
                    )
                    .await?;
                } else {
                    let (x1, y1) = orient.ui_to_hid(0.06, 0.0);
                    let (x2, y2) = orient.ui_to_hid(0.06, 0.55);
                    self.uhid.drag(x1, y1, x2, y2, 14, 14).await?;
                }
            }
            ControlCommand::PowerButton => {
                self.send_indigo_button(0x01, 0x30).await?;
            }
            ControlCommand::SetClipboardImage { data, uti } => {
                if let Some(pb) = self.pasteboard.as_mut() {
                    pb.set_image(&data, &uti, GENERAL_PASTEBOARD).await?;
                } else {
                    return Err(IscrcpyError::Unsupported(crate::t!("Pasteboard 服务不可用")));
                }
            }
        }
        Ok(())
    }

    async fn send_indigo_button(&mut self, usage_page: u64, usage_code: u64) -> Result<()> {
        let Some(indigo) = self.indigo.as_mut() else {
            return Err(IscrcpyError::Unsupported(crate::t!(
                "Indigo 硬件按键通道不可用（无法发送音量/电源按键）"
            )));
        };
        indigo
            .send_button(usage_page, usage_code, ButtonState::Down)
            .await?;
        tokio::time::sleep(Duration::from_millis(40)).await;
        indigo
            .send_button(usage_page, usage_code, ButtonState::Up)
            .await?;
        Ok(())
    }

    async fn flush_contacts(&mut self, releasing: Option<(u8, (u16, u16))>) -> Result<()> {
        // Fast single-finger path when only one contact is involved
        let active_count = self.active_contacts.iter().filter(|c| c.is_some()).count();
        if let Some((rel_id, (rx, ry))) = releasing {
            if active_count <= 1 {
                self.uhid
                    .send_touchscreen(TOUCHSCREEN_STATE_RELEASE, rx, ry, None)
                    .await?;
                self.last_contact_sent = Instant::now();
                return Ok(());
            }
            let mut list = Vec::with_capacity(active_count);
            for (i, slot) in self.active_contacts.iter().enumerate() {
                if i as u8 == rel_id {
                    list.push(TouchscreenContact {
                        identity: rel_id,
                        touching: false,
                        x: rx,
                        y: ry,
                    });
                } else if let Some((x, y)) = *slot {
                    list.push(TouchscreenContact {
                        identity: i as u8,
                        touching: true,
                        x,
                        y,
                    });
                }
            }
            self.uhid.send_multitouch(&list, None).await?;
            self.last_contact_sent = Instant::now();
            return Ok(());
        }

        if active_count == 1 {
            if let Some((_, Some((x, y)))) = self
                .active_contacts
                .iter()
                .enumerate()
                .find(|(_, c)| c.is_some())
            {
                self.uhid
                    .send_touchscreen(TOUCHSCREEN_STATE_CONTACT, *x, *y, None)
                    .await?;
                self.last_contact_sent = Instant::now();
            }
            return Ok(());
        }

        let mut list = Vec::with_capacity(active_count);
        for (i, slot) in self.active_contacts.iter().enumerate() {
            if let Some((x, y)) = *slot {
                list.push(TouchscreenContact {
                    identity: i as u8,
                    touching: true,
                    x,
                    y,
                });
            }
        }
        if !list.is_empty() {
            self.uhid.send_multitouch(&list, None).await?;
            self.last_contact_sent = Instant::now();
        }
        Ok(())
    }

    async fn press_chord(&mut self, usages: &[u16]) -> Result<()> {
        let Some(kb) = self.keyboard.as_mut() else {
            return Err(IscrcpyError::Unsupported(crate::t!("虚拟键盘服务不可用")));
        };
        let valid: Vec<KeyboardUsage> = usages
            .iter()
            .filter_map(|&u| KeyboardUsage::new(u).ok())
            .collect();
        if valid.is_empty() {
            return Ok(());
        }
        let modifiers: Vec<KeyboardUsage> = valid
            .iter()
            .copied()
            .filter(|u| is_modifier_usage(u.raw()))
            .collect();
        let keys: Vec<KeyboardUsage> = valid
            .iter()
            .copied()
            .filter(|u| !is_modifier_usage(u.raw()))
            .collect();

        if !modifiers.is_empty() {
            self.uhid
                .set_main_keyboard_usages(kb, modifiers.iter().copied())
                .await
                .map_err(|e| IscrcpyError::Control(crate::t!("mainKeyboard 按下修饰键失败: {}", e)))?;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        self.uhid
            .set_main_keyboard_usages(kb, valid.iter().copied())
            .await
            .map_err(|e| IscrcpyError::Control(crate::t!("mainKeyboard 发送组合键失败: {}", e)))?;
        tokio::time::sleep(Duration::from_millis(120)).await;
        if !keys.is_empty() && !modifiers.is_empty() {
            let _ = self
                .uhid
                .set_main_keyboard_usages(kb, modifiers.iter().copied())
                .await;
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
        self.uhid
            .set_main_keyboard_usages(kb, std::iter::empty())
            .await
            .map_err(|e| IscrcpyError::Control(crate::t!("mainKeyboard 释放按键失败: {}", e)))?;
        Ok(())
    }

    async fn indigo_edge_drag(
        &mut self,
        orient: DeviceOrientation,
        ui_edge: DigitizerEdge,
        from: (f32, f32),
        to: (f32, f32),
        steps: u32,
        step_ms: u64,
        pause_ms: u64,
    ) -> Result<()> {
        let Some(indigo) = self.indigo.as_mut() else {
            return Ok(());
        };
        let phys_edge = orient.ui_edge_to_phys(ui_edge);
        let start_phys = orient.ui_to_phys_norm(from.0, from.1);
        indigo
            .send_digitizer(
                start_phys,
                None,
                DigitizerEventType::Start,
                phys_edge,
                DigitizerTarget::MainScreen,
            )
            .await?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        for _ in 0..2 {
            indigo
                .send_digitizer(
                    start_phys,
                    None,
                    DigitizerEventType::Position,
                    phys_edge,
                    DigitizerTarget::MainScreen,
                )
                .await?;
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
        let steps = steps.max(1);
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let ux = from.0 + (to.0 - from.0) * t;
            let uy = from.1 + (to.1 - from.1) * t;
            let phys = orient.ui_to_phys_norm(ux, uy);
            indigo
                .send_digitizer(
                    phys,
                    None,
                    DigitizerEventType::Position,
                    phys_edge,
                    DigitizerTarget::MainScreen,
                )
                .await?;
            if step_ms > 0 {
                tokio::time::sleep(Duration::from_millis(step_ms)).await;
            }
        }
        let end_phys = orient.ui_to_phys_norm(to.0, to.1);
        if pause_ms > 0 {
            let hold_for = Duration::from_millis(pause_ms);
            let hold_start = Instant::now();
            while hold_start.elapsed() < hold_for {
                let remaining = hold_for.saturating_sub(hold_start.elapsed());
                let tick = Duration::from_millis(16).min(remaining);
                if tick.is_zero() {
                    break;
                }
                tokio::time::sleep(tick).await;
                indigo
                    .send_digitizer(
                        end_phys,
                        None,
                        DigitizerEventType::Position,
                        phys_edge,
                        DigitizerTarget::MainScreen,
                    )
                    .await?;
            }
        }
        indigo
            .send_digitizer(
                end_phys,
                None,
                DigitizerEventType::End,
                phys_edge,
                DigitizerTarget::MainScreen,
            )
            .await?;
        Ok(())
    }

    async fn release_active_indigo_edge(&mut self) {
        if let Some(active) = self.indigo_edge.take() {
            if let Some(indigo) = self.indigo.as_mut() {
                let _ = indigo
                    .send_digitizer(
                        active.last_phys,
                        None,
                        DigitizerEventType::End,
                        active.phys_edge,
                        DigitizerTarget::MainScreen,
                    )
                    .await;
            }
        }
    }

    /// Cleanly release any active edge contact and remove the virtual keyboard service on exit.
    pub async fn shutdown(&mut self) {
        self.release_active_indigo_edge().await;
        if let Some(kb) = self.keyboard.as_mut() {
            let _ = self.uhid.remove_main_keyboard(kb).await;
        }
    }
}

fn is_modifier_usage(raw: u8) -> bool {
    (0xE0..=0xE7).contains(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_modifier_usages_are_distinguished_from_regular_keys() {
        for m in [0xE0, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7] {
            assert!(is_modifier_usage(m));
        }
        for k in [0x04, 0x0B, 0x19, 0x14, 0x28, 0x2C] {
            assert!(!is_modifier_usage(k));
        }
        for m in [0xE0u16, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7] {
            assert!(KeyboardUsage::new(m).is_ok());
        }
    }

    #[test]
    fn home_indicator_snaps_to_exact_bottom_edge_and_blends_smoothly() {
        // iPad mini/Air landscape: 1133x744 pt (2266x1488 @2x)
        let w_pt = 1133.0;
        let h_pt = 744.0;

        // Visible Home Indicator bar sits at y=0.9825..0.9892, x=0.36..0.64
        let down = NormPoint::new(0.50, 0.986);
        let snap = EdgeSnap::detect(down, w_pt, h_pt).expect("should detect Home Indicator bar");
        assert_eq!(snap.ui_edge(), DigitizerEdge::Bottom);
        let p0 = snap.apply(down);
        assert_eq!(p0.y, 1.0);
        assert_eq!(DeviceOrientation::LandscapeLeft.ui_to_hid(p0.x, p0.y).0, 0);
        assert_eq!(
            DeviceOrientation::LandscapeLeft.ui_edge_to_phys(snap.ui_edge()),
            DigitizerEdge::Left
        );

        // Pure horizontal drag along the bar stays flush at y=1.000 (no accidental upward jump)
        let horiz = snap.apply(NormPoint::new(0.82, 0.986));
        assert_eq!(horiz.x, 0.82);
        assert_eq!(horiz.y, 1.0);

        // Upward drag moves strictly monotonically and reaches exact 1:1 tracking by y<=0.83
        let mut prev_y = p0.y;
        for step in 1..=30 {
            let raw_y = 0.986 - (step as f32) * 0.015;
            let mapped = snap.apply(NormPoint::new(0.50, raw_y));
            assert!(
                mapped.y < prev_y,
                "must be strictly monotonic at step {step}"
            );
            prev_y = mapped.y;
        }
        let high = snap.apply(NormPoint::new(0.50, 0.65));
        assert!((high.y - 0.65).abs() < 1e-6);
    }

    #[test]
    fn normal_bottom_ui_dock_and_window_resize_handles_are_not_hijacked() {
        let w_pt = 1133.0;
        let h_pt = 744.0;

        // Bilibili comment box (~0.960) and Dock icons (~0.910) must NOT snap
        assert!(EdgeSnap::detect(NormPoint::new(0.50, 0.960), w_pt, h_pt).is_none());
        assert!(EdgeSnap::detect(NormPoint::new(0.50, 0.910), w_pt, h_pt).is_none());
        // Bottom-left and bottom-right window resize handles must NOT be hijacked by Home Indicator
        assert!(EdgeSnap::detect(NormPoint::new(0.10, 0.980), w_pt, h_pt).is_none());
        assert!(EdgeSnap::detect(NormPoint::new(0.98, 0.985), w_pt, h_pt).is_none());
        assert!(EdgeSnap::detect(NormPoint::new(0.98, 0.998), w_pt, h_pt).is_none());
        // iPadOS 26 window traffic lights (~0.020) must NOT snap to top edge
        assert!(EdgeSnap::detect(NormPoint::new(0.03, 0.020), w_pt, h_pt).is_none());
        // Extreme top edge (~0.004) snaps to 0.0 for Control Center / Notification Center
        let top = EdgeSnap::detect(NormPoint::new(0.92, 0.004), w_pt, h_pt).unwrap();
        assert_eq!(top.ui_edge(), DigitizerEdge::Top);
        assert_eq!(top.apply(NormPoint::new(0.92, 0.004)).y, 0.0);
    }

    #[test]
    fn ui_edge_to_phys_matches_all_four_orientations() {
        assert_eq!(
            DeviceOrientation::Portrait.ui_edge_to_phys(DigitizerEdge::Bottom),
            DigitizerEdge::Bottom
        );
        assert_eq!(
            DeviceOrientation::LandscapeLeft.ui_edge_to_phys(DigitizerEdge::Bottom),
            DigitizerEdge::Left
        );
        assert_eq!(
            DeviceOrientation::LandscapeLeft.ui_edge_to_phys(DigitizerEdge::Top),
            DigitizerEdge::Right
        );
        assert_eq!(
            DeviceOrientation::LandscapeRight.ui_edge_to_phys(DigitizerEdge::Bottom),
            DigitizerEdge::Right
        );
        assert_eq!(
            DeviceOrientation::PortraitUpsideDown.ui_edge_to_phys(DigitizerEdge::Bottom),
            DigitizerEdge::Top
        );
    }
}
