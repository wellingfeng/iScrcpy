//! Device file transfer helpers: IPA installation and clipboard image pushes.

use std::net::SocketAddr;
use std::path::Path;

use idevice::IdeviceService;
use idevice::provider::UsbmuxdProvider;
use idevice::services::afc::{AfcClient, opcode::AfcFopenMode};
use idevice::services::installation_proxy::InstallationProxyClient;
use idevice::usbmuxd::UsbmuxdAddr;

use crate::error::{IscrcpyError, Result};

/// Resolve a provider for `udid` either through our in-process QuickTime USBMux bridge (`Some`)
/// or the system Apple Mobile Device Service (`None`).
pub async fn resolve_provider(
    bridge_addr: Option<SocketAddr>,
    udid: &str,
) -> Result<UsbmuxdProvider> {
    let addr = match bridge_addr {
        Some(addr) => UsbmuxdAddr::TcpSocket(addr),
        None => UsbmuxdAddr::from_env_var().unwrap_or_default(),
    };
    let mut mux = addr
        .connect(1)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("连接 usbmuxd 失败: {}", e)))?;
    let devs = mux.get_devices().await?;
    let dev = devs
        .into_iter()
        .find(|d| crate::usb::libusb0::serials_equal(&d.udid, udid))
        .ok_or(IscrcpyError::NoDevice)?;
    Ok(dev.to_provider(addr.clone(), "iscrcpy"))
}

/// Upload an `.ipa` to `/PublicStaging` via AFC and install it with `installation_proxy`.
pub async fn install_ipa(
    bridge_addr: Option<SocketAddr>,
    udid: &str,
    ipa_path: &Path,
) -> Result<String> {
    let bytes = std::fs::read(ipa_path)?;
    if bytes.is_empty() {
        return Err(IscrcpyError::Device(crate::t!("IPA 文件为空")));
    }
    let provider = resolve_provider(bridge_addr, udid).await?;
    let mut afc = AfcClient::connect(&provider)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("连接 AFC 失败: {}", e)))?;
    let file_name = ipa_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "app.ipa".into());
    let safe_name: String = file_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' })
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let remote_path = format!("/PublicStaging/iscrcpy_{stamp}_{safe_name}");

    let mut fd = afc
        .open(remote_path.clone(), AfcFopenMode::WrOnly)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("在设备创建临时 IPA 文件失败: {}", e)))?;
    fd.write_entire(&bytes).await.map_err(|e| {
        IscrcpyError::Device(crate::t!(
            "上传 IPA 到设备失败（{} 字节）: {}",
            bytes.len(),
            e
        ))
    })?;
    fd.close().await.ok();
    drop(afc);

    let mut installer = InstallationProxyClient::connect(&provider)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("连接 installation_proxy 失败: {}", e)))?;
    installer
        .install(remote_path.clone(), None)
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("安装 IPA 失败: {}", e)))?;
    Ok(remote_path)
}

/// Best-effort UTI inference for dropped image files.
pub fn image_uti_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => "public.jpeg",
        Some("tif") | Some("tiff") => "public.tiff",
        _ => "public.png",
    }
}
