//! Pure-Rust dynamic loader and BSOD-safe wrapper around `libusb0.dll` (`libusb-win32` per-device
//! upper filter on Windows) for Apple QuickTime USB (`0xFF/0x2A`) and coexistent USBMux (`0xFF/0xFE`).
//!
//! # Safety invariants (learned from real Windows `AppleLowerFilter` / WDF lifetime bugs)
//! 1. Never enumerate/open Apple USB devices from a background polling timer.
//! 2. Never issue the disconnecting vendor control request (`0x40, 0x52, 0, 2|0`) on an active
//!    streaming handle with claimed bulk pipes.
//! 3. Execute every `0x52` configuration switch in an isolated short-lived child subprocess
//!    (`iscrcpy usb-switch activate|restore`) that registers `CM_Register_Notification` on
//!    `GUID_DEVINTERFACE_LIBUSB0`, sends `0x52` ONCE without retries, waits for exact PnP
//!    `REMOVAL -> ARRIVAL -> 750ms stable`, and exits without calling `usb_close` on the
//!    invalidated handle.
//! 4. Each `usb_dev_handle` in `libusb-win32` tracks only a single claimed `interface` slot, so
//!    QuickTime (`0x2A`) and coexistent USBMux (`0xFE`) use two separate `usb_open` handles under
//!    a shared/exclusive `RwLock` (exclusive for discovery/open/config/close, shared for bulk I/O).

use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use crate::error::{IscrcpyError, Result};

pub const APPLE_VENDOR_ID: u16 = 0x05AC;
pub const USB_CLASS_VENDOR_SPEC: u8 = 0xFF;
pub const SUBCLASS_USBMUX: u8 = 0xFE;
pub const SUBCLASS_QUICKTIME: u8 = 0x2A;
pub const SUBCLASS_QUICKTIME_PLACEHOLDER: u8 = 0xFD;

const USB_DT_DEVICE: u8 = 0x01;
const USB_DT_CONFIG: u8 = 0x02;
const USB_DT_INTERFACE: u8 = 0x04;
const USB_DT_ENDPOINT: u8 = 0x05;
const USB_REQ_GET_CONFIGURATION: u8 = 0x08;
const USB_ENDPOINT_DIR_MASK: u8 = 0x80;
const USB_ENDPOINT_TYPE_MASK: u8 = 0x03;
const USB_ENDPOINT_TYPE_BULK: u8 = 0x02;

const LIBUSB0_TIMED_OUT: c_int = -116;
const LIBUSB0_NO_DEVICE: c_int = -5;
const LIBUSB0_EINVAL: c_int = -22;

/// Normalize an Apple UDID / USB serial number for case- and dash-insensitive comparison.
pub fn normalize_serial(s: &str) -> String {
    let trimmed = s.split('\0').next().unwrap_or(s);
    trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn serials_equal(a: &str, b: &str) -> bool {
    let na = normalize_serial(a);
    let nb = normalize_serial(b);
    !na.is_empty() && na == nb
}

/// Bulk endpoint coordinates for a vendor interface (`0x2A` QuickTime or `0xFE` USBMux).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkEndpoints {
    pub configuration: u8,
    pub interface_number: u8,
    pub alternate_setting: u8,
    pub bulk_in: u8,
    pub bulk_out: u8,
    pub bulk_in_packet_size: u16,
    pub bulk_out_packet_size: u16,
}

impl BulkEndpoints {
    pub fn is_valid(&self) -> bool {
        self.configuration != 0
            && self.bulk_in != 0
            && self.bulk_out != 0
            && (self.bulk_in & USB_ENDPOINT_DIR_MASK) != 0
            && (self.bulk_out & USB_ENDPOINT_DIR_MASK) == 0
    }
}

/// Identity and configuration summary of a connected Apple USB device seen by `libusb0`.
#[derive(Debug, Clone, Default)]
pub struct AppleUsbIdentity {
    pub serial: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub topology_id: String,
    pub configuration_count: u8,
    pub highest_configuration_value: u8,
    pub active_configuration: u8,
    pub active_configuration_known: bool,
    pub mux_configuration: u8,
    pub expected_quicktime_configuration: u8,
    pub quicktime_endpoints: BulkEndpoints,
    pub usbmux_endpoints: BulkEndpoints,
}

impl AppleUsbIdentity {
    pub fn quicktime_active(&self) -> bool {
        self.quicktime_endpoints.is_valid()
            && self.active_configuration_known
            && self.active_configuration == self.quicktime_endpoints.configuration
    }
}

/// Read-only status of the Windows `libusb-win32` per-device upper filter (never calls `usb_open`).
#[derive(Debug, Clone)]
pub struct FilterDriverStatus {
    pub libusb0_dll_present: bool,
    pub libusb0_sys_present: bool,
    pub libusb0_service_present: bool,
    pub apple_parent_instance_id: Option<String>,
    pub apple_parent_present: bool,
    pub apple_parent_service: Option<String>,
    pub upper_filters: Vec<String>,
    pub lower_filters: Vec<String>,
    pub device_stack: Vec<String>,
    pub filter_attached: bool,
    pub filter_live_in_stack: bool,
}

impl FilterDriverStatus {
    /// True if binaries, kernel service, and per-device Registry UpperFilter are all installed.
    pub fn is_installed(&self) -> bool {
        self.libusb0_dll_present
            && self.libusb0_sys_present
            && self.libusb0_service_present
            && self.filter_attached
    }

    /// True if installed AND (when the Apple device is currently plugged in) `\Driver\libusb0`
    /// is actually loaded inside the live PnP kernel device stack (`DEVPKEY_Device_Stack`).
    pub fn is_ready(&self) -> bool {
        self.is_installed() && (!self.apple_parent_present || self.filter_live_in_stack)
    }

    /// Human-readable Chinese diagnostic list of missing or inactive components.
    pub fn missing_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if !self.libusb0_dll_present {
            reasons.push(crate::t!("缺少系统运行库 System32\\libusb0.dll"));
        }
        if !self.libusb0_sys_present {
            reasons.push(crate::t!("缺少内核滤镜驱动 System32\\drivers\\libusb0.sys"));
        }
        if !self.libusb0_service_present {
            reasons.push(crate::t!("尚未注册 libusb0 系统驱动服务"));
        }
        if self.apple_parent_instance_id.is_none() {
            reasons.push(crate::t!("未检测到 Apple USB 复合父设备记录"));
        } else if !self.filter_attached {
            reasons.push(crate::t!("当前 Apple USB 设备尚未挂载逐设备 libusb0 UpperFilter"));
        } else if self.apple_parent_present && !self.filter_live_in_stack {
            reasons.push(crate::t!(
                "已注册 libusb0 UpperFilter，但尚未载入当前 USB 实时驱动栈（需要暂停 Apple 服务并刷新设备节点使其生效）"
            ));
        }
        reasons
    }
}

// ============================================================================
// Exact `libusb-win32` 1.2.6.0 packed(1) C structs (from `lusb0_usb.h`)
// ============================================================================

const LIBUSB_PATH_MAX: usize = 512;

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct UsbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *mut u8,
    extralen: c_int,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct UsbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *mut UsbEndpointDescriptor,
    extra: *mut u8,
    extralen: c_int,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct UsbInterface {
    altsetting: *mut UsbInterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct UsbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *mut UsbInterface,
    extra: *mut u8,
    extralen: c_int,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
struct UsbDeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C, packed(1))]
struct UsbDevice {
    next: *mut UsbDevice,
    prev: *mut UsbDevice,
    filename: [c_char; LIBUSB_PATH_MAX],
    bus: *mut UsbBus,
    descriptor: UsbDeviceDescriptor,
    config: *mut UsbConfigDescriptor,
    dev: *mut c_void,
    devnum: u8,
    num_children: u8,
    children: *mut *mut UsbDevice,
}

#[repr(C, packed(1))]
struct UsbBus {
    next: *mut UsbBus,
    prev: *mut UsbBus,
    dirname: [c_char; LIBUSB_PATH_MAX],
    devices: *mut UsbDevice,
    location: c_ulong,
    root_dev: *mut UsbDevice,
}

#[repr(C)]
struct UsbDevHandle {
    _private: [u8; 0],
}

// ============================================================================
// Dynamic `libusb0.dll` loader (Windows System32)
// ============================================================================

#[cfg(windows)]
mod win_api {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{PCSTR, PCWSTR};

    type FnUsbInit = unsafe extern "C" fn();
    type FnUsbFindBusses = unsafe extern "C" fn() -> c_int;
    type FnUsbFindDevices = unsafe extern "C" fn() -> c_int;
    type FnUsbGetBusses = unsafe extern "C" fn() -> *mut UsbBus;
    type FnUsbOpen = unsafe extern "C" fn(*mut UsbDevice) -> *mut UsbDevHandle;
    type FnUsbClose = unsafe extern "C" fn(*mut UsbDevHandle) -> c_int;
    type FnUsbGetStringSimple =
        unsafe extern "C" fn(*mut UsbDevHandle, c_int, *mut c_char, usize) -> c_int;
    type FnUsbGetDescriptor =
        unsafe extern "C" fn(*mut UsbDevHandle, u8, u8, *mut c_void, c_int) -> c_int;
    type FnUsbControlMsg = unsafe extern "C" fn(
        *mut UsbDevHandle,
        c_int,
        c_int,
        c_int,
        c_int,
        *mut c_char,
        c_int,
        c_int,
    ) -> c_int;
    type FnUsbSetConfiguration = unsafe extern "C" fn(*mut UsbDevHandle, c_int) -> c_int;
    type FnUsbClaimInterface = unsafe extern "C" fn(*mut UsbDevHandle, c_int) -> c_int;
    type FnUsbReleaseInterface = unsafe extern "C" fn(*mut UsbDevHandle, c_int) -> c_int;
    type FnUsbSetAltinterface = unsafe extern "C" fn(*mut UsbDevHandle, c_int) -> c_int;
    type FnUsbBulkRead =
        unsafe extern "C" fn(*mut UsbDevHandle, c_int, *mut c_char, c_int, c_int) -> c_int;
    type FnUsbBulkWrite =
        unsafe extern "C" fn(*mut UsbDevHandle, c_int, *mut c_char, c_int, c_int) -> c_int;
    type FnUsbClearHalt = unsafe extern "C" fn(*mut UsbDevHandle, c_uint) -> c_int;
    type FnUsbStrerror = unsafe extern "C" fn() -> *const c_char;

    pub(super) struct LibUsb0Api {
        _module: HMODULE,
        pub usb_init: FnUsbInit,
        pub usb_find_busses: FnUsbFindBusses,
        pub usb_find_devices: FnUsbFindDevices,
        pub usb_get_busses: FnUsbGetBusses,
        pub usb_open: FnUsbOpen,
        pub usb_close: FnUsbClose,
        pub usb_get_string_simple: FnUsbGetStringSimple,
        pub usb_get_descriptor: FnUsbGetDescriptor,
        pub usb_control_msg: FnUsbControlMsg,
        pub usb_set_configuration: FnUsbSetConfiguration,
        pub usb_claim_interface: FnUsbClaimInterface,
        #[allow(dead_code)]
        pub usb_release_interface: FnUsbReleaseInterface,
        pub usb_set_altinterface: FnUsbSetAltinterface,
        pub usb_bulk_read: FnUsbBulkRead,
        pub usb_bulk_write: FnUsbBulkWrite,
        pub usb_clear_halt: FnUsbClearHalt,
        pub usb_strerror: FnUsbStrerror,
    }

    unsafe impl Send for LibUsb0Api {}
    unsafe impl Sync for LibUsb0Api {}

    static LIBUSB0_API: RwLock<Option<&'static LibUsb0Api>> = RwLock::new(None);
    /// Process-wide RW lock guarding libusb0's global bus/device list:
    /// - Exclusive lock for discovery/open/set_configuration/claim/close
    /// - Shared lock for concurrent bulk reads/writes across QuickTime (0x2A) and USBMux (0xFE)
    pub(super) static API_LOCK: RwLock<()> = RwLock::new(());

    unsafe fn load_sym<T>(module: HMODULE, name: &'static [u8]) -> std::result::Result<T, String> {
        let p = unsafe { GetProcAddress(module, PCSTR(name.as_ptr())) };
        match p {
            Some(f) => Ok(unsafe { std::mem::transmute_copy::<_, T>(&f) }),
            None => Err(crate::t!(
                "libusb0.dll 缺少导出函数 {}",
                String::from_utf8_lossy(name).trim_end_matches('\0')
            )),
        }
    }

    pub(super) fn api() -> Result<&'static LibUsb0Api> {
        if let Ok(guard) = LIBUSB0_API.read() {
            if let Some(a) = *guard {
                return Ok(a);
            }
        }

        let mut guard = LIBUSB0_API
            .write()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(a) = *guard {
            return Ok(a);
        }

        let loaded = unsafe {
            let wide: Vec<u16> = OsStr::new("libusb0.dll")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let module = LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|e| {
                    crate::t!(
                        "未检测到系统级 libusb0.dll（尚未安装逐设备 USB 滤镜驱动）: {}\n请运行 iscrcpy driver install 或直接启动 iscrcpy.exe 按提示自动安装",
                        e
                    )
                })
                .map_err(IscrcpyError::Video)?;

            let built = (|| -> std::result::Result<LibUsb0Api, String> {
                let api = LibUsb0Api {
                    _module: module,
                    usb_init: load_sym(module, b"usb_init\0")?,
                    usb_find_busses: load_sym(module, b"usb_find_busses\0")?,
                    usb_find_devices: load_sym(module, b"usb_find_devices\0")?,
                    usb_get_busses: load_sym(module, b"usb_get_busses\0")?,
                    usb_open: load_sym(module, b"usb_open\0")?,
                    usb_close: load_sym(module, b"usb_close\0")?,
                    usb_get_string_simple: load_sym(module, b"usb_get_string_simple\0")?,
                    usb_get_descriptor: load_sym(module, b"usb_get_descriptor\0")?,
                    usb_control_msg: load_sym(module, b"usb_control_msg\0")?,
                    usb_set_configuration: load_sym(module, b"usb_set_configuration\0")?,
                    usb_claim_interface: load_sym(module, b"usb_claim_interface\0")?,
                    usb_release_interface: load_sym(module, b"usb_release_interface\0")?,
                    usb_set_altinterface: load_sym(module, b"usb_set_altinterface\0")?,
                    usb_bulk_read: load_sym(module, b"usb_bulk_read\0")?,
                    usb_bulk_write: load_sym(module, b"usb_bulk_write\0")?,
                    usb_clear_halt: load_sym(module, b"usb_clear_halt\0")?,
                    usb_strerror: load_sym(module, b"usb_strerror\0")?,
                };
                (api.usb_init)();
                Ok(api)
            })();

            match built {
                Ok(api) => Ok(api),
                Err(msg) => {
                    let _ = FreeLibrary(module);
                    Err(IscrcpyError::Video(msg))
                }
            }
        }?;

        let leaked: &'static LibUsb0Api = Box::leak(Box::new(loaded));
        *guard = Some(leaked);
        Ok(leaked)
    }

    pub(super) fn strerror(api: &LibUsb0Api) -> String {
        unsafe {
            let p = (api.usb_strerror)();
            if p.is_null() {
                return "unknown libusb0 error".into();
            }
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

/// Check Windows driver & per-device `UpperFilters` status purely via Registry / filesystem
/// (NEVER opens any USB device handle).
pub fn inspect_filter_driver_status(target_serial: Option<&str>) -> FilterDriverStatus {
    #[cfg(windows)]
    {
        use windows::Win32::Devices::DeviceAndDriverInstallation::{
            CM_Get_DevNode_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW,
            CR_BUFFER_SMALL, CR_SUCCESS,
        };
        use windows::Win32::Devices::Properties::{DEVPKEY_Device_Stack, DEVPROPTYPE};
        use windows::Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_MULTI_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW,
            RegOpenKeyExW, RegQueryValueExW,
        };
        use windows::core::PCWSTR;

        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dll_ok = PathBuf::from(&sys_root).join(r"System32\libusb0.dll").is_file();
        let sys_ok = PathBuf::from(&sys_root)
            .join(r"System32\drivers\libusb0.sys")
            .is_file();

        let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let service_ok = unsafe {
            let svc_path = to_wide(r"SYSTEM\CurrentControlSet\Services\libusb0");
            let mut svc_key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(svc_path.as_ptr()),
                Some(0),
                KEY_READ,
                &mut svc_key,
            )
            .is_ok()
            {
                let _ = RegCloseKey(svc_key);
                true
            } else {
                false
            }
        };

        let query_devnode_stack = |instance_id: &str| -> (bool, Vec<String>) {
            let w = to_wide(instance_id);
            let mut dev_inst = 0u32;
            let cr = unsafe {
                CM_Locate_DevNodeW(&mut dev_inst, PCWSTR(w.as_ptr()), CM_LOCATE_DEVNODE_NORMAL)
            };
            if cr != CR_SUCCESS {
                return (false, Vec::new());
            }
            let mut prop_type = DEVPROPTYPE(0);
            let mut buf_size = 0u32;
            let cr1 = unsafe {
                CM_Get_DevNode_PropertyW(
                    dev_inst,
                    &DEVPKEY_Device_Stack,
                    &mut prop_type,
                    None,
                    &mut buf_size,
                    0,
                )
            };
            if (cr1 != CR_BUFFER_SMALL && cr1 != CR_SUCCESS) || buf_size < 2 {
                return (true, Vec::new());
            }
            let mut buf = vec![0u8; buf_size as usize];
            let cr2 = unsafe {
                CM_Get_DevNode_PropertyW(
                    dev_inst,
                    &DEVPKEY_Device_Stack,
                    &mut prop_type,
                    Some(buf.as_mut_ptr()),
                    &mut buf_size,
                    0,
                )
            };
            if cr2 != CR_SUCCESS {
                return (true, Vec::new());
            }
            let u16s: Vec<u16> = buf[..(buf_size as usize).min(buf.len())]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let stack = u16s
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(String::from_utf16_lossy)
                .collect();
            (true, stack)
        };

        let read_multi_sz = |hkey: HKEY, name: &str| -> Vec<String> {
            let wname = to_wide(name);
            let mut ty = Default::default();
            let mut len = 0u32;
            let st = unsafe {
                RegQueryValueExW(hkey, PCWSTR(wname.as_ptr()), None, Some(&mut ty), None, Some(&mut len))
            };
            if st.is_err() || len < 2 {
                return Vec::new();
            }
            let mut buf = vec![0u8; len as usize];
            let st = unsafe {
                RegQueryValueExW(
                    hkey,
                    PCWSTR(wname.as_ptr()),
                    None,
                    Some(&mut ty),
                    Some(buf.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            if st.is_err() {
                return Vec::new();
            }
            let u16s: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            if ty == REG_MULTI_SZ {
                u16s.split(|&c| c == 0)
                    .filter(|s| !s.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect()
            } else if ty == REG_SZ {
                let s = String::from_utf16_lossy(&u16s)
                    .trim_end_matches('\0')
                    .to_string();
                if s.is_empty() { Vec::new() } else { vec![s] }
            } else {
                Vec::new()
            }
        };

        let mut best_rank: Option<(bool, bool, bool, bool)> = None;
        let mut found_id = None;
        let mut found_present = false;
        let mut found_service = None;
        let mut found_upper = Vec::new();
        let mut found_lower = Vec::new();
        let mut found_stack = Vec::new();

        unsafe {
            let usb_path = to_wide(r"SYSTEM\CurrentControlSet\Enum\USB");
            let mut usb_key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(usb_path.as_ptr()),
                Some(0),
                KEY_READ,
                &mut usb_key,
            )
            .is_ok()
            {
                let mut idx = 0u32;
                let mut name_buf = [0u16; 256];
                loop {
                    let mut name_len = name_buf.len() as u32;
                    let res = RegEnumKeyExW(
                        usb_key,
                        idx,
                        Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                        &mut name_len,
                        None,
                        None,
                        None,
                        None,
                    );
                    if res.is_err() {
                        break;
                    }
                    idx += 1;
                    let sub = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                    let sub_upper = sub.to_ascii_uppercase();
                    if !sub_upper.starts_with("VID_05AC&PID_") || sub_upper.contains("&MI_") {
                        continue;
                    }
                    let sub_path = to_wide(&format!(r"SYSTEM\CurrentControlSet\Enum\USB\{sub}"));
                    let mut sub_key = HKEY::default();
                    if RegOpenKeyExW(
                        HKEY_LOCAL_MACHINE,
                        PCWSTR(sub_path.as_ptr()),
                        Some(0),
                        KEY_READ,
                        &mut sub_key,
                    )
                    .is_ok()
                    {
                        let mut sidx = 0u32;
                        let mut sbuf = [0u16; 256];
                        loop {
                            let mut slen = sbuf.len() as u32;
                            let sres = RegEnumKeyExW(
                                sub_key,
                                sidx,
                                Some(windows::core::PWSTR(sbuf.as_mut_ptr())),
                                &mut slen,
                                None,
                                None,
                                None,
                                None,
                            );
                            if sres.is_err() {
                                break;
                            }
                            sidx += 1;
                            let serial_key = String::from_utf16_lossy(&sbuf[..slen as usize]);
                            if let Some(want) = target_serial {
                                if !serials_equal(&serial_key, want) {
                                    continue;
                                }
                            }
                            let inst_id = format!(r"USB\{sub}\{serial_key}");
                            let inst_path = to_wide(&format!(
                                r"SYSTEM\CurrentControlSet\Enum\{inst_id}"
                            ));
                            let mut inst_key = HKEY::default();
                            if RegOpenKeyExW(
                                HKEY_LOCAL_MACHINE,
                                PCWSTR(inst_path.as_ptr()),
                                Some(0),
                                KEY_READ,
                                &mut inst_key,
                            )
                            .is_ok()
                            {
                                let upper = read_multi_sz(inst_key, "UpperFilters");
                                let lower = read_multi_sz(inst_key, "LowerFilters");
                                let svc = read_multi_sz(inst_key, "Service").into_iter().next();
                                let _ = RegCloseKey(inst_key);
                                let (present, stack) = query_devnode_stack(&inst_id);
                                let is_usbccgp = svc
                                    .as_deref()
                                    .map(|s| s.eq_ignore_ascii_case("usbccgp"))
                                    .unwrap_or(false);
                                let has_filter =
                                    upper.iter().any(|f| f.eq_ignore_ascii_case("libusb0"));
                                let live_in_stack = stack
                                    .iter()
                                    .any(|s| s.to_ascii_lowercase().contains("libusb0"));
                                let rank = (present, live_in_stack, is_usbccgp, has_filter);
                                if best_rank.map(|b| rank > b).unwrap_or(true) {
                                    best_rank = Some(rank);
                                    found_id = Some(inst_id);
                                    found_present = present;
                                    found_service = svc;
                                    found_upper = upper;
                                    found_lower = lower;
                                    found_stack = stack;
                                }
                            }
                        }
                        let _ = RegCloseKey(sub_key);
                    }
                }
                let _ = RegCloseKey(usb_key);
            }
        }

        let attached = found_upper.iter().any(|f| f.eq_ignore_ascii_case("libusb0"));
        let live_in_stack = found_stack
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("libusb0"));
        FilterDriverStatus {
            libusb0_dll_present: dll_ok,
            libusb0_sys_present: sys_ok,
            libusb0_service_present: service_ok,
            apple_parent_instance_id: found_id,
            apple_parent_present: found_present,
            apple_parent_service: found_service,
            upper_filters: found_upper,
            lower_filters: found_lower,
            device_stack: found_stack,
            filter_attached: attached,
            filter_live_in_stack: live_in_stack,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = target_serial;
        FilterDriverStatus {
            libusb0_dll_present: false,
            libusb0_sys_present: false,
            libusb0_service_present: false,
            apple_parent_instance_id: None,
            apple_parent_present: false,
            apple_parent_service: None,
            upper_filters: Vec::new(),
            lower_filters: Vec::new(),
            device_stack: Vec::new(),
            filter_attached: false,
            filter_live_in_stack: false,
        }
    }
}

/// True if `libusb0.dll` + `libusb0.sys` + kernel service are installed and attached to the target Apple parent device.
pub fn is_filter_ready(target_serial: Option<&str>) -> bool {
    inspect_filter_driver_status(target_serial).is_ready()
}

// ============================================================================
// Descriptor parsing helpers (safe bounds-checked)
// ============================================================================

fn c_char_buf_to_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

unsafe fn topology_for(dev: *const UsbDevice) -> String {
    if dev.is_null() {
        return String::new();
    }
    let bus = unsafe { std::ptr::addr_of!((*dev).bus).read_unaligned() };
    if bus.is_null() {
        return String::new();
    }
    let dirname = unsafe {
        let ptr = std::ptr::addr_of!((*bus).dirname) as *const [c_char; LIBUSB_PATH_MAX];
        c_char_buf_to_string(&*ptr)
    };
    let loc = unsafe { std::ptr::addr_of!((*bus).location).read_unaligned() };
    let fname = unsafe {
        let ptr = std::ptr::addr_of!((*dev).filename) as *const [c_char; LIBUSB_PATH_MAX];
        c_char_buf_to_string(&*ptr)
    };
    format!("{dirname}:{loc:08x}:{fname}")
}

unsafe fn find_endpoints_in_device(
    dev: *const UsbDevice,
    subclass: u8,
    prefer_config: Option<u8>,
) -> BulkEndpoints {
    let mut best = BulkEndpoints::default();
    if dev.is_null() {
        return best;
    }
    let desc = unsafe { std::ptr::addr_of!((*dev).descriptor).read_unaligned() };
    let configs_ptr = unsafe { std::ptr::addr_of!((*dev).config).read_unaligned() };
    if configs_ptr.is_null() {
        return best;
    }
    for c in 0..desc.b_num_configurations as usize {
        let cfg = unsafe { configs_ptr.add(c).read_unaligned() };
        if let Some(want_cfg) = prefer_config {
            if cfg.b_configuration_value != want_cfg {
                continue;
            }
        }
        if cfg.interface.is_null() {
            continue;
        }
        for i in 0..cfg.b_num_interfaces as usize {
            let group = unsafe { cfg.interface.add(i).read_unaligned() };
            if group.altsetting.is_null() || group.num_altsetting <= 0 {
                continue;
            }
            for a in 0..group.num_altsetting as usize {
                let intf = unsafe { group.altsetting.add(a).read_unaligned() };
                if intf.b_interface_class != USB_CLASS_VENDOR_SPEC
                    || intf.b_interface_sub_class != subclass
                {
                    continue;
                }
                if intf.endpoint.is_null() {
                    continue;
                }
                let mut cand = BulkEndpoints {
                    configuration: cfg.b_configuration_value,
                    interface_number: intf.b_interface_number,
                    alternate_setting: intf.b_alternate_setting,
                    ..BulkEndpoints::default()
                };
                for e in 0..intf.b_num_endpoints as usize {
                    let ep = unsafe { intf.endpoint.add(e).read_unaligned() };
                    if (ep.bm_attributes & USB_ENDPOINT_TYPE_MASK) != USB_ENDPOINT_TYPE_BULK {
                        continue;
                    }
                    let mps = ep.w_max_packet_size;
                    if (ep.b_endpoint_address & USB_ENDPOINT_DIR_MASK) != 0 {
                        if mps >= cand.bulk_in_packet_size {
                            cand.bulk_in = ep.b_endpoint_address;
                            cand.bulk_in_packet_size = mps;
                        }
                    } else if mps >= cand.bulk_out_packet_size {
                        cand.bulk_out = ep.b_endpoint_address;
                        cand.bulk_out_packet_size = mps;
                    }
                }
                if cand.is_valid() {
                    let cand_pkt = cand.bulk_in_packet_size.min(cand.bulk_out_packet_size);
                    let best_pkt = best.bulk_in_packet_size.min(best.bulk_out_packet_size);
                    if !best.is_valid()
                        || cand.configuration > best.configuration
                        || (cand.configuration == best.configuration && cand_pkt > best_pkt)
                    {
                        best = cand;
                    }
                }
            }
        }
    }
    best
}

unsafe fn find_normal_mux_configuration(dev: *const UsbDevice) -> u8 {
    let mut selected = 0u8;
    if dev.is_null() {
        return 0;
    }
    let desc = unsafe { std::ptr::addr_of!((*dev).descriptor).read_unaligned() };
    let configs_ptr = unsafe { std::ptr::addr_of!((*dev).config).read_unaligned() };
    if configs_ptr.is_null() {
        return 0;
    }
    for c in 0..desc.b_num_configurations as usize {
        let cfg = unsafe { configs_ptr.add(c).read_unaligned() };
        if cfg.interface.is_null() {
            continue;
        }
        let mut has_mux = false;
        let mut has_qt = false;
        for i in 0..cfg.b_num_interfaces as usize {
            let group = unsafe { cfg.interface.add(i).read_unaligned() };
            if group.altsetting.is_null() || group.num_altsetting <= 0 {
                continue;
            }
            for a in 0..group.num_altsetting as usize {
                let intf = unsafe { group.altsetting.add(a).read_unaligned() };
                if intf.b_interface_class == USB_CLASS_VENDOR_SPEC {
                    if intf.b_interface_sub_class == SUBCLASS_USBMUX {
                        has_mux = true;
                    }
                    if intf.b_interface_sub_class == SUBCLASS_QUICKTIME
                        || intf.b_interface_sub_class == SUBCLASS_QUICKTIME_PLACEHOLDER
                    {
                        has_qt = true;
                    }
                }
            }
        }
        if has_mux && !has_qt {
            selected = selected.max(cfg.b_configuration_value);
        }
    }
    selected
}

/// Parse a raw USB configuration descriptor blob to locate QuickTime (`0xFF/0x2A`) endpoints.
pub fn parse_raw_config_descriptor(raw: &[u8], subclass: u8) -> BulkEndpoints {
    if raw.len() < 9 || raw[0] < 9 || raw[1] != USB_DT_CONFIG {
        return BulkEndpoints::default();
    }
    let cfg_val = raw[5];
    let mut best = BulkEndpoints::default();
    let mut cand = BulkEndpoints {
        configuration: cfg_val,
        ..BulkEndpoints::default()
    };
    let mut in_target = false;
    let mut off = 0usize;
    while off + 2 <= raw.len() {
        let len = raw[off] as usize;
        let dtype = raw[off + 1];
        if len < 2 || off + len > raw.len() {
            break;
        }
        if dtype == USB_DT_INTERFACE && len >= 9 {
            in_target = raw[off + 5] == USB_CLASS_VENDOR_SPEC && raw[off + 6] == subclass;
            if in_target {
                cand = BulkEndpoints {
                    configuration: cfg_val,
                    interface_number: raw[off + 2],
                    alternate_setting: raw[off + 3],
                    ..BulkEndpoints::default()
                };
            }
        } else if in_target && dtype == USB_DT_ENDPOINT && len >= 7 {
            if (raw[off + 3] & USB_ENDPOINT_TYPE_MASK) == USB_ENDPOINT_TYPE_BULK {
                let addr = raw[off + 2];
                let mps = u16::from_le_bytes([raw[off + 4], raw[off + 5]]);
                if (addr & USB_ENDPOINT_DIR_MASK) != 0 {
                    if mps >= cand.bulk_in_packet_size {
                        cand.bulk_in = addr;
                        cand.bulk_in_packet_size = mps;
                    }
                } else if mps >= cand.bulk_out_packet_size {
                    cand.bulk_out = addr;
                    cand.bulk_out_packet_size = mps;
                }
                if cand.is_valid() {
                    best = cand;
                }
            }
        }
        off += len;
    }
    best
}

// ============================================================================
// Active streaming handles (`QuickTimeUsbHandle` for 0x2A, `UsbMuxInterfaceHandle` for 0xFE)
// ============================================================================

#[cfg(windows)]
mod win_handles {
    use super::win_api::{API_LOCK, LibUsb0Api, api, strerror};
    use super::*;

    unsafe fn read_serial_string(
        api: &LibUsb0Api,
        handle: *mut UsbDevHandle,
        idx: u8,
    ) -> Option<String> {
        if idx == 0 {
            return None;
        }
        let mut buf = [0u8; 256];
        let n = unsafe {
            (api.usb_get_string_simple)(
                handle,
                idx as c_int,
                buf.as_mut_ptr() as *mut c_char,
                buf.len(),
            )
        };
        if n <= 0 {
            return None;
        }
        let slice = &buf[..(n as usize).min(buf.len())];
        let s = String::from_utf8_lossy(slice)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    unsafe fn get_active_config(api: &LibUsb0Api, handle: *mut UsbDevHandle) -> Option<u8> {
        let mut val: u8 = 0;
        let rc = unsafe {
            (api.usb_control_msg)(
                handle,
                0x80,
                USB_REQ_GET_CONFIGURATION as c_int,
                0,
                0,
                (&mut val as *mut u8) as *mut c_char,
                1,
                1000,
            )
        };
        if rc == 1 { Some(val) } else { None }
    }

    unsafe fn observe_live_config_descriptors(
        api: &LibUsb0Api,
        handle: *mut UsbDevHandle,
        expected_cfg: u8,
        subclass: u8,
    ) -> (u8, BulkEndpoints, Option<u8>) {
        let mut dev_desc = UsbDeviceDescriptor::default();
        let rc = unsafe {
            (api.usb_get_descriptor)(
                handle,
                USB_DT_DEVICE,
                0,
                (&mut dev_desc as *mut UsbDeviceDescriptor) as *mut c_void,
                std::mem::size_of::<UsbDeviceDescriptor>() as c_int,
            )
        };
        if rc < std::mem::size_of::<UsbDeviceDescriptor>() as c_int {
            return (0, BulkEndpoints::default(), None);
        }
        let num_cfgs = dev_desc.b_num_configurations;
        let mut found = BulkEndpoints::default();
        for idx in 0..num_cfgs {
            let mut hdr = [0u8; 9];
            let r = unsafe {
                (api.usb_get_descriptor)(
                    handle,
                    USB_DT_CONFIG,
                    idx,
                    hdr.as_mut_ptr() as *mut c_void,
                    9,
                )
            };
            if r < 9 || hdr[0] < 9 || hdr[1] != USB_DT_CONFIG {
                continue;
            }
            let total = u16::from_le_bytes([hdr[2], hdr[3]]) as usize;
            if total < 9 || total > 64 * 1024 {
                continue;
            }
            let mut blob = vec![0u8; total];
            let r2 = unsafe {
                (api.usb_get_descriptor)(
                    handle,
                    USB_DT_CONFIG,
                    idx,
                    blob.as_mut_ptr() as *mut c_void,
                    total as c_int,
                )
            };
            if r2 < 9 {
                continue;
            }
            blob.truncate((r2 as usize).min(total));
            if expected_cfg != 0 && blob[5] != expected_cfg {
                continue;
            }
            let ep = parse_raw_config_descriptor(&blob, subclass);
            if ep.is_valid() {
                found = ep;
                break;
            }
        }
        let active = unsafe { get_active_config(api, handle) };
        (num_cfgs, found, active)
    }

    unsafe fn refresh_and_find_locked(
        api: &LibUsb0Api,
        target_serial: &str,
    ) -> Result<(*mut UsbDevice, *mut UsbDevHandle, AppleUsbIdentity)> {
        if unsafe { (api.usb_find_busses)() } < 0 {
            return Err(IscrcpyError::Video(crate::t!(
                "usb_find_busses 失败: {}",
                strerror(api)
            )));
        }
        if unsafe { (api.usb_find_devices)() } < 0 {
            return Err(IscrcpyError::Video(crate::t!(
                "usb_find_devices 失败: {}",
                strerror(api)
            )));
        }

        let mut bus = unsafe { (api.usb_get_busses)() };
        while !bus.is_null() {
            let mut dev = unsafe { std::ptr::addr_of!((*bus).devices).read_unaligned() };
            while !dev.is_null() {
                let desc = unsafe { std::ptr::addr_of!((*dev).descriptor).read_unaligned() };
                if desc.id_vendor == APPLE_VENDOR_ID && desc.i_serial_number != 0 {
                    let handle = unsafe { (api.usb_open)(dev) };
                    if !handle.is_null() {
                        // Retry briefly if serial lags immediately after PnP re-enumeration
                        let mut ser = unsafe { read_serial_string(api, handle, desc.i_serial_number) };
                        if ser.is_none() {
                            for _ in 0..3 {
                                std::thread::sleep(Duration::from_millis(60));
                                ser = unsafe {
                                    read_serial_string(api, handle, desc.i_serial_number)
                                };
                                if ser.is_some() {
                                    break;
                                }
                            }
                        }
                        if let Some(serial) = ser {
                            if target_serial.is_empty() || serials_equal(&serial, target_serial) {
                                let qt_ep = unsafe {
                                    find_endpoints_in_device(dev, SUBCLASS_QUICKTIME, None)
                                };
                                let mux_cfg = unsafe { find_normal_mux_configuration(dev) };
                                let active = unsafe { get_active_config(api, handle) };
                                let mut highest_cfg = 0u8;
                                let configs_ptr =
                                    unsafe { std::ptr::addr_of!((*dev).config).read_unaligned() };
                                if !configs_ptr.is_null() {
                                    for c in 0..desc.b_num_configurations as usize {
                                        let cfg = unsafe { configs_ptr.add(c).read_unaligned() };
                                        highest_cfg = highest_cfg.max(cfg.b_configuration_value);
                                    }
                                }
                                let expected_qt = if qt_ep.is_valid() {
                                    qt_ep.configuration
                                } else {
                                    highest_cfg.saturating_add(1)
                                };
                                let mux_ep = unsafe {
                                    find_endpoints_in_device(
                                        dev,
                                        SUBCLASS_USBMUX,
                                        if qt_ep.is_valid() {
                                            Some(qt_ep.configuration)
                                        } else {
                                            None
                                        },
                                    )
                                };
                                let id = AppleUsbIdentity {
                                    serial,
                                    vendor_id: desc.id_vendor,
                                    product_id: desc.id_product,
                                    topology_id: unsafe { topology_for(dev) },
                                    configuration_count: desc.b_num_configurations,
                                    highest_configuration_value: highest_cfg,
                                    active_configuration: active.unwrap_or(0),
                                    active_configuration_known: active.is_some(),
                                    mux_configuration: mux_cfg,
                                    expected_quicktime_configuration: expected_qt,
                                    quicktime_endpoints: qt_ep,
                                    usbmux_endpoints: mux_ep,
                                };
                                return Ok((dev, handle, id));
                            }
                        }
                        unsafe {
                            let _ = (api.usb_close)(handle);
                        }
                    }
                }
                dev = unsafe { std::ptr::addr_of!((*dev).next).read_unaligned() };
            }
            bus = unsafe { std::ptr::addr_of!((*bus).next).read_unaligned() };
        }

        Err(IscrcpyError::Video(crate::t!(
            "libusb0 未找到目标 Apple 设备（serial={}）。请确认已为该设备安装 libusb-win32 逐设备滤镜并已生效。",
            if target_serial.is_empty() { "<auto>" } else { target_serial }
        )))
    }

    /// Inspect an exact Apple USB device's current configuration state (used explicitly at session start).
    pub fn probe_apple_device(target_serial: &str) -> Result<AppleUsbIdentity> {
        let api = api()?;
        let _guard = API_LOCK
            .write()
            .map_err(|_| IscrcpyError::Video(crate::t!("libusb0 锁异常")))?;
        let (_dev, handle, id) = unsafe { refresh_and_find_locked(api, target_serial)? };
        unsafe {
            let _ = (api.usb_close)(handle);
        }
        Ok(id)
    }

    /// Owned `libusb0` handle claiming a single vendor interface (`0x2A` QuickTime or `0xFE` USBMux).
    pub struct LibUsb0InterfaceHandle {
        handle: *mut UsbDevHandle,
        pub endpoints: BulkEndpoints,
        pub identity: AppleUsbIdentity,
    }

    unsafe impl Send for LibUsb0InterfaceHandle {}
    unsafe impl Sync for LibUsb0InterfaceHandle {}

    impl LibUsb0InterfaceHandle {
        /// Open and claim the QuickTime (`0xFF/0x2A`) bulk interface on an already-activated device.
        pub fn open_quicktime(
            target_serial: &str,
            expected_qt_cfg: u8,
            allow_set_config_once: bool,
        ) -> Result<Self> {
            let api = api()?;
            let _guard = API_LOCK
                .write()
                .map_err(|_| IscrcpyError::Video(crate::t!("libusb0 锁异常")))?;
            // Retry briefly after isolated `usb-switch activate` so transient PnP re-enumeration
            // settling never triggers a spurious "device not found".
            let find_deadline = Instant::now() + Duration::from_secs(6);
            let (_dev, handle, mut id) = loop {
                match unsafe { refresh_and_find_locked(api, target_serial) } {
                    Ok(found) => break found,
                    Err(e) => {
                        if Instant::now() >= find_deadline {
                            return Err(e);
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            };

            // Ensure descriptor & active configuration reflect the newly activated QuickTime config
            let mut ep = id.quicktime_endpoints;
            if !ep.is_valid() || !id.quicktime_active() {
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    let (ncfg, live_ep, live_active) = unsafe {
                        observe_live_config_descriptors(
                            api,
                            handle,
                            expected_qt_cfg,
                            SUBCLASS_QUICKTIME,
                        )
                    };
                    if live_ep.is_valid() && live_active == Some(live_ep.configuration) {
                        ep = live_ep;
                        id.configuration_count = ncfg;
                        id.quicktime_endpoints = live_ep;
                        id.active_configuration = live_ep.configuration;
                        id.active_configuration_known = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }

            if !ep.is_valid() {
                unsafe {
                    let _ = (api.usb_close)(handle);
                }
                return Err(IscrcpyError::Video(crate::t!(
                    "设备 {} 未暴露 QuickTime (0x2A) 接口 (active_cfg={}, cfgs={})",
                    id.serial,
                    id.active_configuration,
                    id.configuration_count
                )));
            }

            // Claim first. Only issue ONE descriptor-verified SET_CONFIGURATION if libusb0 reports
            // `-22 invalid configuration 0` (its pipe table hasn't been initialized for this config yet).
            let mut rc = unsafe { (api.usb_claim_interface)(handle, ep.interface_number as c_int) };
            if rc < 0 {
                let detail = strerror(api);
                if allow_set_config_once
                    && rc == LIBUSB0_EINVAL
                    && detail.contains("invalid configuration 0")
                {
                    log::info!(
                        "{}",
                        crate::t!(
                            "libusb0 管道表未初始化，执行一次 usb_set_configuration({}) 后重新 claim 接口 {}",
                            ep.configuration,
                            ep.interface_number
                        )
                    );
                    let set_rc =
                        unsafe { (api.usb_set_configuration)(handle, ep.configuration as c_int) };
                    if set_rc < 0 {
                        let e2 = strerror(api);
                        unsafe {
                            let _ = (api.usb_close)(handle);
                        }
                        return Err(IscrcpyError::Video(crate::t!(
                            "usb_set_configuration({}) 失败 (rc={}): {}",
                            ep.configuration,
                            set_rc,
                            e2
                        )));
                    }
                    rc = unsafe { (api.usb_claim_interface)(handle, ep.interface_number as c_int) };
                }
            }
            if rc < 0 {
                let detail = strerror(api);
                unsafe {
                    let _ = (api.usb_close)(handle);
                }
                return Err(IscrcpyError::Video(crate::t!(
                    "claim QuickTime 接口 {} 失败 (rc={}): {}",
                    ep.interface_number,
                    rc,
                    detail
                )));
            }

            if ep.alternate_setting != 0 {
                let alt_rc =
                    unsafe { (api.usb_set_altinterface)(handle, ep.alternate_setting as c_int) };
                if alt_rc < 0 {
                    let detail = strerror(api);
                    unsafe {
                        let _ = (api.usb_close)(handle);
                    }
                    return Err(IscrcpyError::Video(crate::t!(
                        "set_altinterface({}) 失败: {}",
                        ep.alternate_setting,
                        detail
                    )));
                }
            }

            // Clear endpoint halts on both QuickTime bulk pipes
            unsafe {
                let _ = (api.usb_clear_halt)(handle, ep.bulk_in as c_uint);
                let _ = (api.usb_clear_halt)(handle, ep.bulk_out as c_uint);
            }

            log::info!(
                "{}",
                crate::t!(
                    "已打开 QuickTime USB 接口: cfg={}, intf={}, IN={}({}B), OUT={}({}B)",
                    ep.configuration,
                    ep.interface_number,
                    format!("0x{:02X}", ep.bulk_in),
                    ep.bulk_in_packet_size,
                    format!("0x{:02X}", ep.bulk_out),
                    ep.bulk_out_packet_size
                )
            );

            Ok(Self {
                handle,
                endpoints: ep,
                identity: id,
            })
        }

        /// Open a SECOND `usb_open` handle on the same already-activated device and claim its
        /// USBMux (`0xFF/0xFE`) interface so USB HID control coexists with QuickTime video.
        pub fn open_usbmux_coexistent(target_serial: &str, active_qt_cfg: u8) -> Result<Self> {
            let api = api()?;
            let _guard = API_LOCK
                .write()
                .map_err(|_| IscrcpyError::Video(crate::t!("libusb0 锁异常")))?;
            let find_deadline = Instant::now() + Duration::from_secs(4);
            let (_dev, handle, mut id) = loop {
                match unsafe { refresh_and_find_locked(api, target_serial) } {
                    Ok(found) => break found,
                    Err(e) => {
                        if Instant::now() >= find_deadline {
                            return Err(e);
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            };

            let mut ep = id.usbmux_endpoints;
            if !ep.is_valid() {
                let (_, live_ep, _) = unsafe {
                    observe_live_config_descriptors(api, handle, active_qt_cfg, SUBCLASS_USBMUX)
                };
                ep = live_ep;
                id.usbmux_endpoints = live_ep;
            }
            if !ep.is_valid() {
                unsafe {
                    let _ = (api.usb_close)(handle);
                }
                return Err(IscrcpyError::Device(crate::t!(
                    "QuickTime 配置 {} 中未找到 USBMux (0xFE) 接口",
                    active_qt_cfg
                )));
            }

            // Do NOT call usb_set_configuration here (would reset the live QuickTime pipe!).
            // Note: libusb0's per-handle `dev->config` field may be 0 on a brand-new `usb_open`;
            // let's check: in libusb-win32 `usb_open` initializes `config` from active config via
            // `LIBUSB_IOCTL_GET_CONFIGURATION` (or returns -22 if uninitialized).
            let mut rc = unsafe { (api.usb_claim_interface)(handle, ep.interface_number as c_int) };
            if rc < 0 {
                let detail = strerror(api);
                if rc == LIBUSB0_EINVAL && detail.contains("invalid configuration 0") {
                    // Fallback: set the SAME active configuration (no PnP reset when unchanged)
                    let _ = unsafe { (api.usb_set_configuration)(handle, ep.configuration as c_int) };
                    rc = unsafe { (api.usb_claim_interface)(handle, ep.interface_number as c_int) };
                }
            }
            if rc < 0 {
                let detail = strerror(api);
                unsafe {
                    let _ = (api.usb_close)(handle);
                }
                return Err(IscrcpyError::Device(crate::t!(
                    "claim USBMux 共存接口 {} 失败 (rc={}): {}",
                    ep.interface_number,
                    rc,
                    detail
                )));
            }

            unsafe {
                let _ = (api.usb_clear_halt)(handle, ep.bulk_in as c_uint);
                let _ = (api.usb_clear_halt)(handle, ep.bulk_out as c_uint);
            }

            log::info!(
                "{}",
                crate::t!(
                    "已打开 USBMux 共存接口: cfg={}, intf={}, IN={}({}B), OUT={}({}B)",
                    ep.configuration,
                    ep.interface_number,
                    format!("0x{:02X}", ep.bulk_in),
                    ep.bulk_in_packet_size,
                    format!("0x{:02X}", ep.bulk_out),
                    ep.bulk_out_packet_size
                )
            );

            Ok(Self {
                handle,
                endpoints: ep,
                identity: id,
            })
        }

        /// Read up to `dst.len()` bytes from the bulk IN endpoint. Returns `Ok(0)` on timeout.
        pub fn bulk_read(&self, dst: &mut [u8], timeout_ms: u32) -> Result<usize> {
            let api = api()?;
            let _shared = API_LOCK
                .read()
                .map_err(|_| IscrcpyError::Video(crate::t!("libusb0 锁异常")))?;
            let size = dst.len().min(i32::MAX as usize) as c_int;
            for attempt in 0..=8 {
                let rc = unsafe {
                    (api.usb_bulk_read)(
                        self.handle,
                        self.endpoints.bulk_in as c_int,
                        dst.as_mut_ptr() as *mut c_char,
                        size,
                        timeout_ms as c_int,
                    )
                };
                if rc == LIBUSB0_TIMED_OUT {
                    return Ok(0);
                }
                if rc == LIBUSB0_NO_DEVICE && attempt < 8 {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                if rc < 0 {
                    return Err(IscrcpyError::Video(crate::t!(
                        "USB bulk_read ({}) 失败 (rc={}): {}",
                        format!("0x{:02X}", self.endpoints.bulk_in),
                        rc,
                        strerror(api)
                    )));
                }
                return Ok(rc as usize);
            }
            Ok(0)
        }

        /// Write all bytes (or a zero-length packet when `src.is_empty()`) to the bulk OUT endpoint.
        pub fn bulk_write(&self, src: &[u8], timeout_ms: u32) -> Result<()> {
            let api = api()?;
            let _shared = API_LOCK
                .read()
                .map_err(|_| IscrcpyError::Video(crate::t!("libusb0 锁异常")))?;
            if src.is_empty() {
                // Zero-length packet (ZLP) for USBMux when payload is multiple of wMaxPacketSize
                let rc = unsafe {
                    (api.usb_bulk_write)(
                        self.handle,
                        self.endpoints.bulk_out as c_int,
                        std::ptr::null_mut(),
                        0,
                        timeout_ms as c_int,
                    )
                };
                if rc < 0 {
                    return Err(IscrcpyError::Video(crate::t!(
                        "USB bulk_write ZLP ({}) 失败 (rc={}): {}",
                        format!("0x{:02X}", self.endpoints.bulk_out),
                        rc,
                        strerror(api)
                    )));
                }
                return Ok(());
            }
            let mut off = 0usize;
            while off < src.len() {
                let chunk = (src.len() - off).min(i32::MAX as usize) as c_int;
                let rc = unsafe {
                    (api.usb_bulk_write)(
                        self.handle,
                        self.endpoints.bulk_out as c_int,
                        src[off..].as_ptr() as *mut c_char,
                        chunk,
                        timeout_ms as c_int,
                    )
                };
                if rc <= 0 {
                    return Err(IscrcpyError::Video(crate::t!(
                        "USB bulk_write ({}) 失败 (rc={}): {}",
                        format!("0x{:02X}", self.endpoints.bulk_out),
                        rc,
                        strerror(api)
                    )));
                }
                off += rc as usize;
            }
            Ok(())
        }

        /// Send Apple's QuickTime handshake kick (`0x40, 0x40, 0x6400, 0x6400`) when a newly
        /// activated device hasn't sent its initial `PING` after ~1s.
        pub fn recover_quicktime_handshake(&self) -> Result<()> {
            let api = api()?;
            let _guard = API_LOCK
                .write()
                .map_err(|_| IscrcpyError::Video(crate::t!("libusb0 锁异常")))?;
            let rc = unsafe {
                (api.usb_control_msg)(
                    self.handle,
                    0x40,
                    0x40,
                    0x6400,
                    0x6400,
                    std::ptr::null_mut(),
                    0,
                    1000,
                )
            };
            if rc < 0 {
                return Err(IscrcpyError::Video(crate::t!(
                    "QuickTime recover_handshake (0x40/0x40) 失败 (rc={}): {}",
                    rc,
                    strerror(api)
                )));
            }
            Ok(())
        }
    }

    impl Drop for LibUsb0InterfaceHandle {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                if let Ok(api) = api() {
                    if let Ok(_guard) = API_LOCK.write() {
                        // `usb_close` releases the claimed interface internally; do NOT double-release.
                        unsafe {
                            let _ = (api.usb_close)(self.handle);
                        }
                    }
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }

    // ========================================================================
    // Isolated child-process `0x40/0x52` configuration switch (BSOD-proof!)
    // ========================================================================

    /// Spawn `current_exe() usb-switch <activate|restore> <serial> <expected_qt_cfg>` in an
    /// isolated short-lived subprocess so the invalidated `libusb0` handle is never closed
    /// inside the main process while `AppleLowerFilter` tears down WDF objects.
    pub fn run_isolated_config_switch(
        activate: bool,
        serial: &str,
        expected_qt_cfg: u8,
    ) -> Result<()> {
        let exe = std::env::current_exe()
            .map_err(|e| IscrcpyError::Video(crate::t!("无法定位当前可执行文件: {}", e)))?;
        let op = if activate { "activate" } else { "restore" };
        log::info!(
            "{}",
            crate::t!(
                "正在隔离子进程执行 USB 配置切换: op={}, serial={}, expected_qt_cfg={}",
                op,
                serial,
                expected_qt_cfg
            )
        );
        let out = std::process::Command::new(&exe)
            .args(["usb-switch", op, serial, &expected_qt_cfg.to_string()])
            .output()
            .map_err(|e| IscrcpyError::Video(crate::t!("启动 usb-switch 子进程失败: {}", e)))?;

        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        log::info!(
            "{}",
            crate::t!(
                "usb-switch({}) 退出码={} | stdout={} | stderr={}",
                op,
                code,
                stdout.trim(),
                stderr.trim()
            )
        );
        // Exit 0 = switched and PnP stabilized; Exit 20 = already in desired configuration
        if code == 0 || code == 20 {
            return Ok(());
        }
        Err(IscrcpyError::Video(crate::t!(
            "USB 配置切换 ({}) 失败 (exit={}): {}",
            op,
            code,
            if !stderr.trim().is_empty() {
                stderr.trim().to_string()
            } else {
                stdout.trim().to_string()
            }
        )))
    }

    /// Entry point executed inside the short-lived `iscrcpy usb-switch` child process.
    /// Returns process exit code:
    /// - `0`: sent `0x40/0x52`, observed exact `REMOVAL -> ARRIVAL` and 750ms stability
    /// - `20`: device is already in the requested configuration (no-op)
    /// - non-zero: diagnostic failure code
    pub fn execute_usb_switch_subprocess(
        op: &str,
        target_serial: &str,
        expected_qt_cfg: u8,
    ) -> i32 {
        use std::sync::{Condvar, Mutex};
        use windows::Win32::Devices::DeviceAndDriverInstallation::{
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
            CM_Get_Device_Interface_ListW, CM_NOTIFY_ACTION,
            CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL, CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL,
            CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_0,
            CM_NOTIFY_FILTER_0_0, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
        };
        use windows::core::GUID;

        const LIBUSB0_GUID: GUID = GUID::from_u128(0xf9f3ff14_ae21_48a0_8a25_8011a7a931d9);

        let activate = match op {
            "activate" => true,
            "restore" => false,
            "inspect" => {
                match probe_apple_device(target_serial) {
                    Ok(id) => {
                        println!(
                            "serial={} pid=0x{:04x} active_cfg={} expected_qt={} qt_active={}",
                            id.serial,
                            id.product_id,
                            id.active_configuration,
                            id.expected_quicktime_configuration,
                            id.quicktime_active()
                        );
                        return 0;
                    }
                    Err(e) => {
                        eprintln!("inspect failed: {e}");
                        return 26;
                    }
                }
            }
            _ => {
                eprintln!("unknown op: {op}");
                return 22;
            }
        };

        let api = match api() {
            Ok(a) => a,
            Err(e) => {
                eprintln!("{e}");
                return 3;
            }
        };

        let (_dev, handle, id) = match unsafe { refresh_and_find_locked(api, target_serial) } {
            Ok(v) => v,
            Err(e) => {
                eprintln!("{e}");
                return 26;
            }
        };

        if !id.active_configuration_known {
            unsafe {
                let _ = (api.usb_close)(handle);
            }
            eprintln!("GET_CONFIGURATION failed");
            return 4;
        }

        if activate && id.active_configuration == expected_qt_cfg && id.quicktime_endpoints.is_valid() {
            unsafe {
                let _ = (api.usb_close)(handle);
            }
            println!("already_active cfg={}", id.active_configuration);
            return 20;
        }
        if !activate && id.active_configuration != expected_qt_cfg && !id.quicktime_active() {
            unsafe {
                let _ = (api.usb_close)(handle);
            }
            println!("already_normal cfg={}", id.active_configuration);
            return 20;
        }

        let want_serial = normalize_serial(target_serial);
        let pid = id.product_id;

        fn link_matches(link: &str, pid: u16, want_serial_lower: &str) -> bool {
            let up = link.to_ascii_uppercase();
            let prefix = format!(r"\\?\USB#VID_05AC&PID_{:04X}#", pid);
            if !up.starts_with(&prefix) {
                return false;
            }
            let rest = &up[prefix.len()..];
            let Some(hash_pos) = rest.find('#') else {
                return false;
            };
            let ser_part = &rest[..hash_pos];
            normalize_serial(ser_part) == want_serial_lower
        }

        fn interface_present(pid: u16, want_serial_lower: &str) -> bool {
            let mut chars = 0u32;
            let cr = unsafe {
                CM_Get_Device_Interface_List_SizeW(
                    &mut chars,
                    &LIBUSB0_GUID,
                    None,
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                )
            };
            if cr != CR_SUCCESS || chars < 2 {
                return false;
            }
            let mut buf = vec![0u16; chars as usize];
            let cr = unsafe {
                CM_Get_Device_Interface_ListW(
                    &LIBUSB0_GUID,
                    None,
                    &mut buf,
                    CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
                )
            };
            if cr != CR_SUCCESS {
                return false;
            }
            for entry in buf.split(|&c| c == 0) {
                if entry.is_empty() {
                    continue;
                }
                let s = String::from_utf16_lossy(entry);
                if link_matches(&s, pid, want_serial_lower) {
                    return true;
                }
            }
            false
        }

        struct TransitionCtx {
            pid: u16,
            want_serial: String,
            state: Mutex<(bool, bool, u64)>, // (removed, arrived_after_remove, generation)
            cv: Condvar,
        }

        unsafe extern "system" fn on_cm_notify(
            _notify: HCMNOTIFICATION,
            context: *const c_void,
            action: CM_NOTIFY_ACTION,
            event_data: *const CM_NOTIFY_EVENT_DATA,
            _event_data_size: u32,
        ) -> u32 {
            if context.is_null() || event_data.is_null() {
                return 0;
            }
            let ctx = unsafe { &*(context as *const TransitionCtx) };
            let ev = unsafe { &*event_data };
            if ev.FilterType != CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE {
                return 0;
            }
            let sym_ptr = unsafe { std::ptr::addr_of!(ev.u.DeviceInterface.SymbolicLink) as *const u16 };
            let mut len = 0usize;
            while len < 1024 {
                if unsafe { *sym_ptr.add(len) } == 0 {
                    break;
                }
                len += 1;
            }
            let link = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(sym_ptr, len) });
            if !link_matches(&link, ctx.pid, &ctx.want_serial) {
                return 0;
            }
            if let Ok(mut st) = ctx.state.lock() {
                if action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL {
                    st.0 = true;
                    st.1 = false;
                    st.2 += 1;
                    ctx.cv.notify_all();
                } else if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL && st.0 {
                    st.1 = true;
                    st.2 += 1;
                    ctx.cv.notify_all();
                }
            }
            0
        }

        let ctx = Box::new(TransitionCtx {
            pid,
            want_serial: want_serial.clone(),
            state: Mutex::new((false, false, 0)),
            cv: Condvar::new(),
        });

        let filter = CM_NOTIFY_FILTER {
            cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
            Flags: 0,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            Reserved: 0,
            u: CM_NOTIFY_FILTER_0 {
                DeviceInterface: CM_NOTIFY_FILTER_0_0 {
                    ClassGuid: LIBUSB0_GUID,
                },
            },
        };
        let mut notify_handle = HCMNOTIFICATION::default();
        let reg_cr = unsafe {
            CM_Register_Notification(
                &filter,
                Some((&*ctx as *const TransitionCtx) as *const c_void),
                Some(on_cm_notify),
                &mut notify_handle,
            )
        };
        if reg_cr != CR_SUCCESS {
            unsafe {
                let _ = (api.usb_close)(handle);
            }
            eprintln!("CM_Register_Notification failed: {:?}", reg_cr);
            return 31;
        }

        // Send EXACTLY ONE 0x40/0x52 vendor control request. NEVER retry on error!
        let w_index = if activate { 2 } else { 0 };
        let ctrl_rc = unsafe {
            (api.usb_control_msg)(
                handle,
                0x40,
                0x52,
                0,
                w_index,
                std::ptr::null_mut(),
                0,
                1000,
            )
        };
        println!("request_sent op={op} wIndex={w_index} rc={ctrl_rc}");

        // Wait up to 15s for exact PnP REMOVAL -> ARRIVAL -> 750ms stable presence while
        // retaining ownership of the invalidated handle until the PnP transition is quiescent.
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stable_since: Option<Instant> = None;
        let mut stabilized = false;

        while Instant::now() < deadline {
            let (removed, arrived, gen_now) = {
                let mut g = ctx.state.lock().unwrap();
                if !(g.0 && g.1) {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    let wait_for = rem.min(Duration::from_millis(150));
                    let (g2, _) = ctx.cv.wait_timeout(g, wait_for).unwrap();
                    g = g2;
                }
                *g
            };

            if removed && arrived {
                let present = interface_present(pid, &want_serial);
                let cur = *ctx.state.lock().unwrap();
                if !present || !(cur.0 && cur.1) || cur.2 != gen_now {
                    stable_since = None;
                } else {
                    let now = Instant::now();
                    let since = *stable_since.get_or_insert(now);
                    if now.duration_since(since) >= Duration::from_millis(750) {
                        stabilized = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        let (removed, arrived, _) = *ctx.state.lock().unwrap();
        unsafe {
            let _ = CM_Unregister_Notification(notify_handle);
        }
        println!("reenumeration removed={removed} arrived={arrived} stable={stabilized}");

        // CRITICAL BSOD PREVENTION:
        // Do NOT call `usb_close(handle)` after `0x52`! The handle refers to the invalidated
        // PnP node; normal process exit cleans up after PnP is quiescent.
        if stabilized {
            0
        } else if removed {
            32
        } else if ctrl_rc < 0 {
            10
        } else {
            33
        }
    }
}

#[cfg(windows)]
pub use win_handles::{
    LibUsb0InterfaceHandle, execute_usb_switch_subprocess, probe_apple_device,
    run_isolated_config_switch,
};

#[cfg(not(windows))]
pub struct LibUsb0InterfaceHandle;

#[cfg(not(windows))]
pub fn probe_apple_device(_target_serial: &str) -> Result<AppleUsbIdentity> {
    Err(IscrcpyError::Unsupported(crate::t!(
        "QuickTime libusb0 后端目前仅实现于 Windows"
    )))
}

#[cfg(not(windows))]
pub fn run_isolated_config_switch(_activate: bool, _serial: &str, _expected_qt_cfg: u8) -> Result<()> {
    Err(IscrcpyError::Unsupported(crate::t!(
        "QuickTime libusb0 后端目前仅实现于 Windows"
    )))
}

#[cfg(not(windows))]
pub fn execute_usb_switch_subprocess(_op: &str, _target_serial: &str, _expected_qt_cfg: u8) -> i32 {
    22
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_struct_sizes_match_lusb0_abi() {
        // Exact sizes from libusb-win32 1.2.6.0 `lusb0_usb.h` under `#include <pshpack1.h>` on x64
        assert_eq!(std::mem::size_of::<UsbDeviceDescriptor>(), 18);
        assert_eq!(std::mem::size_of::<UsbEndpointDescriptor>(), 9 + 8 + 4);
        assert_eq!(std::mem::size_of::<UsbInterfaceDescriptor>(), 9 + 8 + 8 + 4);
        assert_eq!(std::mem::size_of::<UsbInterface>(), 8 + 4);
        assert_eq!(std::mem::size_of::<UsbConfigDescriptor>(), 9 + 8 + 8 + 4);
        assert_eq!(
            std::mem::size_of::<UsbDevice>(),
            8 + 8 + 512 + 8 + 18 + 8 + 8 + 1 + 1 + 8
        );
        assert_eq!(
            std::mem::size_of::<UsbBus>(),
            8 + 8 + 512 + 8 + 4 + 8
        );
    }

    #[test]
    fn parses_quicktime_raw_config_descriptor() {
        // Synthetic Config 5 with MTP (0x06), USBMux (0xFF/0xFE), QuickTime (0xFF/0x2A, IN=0x86, OUT=0x05)
        let desc: Vec<u8> = vec![
            // Config descriptor (9 bytes): bNumInterfaces=3, bConfigurationValue=5
            9, 0x02, 55, 0, 3, 5, 0, 0xC0, 250,
            // Interface 1: USBMux (0xFF / 0xFE / 0x02), 2 endpoints
            9, 0x04, 1, 0, 2, 0xFF, 0xFE, 0x02, 0,
            7, 0x05, 0x04, 0x02, 0x00, 0x02, 0,
            7, 0x05, 0x85, 0x02, 0x00, 0x02, 0,
            // Interface 2: QuickTime (0xFF / 0x2A / 0x00), 2 endpoints
            9, 0x04, 2, 0, 2, 0xFF, 0x2A, 0x00, 0,
            7, 0x05, 0x05, 0x02, 0x00, 0x02, 0,
            7, 0x05, 0x86, 0x02, 0x00, 0x02, 0,
        ];
        let qt = parse_raw_config_descriptor(&desc, SUBCLASS_QUICKTIME);
        assert_eq!(qt.configuration, 5);
        assert_eq!(qt.interface_number, 2);
        assert_eq!(qt.bulk_in, 0x86);
        assert_eq!(qt.bulk_out, 0x05);
        assert_eq!(qt.bulk_in_packet_size, 512);

        let mux = parse_raw_config_descriptor(&desc, SUBCLASS_USBMUX);
        assert_eq!(mux.configuration, 5);
        assert_eq!(mux.interface_number, 1);
        assert_eq!(mux.bulk_in, 0x85);
        assert_eq!(mux.bulk_out, 0x04);
    }
}
