//! Windows UAC elevation, PowerShell driver script execution, and native prompt dialogs
//! for automatic QuickTime USB (`libusb-win32`) per-device filter provisioning.

use std::path::Path;

use crate::error::{IscrcpyError, Result};

/// Result of running a PowerShell driver install/uninstall script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptExecOutcome {
    /// Script exited with code 0.
    Success,
    /// User declined the Windows UAC elevation prompt (`ERROR_CANCELLED` / 1223).
    UserCancelled,
    /// Script ran and returned a non-zero exit code.
    Failed(i32),
}

/// Quote a single argument according to Windows `CommandLineToArgvW` / `CreateProcess` rules.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"')) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Build the full `powershell.exe` parameter string for executing a `.ps1` file with arguments.
pub fn build_powershell_params(script_path: &Path, extra_args: &[&str]) -> String {
    let script_str = script_path.to_string_lossy();
    let mut parts = vec![
        "-NoProfile".to_string(),
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        quote_windows_arg(&script_str),
    ];
    for a in extra_args {
        parts.push(quote_windows_arg(a));
    }
    parts.join(" ")
}

/// Return `true` if the current process is already running with Administrator privileges.
pub fn is_process_elevated() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::IsUserAnAdmin;
        unsafe { IsUserAnAdmin().as_bool() }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Run a PowerShell driver script, automatically requesting Windows UAC (`runas`) elevation
/// via `ShellExecuteExW` when `require_elevation` is true and the process is not yet elevated.
pub fn run_powershell_script(
    script_path: &Path,
    extra_args: &[&str],
    require_elevation: bool,
) -> Result<ScriptExecOutcome> {
    if !require_elevation || is_process_elevated() {
        let mut cmd = std::process::Command::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script_path.to_string_lossy(),
        ]);
        cmd.args(extra_args);
        let status = cmd
            .status()
            .map_err(|e| {
                IscrcpyError::Io(std::io::Error::other(crate::t!("启动 PowerShell 脚本失败: {}", e)))
            })?;
        return Ok(match status.code() {
            Some(0) => ScriptExecOutcome::Success,
            Some(1223) => ScriptExecOutcome::UserCancelled,
            Some(code) => ScriptExecOutcome::Failed(code),
            None => ScriptExecOutcome::Failed(1),
        });
    }

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
        use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
        use windows::Win32::UI::Shell::{
            SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HRESULT, PCWSTR};

        let to_wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        let verb = to_wide("runas");
        let file = to_wide("powershell.exe");
        let params_str = build_powershell_params(script_path, extra_args);
        let params = to_wide(&params_str);

        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };

        let exec_res = unsafe { ShellExecuteExW(&mut sei) };
        if let Err(err) = exec_res {
            if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                return Ok(ScriptExecOutcome::UserCancelled);
            }
            return Err(IscrcpyError::Io(std::io::Error::other(crate::t!(
                "请求管理员权限（UAC）失败: {}",
                err
            ))));
        }

        if sei.hProcess.is_invalid() {
            return Err(IscrcpyError::Io(std::io::Error::other(crate::t!(
                "管理员安装进程未返回有效句柄"
            ))));
        }

        let mut exit_code: u32 = 1;
        unsafe {
            let _ = WaitForSingleObject(sei.hProcess, INFINITE);
            let _ = GetExitCodeProcess(sei.hProcess, &mut exit_code);
            let _ = CloseHandle(sei.hProcess);
        }

        Ok(match exit_code {
            0 => ScriptExecOutcome::Success,
            1223 => ScriptExecOutcome::UserCancelled,
            code => ScriptExecOutcome::Failed(code as i32),
        })
    }

    #[cfg(not(windows))]
    {
        Err(IscrcpyError::Unsupported(crate::t!(
            "Windows UAC 提权仅支持在 Windows 平台执行"
        )))
    }
}

/// Show a native Windows Yes/No confirmation dialog (`MessageBoxW`) brought to the foreground.
pub fn prompt_yes_no_dialog(title: &str, message: &str) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            IDYES, MB_ICONINFORMATION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
        };
        use windows::core::PCWSTR;

        let w_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let w_msg: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let res = unsafe {
            MessageBoxW(
                None,
                PCWSTR(w_msg.as_ptr()),
                PCWSTR(w_title.as_ptr()),
                MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
            )
        };
        res == IDYES
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message);
        false
    }
}

/// Show a native Windows informational OK dialog.
pub fn show_info_dialog(title: &str, message: &str) {
    show_ok_dialog(title, message, DialogKind::Info);
}

/// Show a native Windows warning OK dialog.
pub fn show_warning_dialog(title: &str, message: &str) {
    show_ok_dialog(title, message, DialogKind::Warning);
}

/// Show a native Windows error OK dialog.
pub fn show_error_dialog(title: &str, message: &str) {
    show_ok_dialog(title, message, DialogKind::Error);
}

#[derive(Clone, Copy)]
enum DialogKind {
    Info,
    Warning,
    Error,
}

fn show_ok_dialog(title: &str, message: &str, kind: DialogKind) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
            MessageBoxW,
        };
        use windows::core::PCWSTR;

        let icon = match kind {
            DialogKind::Info => MB_ICONINFORMATION,
            DialogKind::Warning => MB_ICONWARNING,
            DialogKind::Error => MB_ICONERROR,
        };
        let w_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let w_msg: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(w_msg.as_ptr()),
                PCWSTR(w_title.as_ptr()),
                MB_OK | icon | MB_SETFOREGROUND | MB_TOPMOST,
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (title, message, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::libusb0::FilterDriverStatus;

    #[test]
    fn quotes_windows_arguments_safely() {
        assert_eq!(quote_windows_arg("simple"), "simple");
        assert_eq!(
            quote_windows_arg(r"D:\My Folder\install-usb-filter.ps1"),
            r#""D:\My Folder\install-usb-filter.ps1""#
        );
        assert_eq!(
            quote_windows_arg(r"USB\VID_05AC&PID_12AB\00008130"),
            r"USB\VID_05AC&PID_12AB\00008130"
        );
        assert_eq!(quote_windows_arg(r#"a "b" c\"#), r#""a \"b\" c\\""#);
    }

    #[test]
    fn filter_driver_status_readiness_and_missing_reasons() {
        let mut st = FilterDriverStatus {
            libusb0_dll_present: false,
            libusb0_sys_present: false,
            libusb0_service_present: false,
            apple_parent_instance_id: Some(r"USB\VID_05AC&PID_12AB\00008130".into()),
            apple_parent_present: true,
            apple_parent_service: Some("usbccgp".into()),
            upper_filters: vec![],
            lower_filters: vec!["AppleLowerFilter".into()],
            device_stack: vec![r"\Driver\usbccgp".into(), r"\Driver\AppleLowerFilter".into()],
            filter_attached: false,
            filter_live_in_stack: false,
        };
        assert!(!st.is_ready());
        assert_eq!(st.missing_reasons().len(), 4);

        st.libusb0_dll_present = true;
        st.libusb0_sys_present = true;
        st.libusb0_service_present = true;
        assert!(!st.is_ready());
        assert_eq!(st.missing_reasons().len(), 1);
        assert!(st.missing_reasons()[0].contains("UpperFilter"));

        // Registry attached, but not yet loaded into live kernel device stack (e.g. Apple service veto)
        st.upper_filters = vec!["libusb0".into()];
        st.filter_attached = true;
        assert!(st.is_installed());
        assert!(!st.is_ready());
        assert_eq!(st.missing_reasons().len(), 1);
        assert!(st.missing_reasons()[0].contains("实时驱动栈"));

        // Loaded into live kernel device stack -> fully ready
        st.device_stack.insert(0, r"\Driver\libusb0".into());
        st.filter_live_in_stack = true;
        assert!(st.is_ready());
        assert!(st.missing_reasons().is_empty());
    }
}
