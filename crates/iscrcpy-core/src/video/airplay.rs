//! Built-in Pure-Rust AirPlay 1/2 Screen Mirroring receiver (60 FPS hardware H.264/HEVC,
//! zero iOS app, zero signing, zero Windows driver replacement).
//!
//! Includes smart physical-LAN IPv4 selection so multi-NIC Windows machines (e.g. VPN / Wintun /
//! WSL / Hyper-V virtual adapters) advertise only the reachable LAN address to the iPad/iPhone.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mdns_sd::{ServiceDaemon, ServiceInfo};
use rust_airplay::discovery::{Advertisement, Protection};
use rust_airplay::server::{DeviceIdentity, PairingState, PinMode};
use rust_airplay::{
    AudioConfig, AudioFrame, AudioStream, Config, RenderError, Renderer, VideoCodec as AirCodec,
    VideoConfig, VideoFrame, VideoStream, Volume,
};
use tokio::sync::watch;

use crate::decoder::VideoDecoder;
use crate::error::{IscrcpyError, Result};
use crate::video::{FrameMailbox, VideoCodec};

/// AirPlay receiver configuration.
#[derive(Debug, Clone)]
pub struct AirPlayOptions {
    /// Display name shown in iOS Control Center -> Screen Mirroring (default `"iScrcpy"`).
    pub name: String,
    /// RTSP control TCP port (default `7000`).
    pub port: u16,
    /// Maximum negotiated mirroring width (default `1920`).
    pub width: u64,
    /// Maximum negotiated mirroring height (default `1080`).
    pub height: u64,
    /// Maximum negotiated FPS (default `60`).
    pub max_fps: u64,
    /// Explicit IPv4 address to advertise over mDNS; `None` auto-selects physical LAN IPv4.
    pub advertise_ip: Option<Ipv4Addr>,
    /// Stable 32-byte seed for AirPlay identity keys.
    pub seed: [u8; 32],
}

impl Default for AirPlayOptions {
    fn default() -> Self {
        Self {
            name: "iScrcpy".into(),
            port: 7000,
            width: 1920,
            height: 1440,
            max_fps: 60,
            advertise_ip: None,
            seed: *b"iScrcpy-AirPlay-Identity-Seed-01",
        }
    }
}

/// Probe `preferred` TCP port on `0.0.0.0` and automatically fall forward if another process
/// (e.g. a lingering receiver instance) already occupies it.
fn pick_available_tcp_port(preferred: u16) -> u16 {
    for port in preferred..=preferred.saturating_add(32) {
        if let Ok(listener) = std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
            drop(listener);
            if port != preferred {
                log::warn!(
                    "{}",
                    crate::t!("端口 {} 已被占用，自动切换至空闲端口 {}", preferred, port)
                );
            }
            return port;
        }
    }
    preferred
}

/// Auto-select the best physical LAN IPv4 address (and OS interface index), skipping loopback,
/// link-local, and virtual VPN/Hyper-V/WSL/Wintun/TAP interfaces.
pub fn select_lan_interface() -> Option<(Ipv4Addr, Option<u32>)> {
    let ifaces = if_addrs::get_if_addrs().ok()?;
    let mut best: Option<(i32, Ipv4Addr, Option<u32>)> = None;

    for iface in ifaces {
        let IpAddr::V4(ip) = iface.ip() else {
            continue;
        };
        if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
            continue;
        }
        let name_l = iface.name.to_lowercase();
        let is_virtual = [
            "wintun",
            "corplink",
            "tap-",
            "wireguard",
            "tailscale",
            "zerotier",
            "vpn",
            "vethernet",
            "hyper-v",
            "wsl",
            "docker",
            "vmware",
            "virtualbox",
            "vbox",
            "loopback",
            "bluetooth",
            "teredo",
        ]
        .iter()
        .any(|kw| name_l.contains(kw));
        if is_virtual {
            continue;
        }

        let oct = ip.octets();
        let score = if oct[0] == 192 && oct[1] == 168 {
            100
        } else if oct[0] == 10 {
            80
        } else if oct[0] == 172 && (16..=31).contains(&oct[1]) {
            60
        } else {
            30
        };
        if best.map(|(s, _, _)| score > s).unwrap_or(true) {
            best = Some((score, ip, iface.index));
        }
    }
    best.map(|(_, ip, idx)| (ip, idx))
}

/// Auto-select the best physical LAN IPv4 address, skipping loopback, link-local, and virtual
/// VPN/Hyper-V/WSL/Wintun/TAP interfaces.
pub fn select_lan_ipv4() -> Option<Ipv4Addr> {
    select_lan_interface().map(|(ip, _)| ip)
}

fn derived_device_id(seed: &[u8; 32]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        (seed[0] & 0xfe) | 0x02,
        seed[1],
        seed[2],
        seed[3],
        seed[4],
        seed[5],
    )
}

#[cfg(windows)]
mod win_bonjour {
    use std::collections::HashMap;
    use std::ffi::{CString, c_char, c_void};
    use std::net::Ipv4Addr;

    use rust_airplay::discovery::Advertisement;
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{s, w};

    use crate::error::{IscrcpyError, Result};

    type DNSServiceRef = *mut c_void;
    type FnRegister = unsafe extern "system" fn(
        sd_ref: *mut DNSServiceRef,
        flags: u32,
        interface_index: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port_be: u16,
        txt_len: u16,
        txt_record: *const c_void,
        callback: *const c_void,
        context: *mut c_void,
    ) -> i32;
    type FnDeallocate = unsafe extern "system" fn(sd_ref: DNSServiceRef);

    pub struct BonjourAdvertiser {
        module: HMODULE,
        dealloc: FnDeallocate,
        refs: Vec<DNSServiceRef>,
    }

    unsafe impl Send for BonjourAdvertiser {}

    fn encode_txt(txt: &HashMap<String, String>) -> Vec<u8> {
        let mut pairs: Vec<(&String, &String)> = txt.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let mut out = Vec::new();
        for (k, v) in pairs {
            let entry = format!("{k}={v}");
            if entry.len() <= 255 {
                out.push(entry.len() as u8);
                out.extend_from_slice(entry.as_bytes());
            }
        }
        out
    }

    impl BonjourAdvertiser {
        /// Register AirPlay & RAOP services natively through Windows Apple Bonjour (`dnssd.dll` /
        /// `mDNSResponder.exe`), pinned strictly to the chosen physical LAN `interface_index`.
        /// Eliminates UDP 5353 contention with Windows Bonjour Service and auto-unregisters on exit.
        pub fn register(adv: &Advertisement, ip: Ipv4Addr, if_index: u32) -> Result<Self> {
            unsafe {
                let module = LoadLibraryW(w!("dnssd.dll"))
                    .map_err(|e| IscrcpyError::Video(crate::t!("未加载 dnssd.dll: {}", e)))?;

                let reg_ptr = GetProcAddress(module, s!("DNSServiceRegister"));
                let dealloc_ptr = GetProcAddress(module, s!("DNSServiceRefDeallocate"));
                let (Some(reg_fn), Some(dealloc_fn)) = (reg_ptr, dealloc_ptr) else {
                    let _ = FreeLibrary(module);
                    return Err(IscrcpyError::Video(crate::t!(
                        "dnssd.dll 缺少 DNSServiceRegister 符号"
                    )));
                };
                let register_fn: FnRegister = std::mem::transmute(reg_fn);
                let dealloc: FnDeallocate = std::mem::transmute(dealloc_fn);

                let mut refs = Vec::with_capacity(2);
                for (regtype, name, txt_map) in [
                    ("_raop._tcp", &adv.raop_name, &adv.raop_txt),
                    ("_airplay._tcp", &adv.airplay_name, &adv.airplay_txt),
                ] {
                    let c_name = CString::new(name.as_str()).unwrap_or_default();
                    let c_type = CString::new(regtype).unwrap_or_default();
                    let txt_wire = encode_txt(txt_map);
                    let mut sd_ref: DNSServiceRef = std::ptr::null_mut();
                    let err = register_fn(
                        &mut sd_ref,
                        0,
                        if_index,
                        c_name.as_ptr(),
                        c_type.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null(),
                        adv.port.to_be(),
                        txt_wire.len() as u16,
                        txt_wire.as_ptr() as *const c_void,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                    );
                    if err != 0 || sd_ref.is_null() {
                        for r in refs {
                            dealloc(r);
                        }
                        let _ = FreeLibrary(module);
                        return Err(IscrcpyError::Video(crate::t!(
                            "DNSServiceRegister({}) 返回错误码 {}",
                            regtype,
                            err
                        )));
                    }
                    refs.push(sd_ref);
                }

                log::info!(
                    "{}",
                    crate::t!(
                        "已通过 Windows 原生 Bonjour (if={}) 广播 AirPlay 服务 '{}' -> {}:{}",
                        if_index,
                        adv.airplay_name,
                        ip,
                        adv.port
                    )
                );
                Ok(Self {
                    module,
                    dealloc,
                    refs,
                })
            }
        }
    }

    impl Drop for BonjourAdvertiser {
        fn drop(&mut self) {
            unsafe {
                for r in self.refs.drain(..) {
                    if !r.is_null() {
                        (self.dealloc)(r);
                    }
                }
                let _ = FreeLibrary(self.module);
            }
        }
    }
}

struct LanAdvertiser {
    daemon: ServiceDaemon,
    fullnames: Vec<String>,
}

impl LanAdvertiser {
    fn register(adv: &Advertisement, ip: Ipv4Addr) -> Result<Self> {
        let daemon = ServiceDaemon::new()
            .map_err(|e| IscrcpyError::Video(crate::t!("启动 mDNS 广播服务失败: {}", e)))?;
        let _ = daemon.disable_interface(mdns_sd::IfKind::All);
        let _ = daemon.enable_interface(mdns_sd::IfKind::Addr(IpAddr::V4(ip)));
        let clean_host: String = adv
            .raop_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        let host = format!("{clean_host}.local.");
        let ip_str = ip.to_string();
        let mut fullnames = Vec::with_capacity(2);

        for (stype, name, txt) in [
            ("_raop._tcp.local.", &adv.raop_name, &adv.raop_txt),
            ("_airplay._tcp.local.", &adv.airplay_name, &adv.airplay_txt),
        ] {
            let info = ServiceInfo::new(stype, name, &host, &ip_str, adv.port, txt.clone())
                .map_err(|e| IscrcpyError::Video(crate::t!("构建 mDNS 记录失败: {}", e)))?;
            let full = info.get_fullname().to_owned();
            daemon
                .register(info)
                .map_err(|e| IscrcpyError::Video(crate::t!("注册 mDNS 记录失败: {}", e)))?;
            fullnames.push(full);
        }

        log::info!(
            "{}",
            crate::t!(
                "已精准广播 AirPlay 服务 '{}' -> {}:{}",
                adv.airplay_name,
                ip,
                adv.port
            )
        );
        Ok(Self { daemon, fullnames })
    }
}

#[allow(dead_code)]
enum ActiveAdvertiser {
    #[cfg(windows)]
    Bonjour(win_bonjour::BonjourAdvertiser),
    MdnsSd(LanAdvertiser),
}

impl Drop for LanAdvertiser {
    fn drop(&mut self) {
        for f in &self.fullnames {
            let _ = self.daemon.unregister(f);
        }
        let _ = self.daemon.shutdown();
    }
}

#[derive(Debug)]
struct NullAudioStream;
impl AudioStream for NullAudioStream {
    fn push(&self, _frame: AudioFrame) -> std::result::Result<(), RenderError> {
        Ok(())
    }
    fn flush(&self) -> std::result::Result<(), RenderError> {
        Ok(())
    }
    fn close(&self) -> std::result::Result<(), RenderError> {
        Ok(())
    }
}

struct DecodingVideoStream {
    mailbox: Arc<FrameMailbox>,
    decoder: Mutex<VideoDecoder>,
    start: Instant,
}

impl std::fmt::Debug for DecodingVideoStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodingVideoStream").finish()
    }
}

impl VideoStream for DecodingVideoStream {
    fn push(&self, frame: VideoFrame) -> std::result::Result<(), RenderError> {
        self.mailbox.record_encoded(&frame.data);
        let pts_us = self.start.elapsed().as_micros() as u64;
        if let Ok(mut dec) = self.decoder.lock() {
            match dec.decode(&frame.data, pts_us) {
                Ok(decoded) => {
                    for f in decoded {
                        self.mailbox.publish(f);
                    }
                }
                Err(e) => {
                    log::debug!("帧解码告警（等待下一关键帧）: {e}");
                }
            }
        }
        Ok(())
    }

    fn flush(&self) -> std::result::Result<(), RenderError> {
        if let Ok(mut dec) = self.decoder.lock() {
            let _ = dec.flush();
        }
        Ok(())
    }

    fn close(&self) -> std::result::Result<(), RenderError> {
        log::info!("{}", crate::t!("AirPlay 视频流会话关闭"));
        Ok(())
    }
}

struct AirPlayMailboxRenderer {
    mailbox: Arc<FrameMailbox>,
}

impl std::fmt::Debug for AirPlayMailboxRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AirPlayMailboxRenderer").finish()
    }
}

impl Renderer for AirPlayMailboxRenderer {
    fn open_audio(&self, _config: AudioConfig) -> std::result::Result<Box<dyn AudioStream>, RenderError> {
        Ok(Box::new(NullAudioStream))
    }

    fn open_video(&self, config: VideoConfig) -> std::result::Result<Box<dyn VideoStream>, RenderError> {
        let codec = match config.codec {
            AirCodec::H265 => VideoCodec::Hevc,
            _ => VideoCodec::H264,
        };
        log::info!(
            "{}",
            crate::t!(
                "AirPlay 客户端已连接视频流: codec={}, hint={}x{}",
                format!("{codec:?}"),
                format!("{:?}", config.width),
                format!("{:?}", config.height)
            )
        );
        self.mailbox
            .set_backend_name(format!("AirPlay ({codec:?})"));
        let hint = config.width.zip(config.height);
        let decoder = VideoDecoder::new_with_hint(codec, hint)
            .map_err(|e| RenderError::Unavailable(e.to_string()))?;
        Ok(Box::new(DecodingVideoStream {
            mailbox: Arc::clone(&self.mailbox),
            decoder: Mutex::new(decoder),
            start: Instant::now(),
        }))
    }

    fn set_volume(&self, _volume: Volume) -> std::result::Result<(), RenderError> {
        Ok(())
    }
}

/// Start the AirPlay 1/2 60 FPS H.264 mirroring receiver until `stop_rx` signals `true`.
pub async fn run_airplay_receiver(
    opts: AirPlayOptions,
    mailbox: Arc<FrameMailbox>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    let detected = select_lan_interface();
    let lan_ip = opts.advertise_ip.or_else(|| detected.map(|(ip, _)| ip));
    let lan_if_idx = if opts.advertise_ip.is_none() {
        detected.and_then(|(_, idx)| idx)
    } else {
        // Resolve interface index matching explicitly requested IP if present
        if_addrs::get_if_addrs().ok().and_then(|list| {
            list.into_iter()
                .find(|i| i.ip() == IpAddr::V4(opts.advertise_ip.unwrap()))
                .and_then(|i| i.index)
        })
    };
    let actual_port = pick_available_tcp_port(opts.port);
    let device_id = derived_device_id(&opts.seed);

    let renderer = Arc::new(AirPlayMailboxRenderer {
        mailbox: Arc::clone(&mailbox),
    });

    let mut cfg = Config::new(&opts.name, opts.seed, renderer);
    cfg.port = actual_port;
    cfg.device_id = Some(device_id.clone());
    cfg.pin = PinMode::Disabled;
    cfg.display.width = opts.width;
    cfg.display.height = opts.height;
    cfg.display.refresh_rate = opts.max_fps as f64;
    cfg.display.max_fps = opts.max_fps;
    cfg.pace_video = false;
    cfg.nohold = true;

    // Prefer native Windows Apple Bonjour (`dnssd.dll`, pinned strictly to physical LAN interface
    // index) to avoid UDP 5353 contention with Bonjour Service; fall back to `mdns-sd`.
    let _lan_adv: Option<ActiveAdvertiser> = if let Some(ip) = lan_ip {
        cfg.advertise = false;
        let pairing = PairingState::new(opts.seed, PinMode::Disabled);
        let pubkey = pairing.identity_public();
        let identity = DeviceIdentity {
            features: rust_airplay::server::DEFAULT_FEATURES,
            width: opts.width,
            height: opts.height,
            refresh_rate: opts.max_fps as f64,
            max_fps: opts.max_fps,
            overscanned: false,
            ..DeviceIdentity::new(&device_id, &opts.name, pubkey.to_vec())
        };
        let adv = Advertisement::new(&identity, actual_port, Protection::None);

        #[cfg(windows)]
        let native_res = win_bonjour::BonjourAdvertiser::register(&adv, ip, lan_if_idx.unwrap_or(0))
            .map(ActiveAdvertiser::Bonjour);
        #[cfg(not(windows))]
        let native_res: Result<ActiveAdvertiser> =
            Err(IscrcpyError::Unsupported("non-windows".into()));

        match native_res {
            Ok(a) => Some(a),
            Err(be) => {
                log::debug!("原生 Bonjour 不可用（回退 mdns-sd）: {be}");
                match LanAdvertiser::register(&adv, ip) {
                    Ok(a) => Some(ActiveAdvertiser::MdnsSd(a)),
                    Err(e) => {
                        log::warn!(
                            "{}",
                            crate::t!("精准 LAN mDNS 广播失败（回退默认全网卡广播）: {}", e)
                        );
                        cfg.advertise = true;
                        None
                    }
                }
            }
        }
    } else {
        cfg.advertise = true;
        None
    };

    let ip_label = lan_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "LAN".into());
    mailbox.set_backend_name(format!("AirPlay 连接中 ('{}' @ {ip_label}:{actual_port})", opts.name));

    let shutdown_fut = async move {
        while !*stop_rx.borrow() {
            if stop_rx.changed().await.is_err() {
                break;
            }
        }
    };

    if let Err(e) = rust_airplay::serve(cfg, shutdown_fut).await {
        mailbox.set_backend_name(format!("AirPlay 异常: {e}"));
        return Err(IscrcpyError::Video(crate::t!("AirPlay 接收服务退出: {}", e)));
    }
    Ok(())
}
