//! USB device discovery, Lockdown metadata, Personalized DDI status, and userspace CoreDevice/RSD tunnel.

use std::path::PathBuf;
use std::process::Command;

use idevice::provider::{IdeviceProvider, UsbmuxdProvider};
use idevice::services::amfi::AmfiClient;
use idevice::services::core_device::CoreDeviceServiceClient;
use idevice::services::core_device_proxy::CoreDeviceProxy;
use idevice::services::lockdown::LockdownClient;
use idevice::services::mobile_image_mounter::ImageMounter;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::tunnel::TunnelInfo;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice};
use idevice::{IdeviceService, ReadWrite};
use plist::Value as PlistValue;
use serde::{Deserialize, Serialize};

use crate::error::{IscrcpyError, Result};

/// Summary of a discovered iOS/iPadOS device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub udid: String,
    pub device_id: u32,
    pub connection_type: String,
    pub name: String,
    pub product_type: String,
    pub product_version: String,
    pub build_version: String,
    pub device_class: String,
    pub developer_mode_enabled: Option<bool>,
    pub ddi_mounted: Option<bool>,
}

/// Native display geometry reported by CoreDevice `getdisplayinfo`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayMetrics {
    /// Physical panel pixel width in current orientation (e.g. 1488 or 2266).
    pub width: u32,
    /// Physical panel pixel height in current orientation (e.g. 2266 or 1488).
    pub height: u32,
    /// Native panel size `(width, height)` before rotation.
    pub native_width: u32,
    pub native_height: u32,
    /// Preferred UI point scale (2 or 3).
    pub scale: u32,
    /// Refresh rate in Hz (e.g. 60.0 or 120.0).
    pub refresh_rate: f64,
    /// Device orientation wire string (`portrait`, `landscapeLeft`, `landscapeRight`, `portraitUpsideDown`).
    pub orientation: String,
}

impl Default for DisplayMetrics {
    fn default() -> Self {
        Self {
            width: 1488,
            height: 2266,
            native_width: 2266,
            native_height: 1488,
            scale: 2,
            refresh_rate: 60.0,
            orientation: "portrait".into(),
        }
    }
}

/// Active userspace CoreDevice/RSD tunnel over USB (zero admin privileges, zero wintun).
pub struct UsbRsdTunnel {
    pub info: DeviceInfo,
    pub provider: UsbmuxdProvider,
    pub tunnel_info: TunnelInfo,
    pub adapter: AdapterHandle,
    pub handshake: RsdHandshake,
    display_info_client: Option<CoreDeviceServiceClient<Box<dyn ReadWrite>>>,
}

impl UsbRsdTunnel {
    /// Major iOS version (e.g. 26 for `"26.5"`).
    pub fn ios_major(&self) -> u32 {
        self.info
            .product_version
            .split('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    }

    /// True if a given RSD service name is currently advertised by the device.
    pub fn has_service(&self, name: &str) -> bool {
        self.handshake.services.contains_key(name)
    }

    /// Query display geometry and current orientation from `com.apple.coredevice.deviceinfo`.
    pub async fn query_display_metrics(&mut self) -> Result<DisplayMetrics> {
        let Some(svc) = self
            .handshake
            .services
            .get("com.apple.coredevice.deviceinfo")
        else {
            return Ok(DisplayMetrics::default());
        };
        let port = svc.port;
        if self.display_info_client.is_none() {
            let stream = self
                .adapter
                .connect(port)
                .await
                .map_err(|e| IscrcpyError::Device(crate::t!("连接 deviceinfo 失败: {}", e)))?;
            let stream: Box<dyn ReadWrite> = Box::new(stream);
            self.display_info_client = Some(CoreDeviceServiceClient::new(stream).await?);
        }
        let client = self
            .display_info_client
            .as_mut()
            .ok_or_else(|| IscrcpyError::Device(crate::t!("deviceinfo 服务连接未就绪")))?;
        let val = match client
            .invoke_with_plist(
                "com.apple.coredevice.feature.getdisplayinfo",
                plist::Dictionary::new(),
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                // Force a fresh service stream on the next call.
                self.display_info_client = None;
                return Err(e.into());
            }
        };

        let mut metrics = DisplayMetrics::default();
        if let Some(root) = val.as_dictionary() {
            if let Some(orient) = root
                .get("orientation")
                .and_then(|o| o.as_dictionary())
                .and_then(|o| {
                    o.get("currentDeviceNonFlatOrientation")
                        .or_else(|| o.get("currentDeviceOrientation"))
                })
                .and_then(|v| v.as_string())
            {
                metrics.orientation = orient.to_string();
            }
            if let Some(displays) = root.get("displays").and_then(|d| d.as_array()) {
                for disp in displays {
                    let Some(dd) = disp.as_dictionary() else {
                        continue;
                    };
                    let is_primary = dd
                        .get("primary")
                        .and_then(|v| v.as_boolean())
                        .unwrap_or(false)
                        || dd.get("displayId").and_then(|v| v.as_signed_integer()) == Some(1);
                    if !is_primary {
                        continue;
                    }
                    if let Some(mode) = dd.get("currentMode").and_then(|m| m.as_dictionary()) {
                        if let Some(sz) = mode.get("size").and_then(|s| s.as_array()) {
                            if sz.len() == 2 {
                                let a = sz[0].as_real().unwrap_or(2266.0).round() as u32;
                                let b = sz[1].as_real().unwrap_or(1488.0).round() as u32;
                                if a > 0 && b > 0 {
                                    metrics.native_width = a;
                                    metrics.native_height = b;
                                }
                            }
                        }
                        if let Some(scale) = mode
                            .get("preferredUIScale")
                            .and_then(|v| v.as_unsigned_integer())
                        {
                            metrics.scale = scale as u32;
                        }
                        if let Some(rr) = mode.get("refreshRate").and_then(|v| v.as_real()) {
                            if rr > 0.0 {
                                metrics.refresh_rate = rr;
                            }
                        }
                    }
                    let (short_side, long_side) = if metrics.native_width <= metrics.native_height {
                        (metrics.native_width, metrics.native_height)
                    } else {
                        (metrics.native_height, metrics.native_width)
                    };
                    if metrics.orientation.starts_with("landscape") {
                        metrics.width = long_side;
                        metrics.height = short_side;
                    } else {
                        metrics.width = short_side;
                        metrics.height = long_side;
                    }
                    break;
                }
            }
        }
        Ok(metrics)
    }
}

/// Enumerate all connected iOS/iPadOS devices via `usbmuxd` (USB prioritized first).
pub async fn list_devices() -> Result<Vec<DeviceInfo>> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    let mut mux = addr.connect(1).await.map_err(|e| {
        IscrcpyError::Device(crate::t!("无法连接 Apple Mobile Device Service (usbmuxd): {}", e))
    })?;
    let mut devs = mux.get_devices().await?;
    devs.sort_by_key(|d| {
        if d.connection_type == Connection::Usb {
            0
        } else {
            1
        }
    });

    let mut out = Vec::with_capacity(devs.len());
    for d in devs {
        let info = probe_device_info(&addr, &d).await;
        out.push(info);
    }
    Ok(out)
}

async fn probe_device_info(addr: &UsbmuxdAddr, dev: &UsbmuxdDevice) -> DeviceInfo {
    let conn_str = match &dev.connection_type {
        Connection::Usb => "USB".to_string(),
        Connection::Network(ip) => format!("Network({ip})"),
        Connection::Unknown(s) => s.clone(),
    };
    let mut summary = DeviceInfo {
        udid: dev.udid.clone(),
        device_id: dev.device_id,
        connection_type: conn_str,
        name: "iOS Device".into(),
        product_type: String::new(),
        product_version: String::new(),
        build_version: String::new(),
        device_class: String::new(),
        developer_mode_enabled: None,
        ddi_mounted: None,
    };

    let provider = dev.to_provider(addr.clone(), "iscrcpy");
    if let Ok(mut lc) = LockdownClient::connect(&provider).await {
        if let Ok(pf) = provider.get_pairing_file().await {
            let _ = lc.start_session(&pf).await;
        }
        if let Ok(PlistValue::Dictionary(vals)) = lc.get_value(None, None).await {
            let get_s = |k: &str| vals.get(k).and_then(|v| v.as_string()).map(str::to_string);
            if let Some(n) = get_s("DeviceName") {
                summary.name = n;
            }
            summary.product_type = get_s("ProductType").unwrap_or_default();
            summary.product_version = get_s("ProductVersion").unwrap_or_default();
            summary.build_version = get_s("BuildVersion").unwrap_or_default();
            summary.device_class = get_s("DeviceClass").unwrap_or_default();
        }
        if let Ok(mut amfi) = AmfiClient::connect(&provider).await {
            summary.developer_mode_enabled = amfi.get_developer_mode_status().await.ok();
        }
        if let Ok(mut mounter) = ImageMounter::connect(&provider).await {
            let p = mounter
                .lookup_image("Personalized")
                .await
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let d = mounter
                .lookup_image("Developer")
                .await
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            summary.ddi_mounted = Some(p || d);
        }
    }
    summary
}

/// Check whether Apple's system `usbmuxd` (`127.0.0.1:27015`) currently lists this device over USB.
pub async fn has_usb_device_on_system_usbmuxd(udid: &str) -> bool {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    let Ok(mut mux) = addr.connect(1).await else {
        return false;
    };
    let Ok(devs) = mux.get_devices().await else {
        return false;
    };
    devs.iter().any(|d| {
        d.connection_type == Connection::Usb && crate::usb::libusb0::serials_equal(&d.udid, udid)
    })
}

/// Fast-path tunnel open on a specific `UsbmuxdAddr` using an already-known [`DeviceInfo`]
/// (skips redundant Lockdown/AMFI/ImageMounter probes when re-connecting over our in-process
/// `LocalUsbMuxBridge` immediately after switching to QuickTime Config 5).
pub async fn connect_usb_tunnel_fast_at(
    addr: UsbmuxdAddr,
    known_info: DeviceInfo,
) -> Result<UsbRsdTunnel> {
    let mut mux = addr
        .connect(1)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("无法连接 usbmuxd: {}", e)))?;

    let mut devs = mux.get_devices().await?;
    devs.sort_by_key(|d| {
        if d.connection_type == Connection::Usb {
            0
        } else {
            1
        }
    });
    let dev = devs
        .into_iter()
        .find(|d| crate::usb::libusb0::serials_equal(&d.udid, &known_info.udid))
        .ok_or(IscrcpyError::NoDevice)?;

    let provider = dev.to_provider(addr, "iscrcpy");
    open_tunnel_inner(known_info, provider).await
}

/// Resolve a USB device on a specific `UsbmuxdAddr` (system `27015` OR our in-process
/// `LocalUsbMuxBridge` during QuickTime Config 5) and open a userspace CoreDevice/RSD IPv6 tunnel.
pub async fn connect_usb_tunnel_at(
    addr: UsbmuxdAddr,
    udid: Option<&str>,
    auto_mount_ddi: bool,
) -> Result<UsbRsdTunnel> {
    let mut mux = addr
        .connect(1)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("无法连接 usbmuxd: {}", e)))?;

    let dev: UsbmuxdDevice = if let Some(target_udid) = udid {
        let mut devs = mux.get_devices().await?;
        devs.sort_by_key(|d| {
            if d.connection_type == Connection::Usb {
                0
            } else {
                1
            }
        });
        devs.into_iter()
            .find(|d| crate::usb::libusb0::serials_equal(&d.udid, target_udid))
            .ok_or(IscrcpyError::NoDevice)?
    } else {
        let mut devs = mux.get_devices().await?;
        devs.sort_by_key(|d| {
            if d.connection_type == Connection::Usb {
                0
            } else {
                1
            }
        });
        devs.into_iter().next().ok_or(IscrcpyError::NoDevice)?
    };

    let info = probe_device_info(&addr, &dev).await;
    let provider = dev.to_provider(addr.clone(), "iscrcpy");

    let mut tunnel = open_tunnel_inner(info.clone(), provider.clone()).await?;

    // If CoreDevice Universal HID service is missing, Personalized DDI is likely not mounted yet.
    if !tunnel.has_service("com.apple.coredevice.hid.universalhidservice") && auto_mount_ddi {
        log::info!(
            "{}",
            crate::t!("CoreDevice HID 服务未就绪（DDI 未挂载），尝试自动挂载 Personalized DDI...")
        );
        if try_mount_ddi_helper(&info.udid) {
            // Re-open tunnel so newly started DDI daemons appear in RSD service table.
            drop(tunnel);
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            let refreshed = probe_device_info(&addr, &dev).await;
            tunnel = open_tunnel_inner(refreshed, provider).await?;
        }
    }

    Ok(tunnel)
}

/// Resolve a USB device (by explicit UDID or auto-selecting the first USB device) on the default
/// system `usbmuxd` and open a userspace CoreDevice/RSD IPv6 tunnel.
pub async fn connect_usb_tunnel(udid: Option<&str>, auto_mount_ddi: bool) -> Result<UsbRsdTunnel> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    connect_usb_tunnel_at(addr, udid, auto_mount_ddi).await
}

async fn open_tunnel_inner(info: DeviceInfo, provider: UsbmuxdProvider) -> Result<UsbRsdTunnel> {
    let proxy = CoreDeviceProxy::connect(&provider).await.map_err(|e| {
        IscrcpyError::Device(crate::t!(
            "建立 CoreDeviceProxy 隧道失败（请确认设备已解锁并开启开发者模式）: {}",
            e
        ))
    })?;
    let tunnel_info = proxy.tunnel_info().clone();
    let rsd_port = tunnel_info.server_rsd_port;
    let adapter = proxy.create_software_tunnel()?;
    let mut handle = AdapterHandle::new(adapter);
    let rsd_stream = handle
        .connect(rsd_port)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("连接 RSD 端口 {} 失败: {}", rsd_port, e)))?;
    let handshake = RsdHandshake::new(rsd_stream).await?;

    Ok(UsbRsdTunnel {
        info,
        provider,
        tunnel_info,
        adapter: handle,
        handshake,
        display_info_client: None,
    })
}

/// Best-effort helper to mount Personalized DDI using local tooling (`pymobiledevice3` or `xcross-deploy`)
/// when the device has not yet mounted DDI after reboot.
fn try_mount_ddi_helper(udid: &str) -> bool {
    // 1. Check XCodeCross xcross-deploy if installed
    let candidates = [PathBuf::from(
        r"D:\XCodeCross\tools\xcross-deploy\xcross-deploy.cmd",
    )];
    for cmd_path in &candidates {
        if cmd_path.exists() {
            if let Ok(status) = Command::new("cmd")
                .args([
                    "/C",
                    &cmd_path.to_string_lossy(),
                    "--udid",
                    udid,
                    "mount-ddi",
                ])
                .status()
            {
                if status.success() {
                    return true;
                }
            }
        }
    }
    // 2. Fallback to `pymobiledevice3 mounter auto-mount` on PATH
    if let Ok(status) = Command::new("pymobiledevice3")
        .args(["mounter", "auto-mount", "--udid", udid])
        .status()
    {
        if status.success() {
            return true;
        }
    }
    false
}
