//! `iscrcpy` — scrcpy-like CLI for zero-app pure-USB iOS real-time screen mirroring and control.

use std::io::{IsTerminal, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use iscrcpy_core::control::CoreDeviceController;
use iscrcpy_core::device::{DeviceInfo, connect_usb_tunnel, list_devices};
use iscrcpy_core::usb::driver::{
    ScriptExecOutcome, prompt_yes_no_dialog, run_powershell_script, show_error_dialog,
    show_warning_dialog,
};
use iscrcpy_core::usb::libusb0::{
    FilterDriverStatus, execute_usb_switch_subprocess, inspect_filter_driver_status,
    probe_apple_device, serials_equal,
};
use iscrcpy_core::video::VideoBackendKind;
use iscrcpy_core::video::airplay::select_lan_ipv4;
use iscrcpy_core::video::screenshot::capture_single_png;
use iscrcpy_core::{Session, SessionConfig};
use iscrcpy_render::WindowConfig;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum VideoModeArg {
    /// 自动选择最佳纯 USB 后端：iOS 27+ 走 CoreDevice，iOS 17-26 走 QuickTime 纯 USB（60 FPS，零 AirPlay）
    Auto,
    /// QuickTime 纯 USB 投屏（0xFF/0x2A，Valeria=true，100% 画面一致、零 AirPlay、免装 iOS App）
    Quicktime,
    /// 原生 iOS 27.0+ CoreDevice DisplayStream（纯 USB HEVC RTP）
    Coredevice,
    /// 可选局域网 AirPlay 镜像（仅手动指定时启用）
    Airplay,
    /// 可选 ReplayKit 纯 USB 扩展流
    UsbAgent,
    /// 纯 USB DVT 截屏兜底（~4 FPS）
    Screenshot,
}

impl From<VideoModeArg> for VideoBackendKind {
    fn from(v: VideoModeArg) -> Self {
        match v {
            VideoModeArg::Auto => VideoBackendKind::Auto,
            VideoModeArg::Quicktime => VideoBackendKind::QuickTime,
            VideoModeArg::Coredevice => VideoBackendKind::CoreDevice,
            VideoModeArg::Airplay => VideoBackendKind::AirPlay,
            VideoModeArg::UsbAgent => VideoBackendKind::UsbAgent,
            VideoModeArg::Screenshot => VideoBackendKind::Screenshot,
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "iscrcpy",
    version,
    about = "iScrcpy (iOS Screen Copy) — Windows 原生高速 iOS 纯 USB 投屏与反控工具（零 iOS App / 零 AirPlay / 60 FPS）"
)]
struct Cli {
    /// 指定目标设备 UDID（默认自动选择首台 USB 连接的 iOS 设备）
    #[arg(short = 's', long, global = true)]
    udid: Option<String>,

    /// 视频后端：auto(默认纯USB) | quicktime(纯USB 60fps) | coredevice(iOS 27+) | airplay | usb-agent | screenshot
    #[arg(long, value_enum, default_value_t = VideoModeArg::Auto, global = true)]
    video: VideoModeArg,

    /// 只读投屏，不启用 USB HID 反控
    #[arg(long, global = true)]
    no_control: bool,

    /// QuickTime 模式下同时采集 USB PCM 音频（默认关闭，保留 iPad/iPhone 扬声器发声）
    #[arg(long, global = true)]
    qt_audio: bool,

    /// AirPlay 模式下自动通过 USB HID 拉起控制中心并点击屏幕镜像连接
    #[arg(long, global = true)]
    auto_mirror: bool,

    /// 关闭 AirPlay 模式下启动时自动拉起控制中心连接屏幕镜像
    #[arg(long, global = true)]
    no_auto_mirror: bool,

    /// AirPlay 广播名称（仅 `--video airplay` 时生效）
    #[arg(long, default_value = "iScrcpy", global = true)]
    airplay_name: String,

    /// AirPlay 控制端口（仅 `--video airplay` 时生效）
    #[arg(long, default_value_t = 7000, global = true)]
    port: u16,

    /// 手动指定 AirPlay 广播的局域网 IPv4（仅 `--video airplay` 时生效）
    #[arg(long, global = true)]
    airplay_ip: Option<Ipv4Addr>,

    /// 最大协商帧率
    #[arg(long, default_value_t = 60, global = true)]
    max_fps: u64,

    /// 将收到的原始 H.264/HEVC Annex-B 码流同步录屏保存到指定路径
    #[arg(short = 'r', long, global = true)]
    record: Option<PathBuf>,

    /// 窗口置顶
    #[arg(long, global = true)]
    always_on_top: bool,

    /// 禁用启动时缺少纯 USB 滤镜驱动的自动安装提示弹窗（适合无人值守脚本）
    #[arg(long, global = true)]
    no_driver_prompt: bool,

    /// 检测到缺少纯 USB 滤镜驱动时直接发起管理员 UAC 自动安装（跳过确认弹窗）
    #[arg(long, global = true)]
    auto_install_driver: bool,

    #[command(subcommand)]
    cmd: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 列出所有已连接的 iOS 设备
    Devices {
        #[arg(long)]
        json: bool,
    },
    /// 查看当前 USB 设备信息、显示参数与 QuickTime 纯 USB 滤镜驱动状态
    Info,
    /// 检查、安装或卸载 QuickTime 纯 USB 所需的逐设备 libusb-win32 滤镜驱动
    Driver {
        #[command(subcommand)]
        action: DriverAction,
    },
    /// 通过 USB HID 直接向 iOS 设备发送单条控制命令（适合脚本自动化）
    Control {
        #[command(subcommand)]
        action: ControlAction,
    },
    /// 实机自动化测试：验证纯 USB 60 FPS 视频流 + USB 触控反控共存
    Bench {
        /// 连续滚动测速时长（秒）
        #[arg(long, default_value_t = 5)]
        duration: u64,
        /// 等待视频首帧超时（秒）
        #[arg(long, default_value_t = 15)]
        wait_secs: u64,
        /// 保存首帧解码 PNG 截图以供视觉验收
        #[arg(long)]
        save_frame: Option<PathBuf>,
    },
    /// 打印 Windows 防火墙放行命令（仅 `--video airplay` 模式需要）
    FirewallHelp,
    /// 内部专用：在短生命周期隔离子进程中执行安全的 USB 0x40/0x52 配置切换
    #[command(hide = true, name = "usb-switch")]
    UsbSwitch {
        op: String,
        serial: String,
        expected_qt_cfg: u8,
    },
}

#[derive(Subcommand, Debug)]
enum DriverAction {
    /// 只读检查 libusb-win32 系统文件与逐设备 UpperFilter 挂载状态
    Status,
    /// 调用管理员提权安装逐设备 libusb-win32 滤镜（不替换 Apple 官方驱动）
    Install,
    /// 完整卸载逐设备 libusb-win32 滤镜并恢复原厂驱动栈
    Uninstall,
}

#[derive(Subcommand, Debug)]
enum ControlAction {
    /// 归一化点击 (0.0..=1.0)
    Tap { x: f32, y: f32 },
    /// 归一化拖拽 (0.0..=1.0)
    Drag {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        #[arg(long, default_value_t = 12)]
        steps: u32,
        #[arg(long, default_value_t = 12)]
        delay_ms: u64,
    },
    /// 输入文本（支持中文/Unicode，通过 Pasteboard + Cmd+V 瞬时注入）
    Text { text: String },
    /// 返回主屏幕
    Home,
    /// 旋转屏幕 90°
    Rotate {
        #[arg(long)]
        ccw: bool,
    },
    /// 保存单张原生 PNG 截图
    Screenshot { out: PathBuf },
}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("iscrcpy_core=info,iscrcpy_render=info,iscrcpy=info,warn"),
    )
    .init();

    let cli = Cli::parse();

    // Handle isolated USB configuration switch BEFORE spinning up Tokio runtime!
    if let Some(Commands::UsbSwitch {
        op,
        serial,
        expected_qt_cfg,
    }) = &cli.cmd
    {
        let code = execute_usb_switch_subprocess(op, serial, *expected_qt_cfg);
        std::process::exit(code);
    }

    if let Some(Commands::Driver { action }) = &cli.cmd {
        let code = cmd_driver(cli.udid.as_deref(), action);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");

    let exit_code = match &cli.cmd {
        Some(Commands::Devices { json }) => rt.block_on(cmd_devices(*json)),
        Some(Commands::Info) => rt.block_on(cmd_info(cli.udid.as_deref())),
        Some(Commands::Control { action }) => {
            rt.block_on(cmd_control(cli.udid.as_deref(), action))
        }
        Some(Commands::Bench {
            duration,
            wait_secs,
            save_frame,
        }) => {
            if let Err(code) = ensure_quicktime_driver_ready(&rt, &cli, false) {
                code
            } else {
                rt.block_on(cmd_bench(&cli, *duration, *wait_secs, save_frame.clone()))
            }
        }
        Some(Commands::FirewallHelp) => cmd_firewall_help(),
        Some(Commands::UsbSwitch { .. }) | Some(Commands::Driver { .. }) => unreachable!(),
        None => cmd_run_gui(&rt, &cli),
    };

    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

fn locate_script(name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(6) {
            let p = ancestor.join("scripts").join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let cwd = PathBuf::from("scripts").join(name);
    if cwd.is_file() {
        return Some(cwd);
    }
    let workspace_fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("scripts")
        .join(name);
    if workspace_fallback.is_file() {
        return Some(workspace_fallback);
    }
    None
}

fn read_log_tail(path: &std::path::Path, max_lines: usize) -> String {
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn prompts_enabled(cli: &Cli) -> bool {
    if cli.no_driver_prompt {
        return false;
    }
    std::env::var("ISCRCPY_NO_DRIVER_PROMPT")
        .ok()
        .as_deref()
        != Some("1")
}

/// Automatically check whether QuickTime pure-USB (`libusb-win32` per-device upper filter) is
/// installed and attached for the connected iOS device before starting a session. If missing,
/// prompt the user (native Windows dialog in GUI mode or `[Y/n]` in terminal mode), trigger
/// elevated installation via UAC, verify live binding, and seamlessly continue startup.
fn ensure_quicktime_driver_ready(
    rt: &tokio::runtime::Runtime,
    cli: &Cli,
    allow_gui_dialogs: bool,
) -> std::result::Result<(), i32> {
    if !matches!(cli.video, VideoModeArg::Auto | VideoModeArg::Quicktime) {
        return Ok(());
    }

    let prompts_ok = prompts_enabled(cli);
    let gui_dialogs = allow_gui_dialogs && prompts_ok;

    let devices = rt.block_on(list_devices()).unwrap_or_default();
    let target_dev = if let Some(want) = cli.udid.as_deref() {
        devices
            .iter()
            .find(|d| serials_equal(&d.udid, want) && d.connection_type.eq_ignore_ascii_case("USB"))
            .or_else(|| devices.iter().find(|d| serials_equal(&d.udid, want)))
            .cloned()
    } else {
        devices
            .iter()
            .find(|d| d.connection_type.eq_ignore_ascii_case("USB"))
            .or_else(|| devices.first())
            .cloned()
    };

    if let Some(dev) = target_dev {
        let ios_major: u32 = dev
            .product_version
            .split('.')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if matches!(cli.video, VideoModeArg::Auto) && ios_major >= 27 {
            // iOS 27+ supports native CoreDevice DisplayStream without libusb0 filter
            return Ok(());
        }

        let st = inspect_filter_driver_status(Some(&dev.udid));
        if st.is_ready() {
            return Ok(());
        }

        return handle_missing_driver(rt, cli, Some(&dev), &st, gui_dialogs, prompts_ok);
    }

    // No device returned by usbmuxd yet: check Registry/PnP status.
    // If filter is already ready, continue to Session::start (which self-heals stale QuickTime Config 5).
    let st = inspect_filter_driver_status(cli.udid.as_deref());
    if st.is_ready() {
        return Ok(());
    }

    if st.apple_parent_present && st.apple_parent_instance_id.is_some() {
        return handle_missing_driver(rt, cli, None, &st, gui_dialogs, prompts_ok);
    }

    let msg = "未检测到通过 USB 连接的 iPhone / iPad，且当前系统尚未安装 QuickTime 纯 USB 滤镜驱动。\n\n\
               请先使用数据线连接设备并解锁（如弹出「信任此电脑」请点击信任），然后重新启动 iscrcpy.exe，\
               程序会自动检测并引导一键安装驱动。";
    eprintln!("⚠️ {msg}");
    if gui_dialogs {
        show_warning_dialog("iScrcpy — 请先连接 iOS 设备", msg);
    }
    Err(1)
}

fn handle_missing_driver(
    rt: &tokio::runtime::Runtime,
    cli: &Cli,
    dev: Option<&DeviceInfo>,
    st: &FilterDriverStatus,
    gui_dialogs: bool,
    prompts_ok: bool,
) -> std::result::Result<(), i32> {
    let device_desc = if let Some(d) = dev {
        format!("{} ({}, iOS {})", d.name, d.product_type, d.product_version)
    } else {
        st.apple_parent_instance_id
            .as_deref()
            .unwrap_or("已连接的 Apple USB 设备")
            .to_string()
    };

    let reasons = st.missing_reasons();
    let bullets = reasons
        .iter()
        .map(|r| format!("• {r}"))
        .collect::<Vec<_>>()
        .join("\n");

    eprintln!("⚠️ 检测到设备 [{device_desc}] 尚未就绪 QuickTime 纯 USB 滤镜驱动：");
    for r in &reasons {
        eprintln!("   - {r}");
    }

    let only_needs_reactivation = st.is_installed() && st.apple_parent_present && !st.filter_live_in_stack;

    let accepted = if cli.auto_install_driver {
        println!("已启用 --auto-install-driver，正在自动启动管理员安装/激活...");
        true
    } else if !prompts_ok {
        eprintln!("提示：请运行 `iscrcpy driver install` 完成驱动安装与激活（或去掉 --no-driver-prompt）。");
        return Err(1);
    } else if gui_dialogs {
        let (title, prompt) = if only_needs_reactivation {
            (
                "iScrcpy — 需要刷新激活纯 USB 投屏驱动",
                format!(
                    "检测到设备 [{device_desc}] 已写入 libusb-win32 逐设备滤镜，\
                     但尚未载入当前 USB 实时驱动栈（通常因为 Apple 服务占用导致此前未完成刷新）。\n\n\
                     点击「是」将以管理员权限短暂暂停 Apple Mobile Device Service、刷新该 USB 节点使滤镜立即生效，\
                     随后自动恢复服务并直接继续启动投屏窗口（无需拔插、无需重新打开程序）。\n\n\
                     是否立即激活并继续启动？"
                ),
            )
        } else {
            (
                "iScrcpy — 需要安装纯 USB 投屏驱动",
                format!(
                    "检测到当前设备尚未安装 QuickTime 纯 USB 滤镜驱动：\n\
                     设备：{device_desc}\n\n\
                     缺失项：\n{bullets}\n\n\
                     说明：安装程序仅向当前 Apple USB 设备挂载逐设备 libusb-win32 滤镜，\
                     不替换 Apple 官方驱动，可随时通过 `iscrcpy driver uninstall` 完整卸载。\n\
                     安装完成后将自动生效并直接继续启动纯 USB 60 FPS 投屏与反控窗口（无需退出重开）。\n\n\
                     是否立即以管理员权限自动安装驱动并继续启动？"
                ),
            )
        };
        prompt_yes_no_dialog(title, &prompt)
    } else if std::io::stdin().is_terminal() {
        print!("是否立即以管理员权限自动安装/激活逐设备 USB 滤镜驱动并继续？[Y/n]: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_ok() {
            let trimmed = line.trim();
            trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("y")
                || trimmed.eq_ignore_ascii_case("yes")
        } else {
            false
        }
    } else {
        eprintln!("当前处于非交互终端，未自动弹窗。请运行 `iscrcpy driver install` 完成安装，或添加 `--auto-install-driver`。");
        return Err(1);
    };

    if !accepted {
        eprintln!("已取消自动安装。如需稍后手动安装，请运行：iscrcpy driver install");
        return Err(1);
    }

    let Some(script) = locate_script("install-usb-filter.ps1") else {
        let err_msg = "未找到驱动安装脚本 scripts\\install-usb-filter.ps1，请确认 drivers 与 scripts 目录完整。";
        eprintln!("❌ {err_msg}");
        if gui_dialogs {
            show_error_dialog("iScrcpy — 缺少驱动安装脚本", err_msg);
        }
        return Err(1);
    };

    let log_path = std::env::temp_dir().join(format!(
        "iscrcpy-driver-install-{}.log",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&log_path);
    let log_path_str = log_path.to_string_lossy().into_owned();

    let mut owned_args: Vec<String> = Vec::new();
    if st.apple_parent_present {
        if let Some(inst) = &st.apple_parent_instance_id {
            owned_args.push("-InstanceId".into());
            owned_args.push(inst.clone());
        }
    } else if let Some(d) = dev {
        owned_args.push("-Serial".into());
        owned_args.push(d.udid.clone());
    } else if let Some(u) = &cli.udid {
        owned_args.push("-Serial".into());
        owned_args.push(u.clone());
    }
    owned_args.push("-LogPath".into());
    owned_args.push(log_path_str);

    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    println!("正在请求管理员权限（UAC）安装逐设备 USB 滤镜驱动，请在系统弹窗中点击「是」...");

    let outcome = match run_powershell_script(&script, &arg_refs, true) {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("启动驱动安装程序失败：{e}");
            eprintln!("❌ {msg}");
            if gui_dialogs {
                show_error_dialog("iScrcpy — 驱动安装失败", &msg);
            }
            return Err(1);
        }
    };

    match outcome {
        ScriptExecOutcome::UserCancelled => {
            let _ = std::fs::remove_file(&log_path);
            let msg = "已取消管理员权限（UAC）授权，纯 USB 滤镜驱动尚未安装。\n\n\
                       下次启动 iscrcpy.exe 时可再次自动安装，或在命令行执行：iscrcpy driver install";
            eprintln!("⚠️ {msg}");
            if gui_dialogs {
                show_warning_dialog("iScrcpy — 已取消驱动安装", msg);
            }
            return Err(1);
        }
        ScriptExecOutcome::Failed(code) => {
            let tail = read_log_tail(&log_path, 12);
            let _ = std::fs::remove_file(&log_path);
            let msg = if tail.is_empty() {
                format!("逐设备 USB 滤镜驱动安装失败（退出码 {code}）。请确认设备已通过 USB 连接并解锁后重试。")
            } else {
                format!("逐设备 USB 滤镜驱动安装失败（退出码 {code}）：\n\n{tail}")
            };
            eprintln!("❌ {msg}");
            if gui_dialogs {
                show_error_dialog("iScrcpy — 驱动安装失败", &msg);
            }
            return Err(1);
        }
        ScriptExecOutcome::Success => {
            let _ = std::fs::remove_file(&log_path);
            println!("✅ 驱动安装完成，正在等待 USB 设备重新枚举并验证滤镜生效...");
        }
    }

    let target_serial = dev.map(|d| d.udid.as_str()).or(cli.udid.as_deref());
    let wait_deadline = Instant::now() + Duration::from_secs(20);
    let mut stack_ready = false;
    let mut usbmux_ready = false;
    while Instant::now() < wait_deadline {
        let after = inspect_filter_driver_status(target_serial);
        if after.is_ready() {
            stack_ready = true;
            let devs = rt.block_on(list_devices()).unwrap_or_default();
            let mux_ok = if let Some(ser) = target_serial {
                devs.iter()
                    .any(|x| serials_equal(&x.udid, ser) && x.connection_type.eq_ignore_ascii_case("USB"))
            } else {
                devs.iter()
                    .any(|x| x.connection_type.eq_ignore_ascii_case("USB"))
            };
            if mux_ok {
                usbmux_ready = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }

    // Verify live `libusb0` binding sees the device (retry up to 8s after USB node restart)
    let serial_for_probe = target_serial.unwrap_or("").to_string();
    let mut live_ok = false;
    if stack_ready {
        for _ in 0..16 {
            let ser = serial_for_probe.clone();
            if rt
                .block_on(tokio::task::spawn_blocking(move || probe_apple_device(&ser)))
                .ok()
                .and_then(|r| r.ok())
                .is_some()
            {
                live_ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    if live_ok {
        if !usbmux_ready {
            // Give Apple Mobile Device Service a couple more seconds to finish re-attaching
            let mux_deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < mux_deadline {
                let devs = rt.block_on(list_devices()).unwrap_or_default();
                let found = if let Some(ser) = target_serial {
                    devs.iter().any(|x| serials_equal(&x.udid, ser))
                } else {
                    !devs.is_empty()
                };
                if found {
                    break;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        }
        println!("✅ 纯 USB 60 FPS 滤镜驱动已实时生效，直接继续启动投屏与反控窗口...");
        return Ok(());
    }

    if gui_dialogs {
        loop {
            let retry = prompt_yes_no_dialog(
                "iScrcpy — 请重新插拔数据线以继续启动",
                "逐设备 USB 滤镜驱动已写入，但其它程序占用了该 USB 接口导致未能自动完成节点重载。\n\n\
                 请拔下并重新插上 iPad / iPhone 数据线（保持设备亮屏解锁），插回后点击「是(Y)」直接继续启动；\n\
                 点击「否(N)」取消启动。",
            );
            if !retry {
                return Err(1);
            }
            let replug_deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < replug_deadline {
                let after = inspect_filter_driver_status(target_serial);
                let ser = serial_for_probe.clone();
                let probed = after.is_ready()
                    && rt
                        .block_on(tokio::task::spawn_blocking(move || probe_apple_device(&ser)))
                        .ok()
                        .and_then(|r| r.ok())
                        .is_some();
                if probed {
                    let devs = rt.block_on(list_devices()).unwrap_or_default();
                    if !devs.is_empty() {
                        println!("✅ 重新插拔后滤镜已生效，直接继续启动纯 USB 60 FPS 投屏...");
                        return Ok(());
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }

    let msg = "驱动已写入注册表，但当前 USB 会话尚未完成滤镜加载。请重新拔插一次设备数据线后再次启动 iscrcpy.exe。";
    eprintln!("⚠️ {msg}");
    Err(1)
}

fn cmd_driver(udid: Option<&str>, action: &DriverAction) -> i32 {
    match action {
        DriverAction::Status => {
            let st = inspect_filter_driver_status(udid);
            println!(
                "libusb0.dll (System32)        : {}",
                if st.libusb0_dll_present { "✅ 已安装" } else { "❌ 缺失" }
            );
            println!(
                "libusb0.sys (System32\\drivers): {}",
                if st.libusb0_sys_present { "✅ 已安装" } else { "❌ 缺失" }
            );
            println!(
                "libusb0 内核服务 (Services)   : {}",
                if st.libusb0_service_present { "✅ 已注册" } else { "❌ 缺失" }
            );
            println!(
                "Apple 复合父设备 InstanceId   : {} ({})",
                st.apple_parent_instance_id
                    .as_deref()
                    .unwrap_or("<未检测到>"),
                if st.apple_parent_present { "在线" } else { "未连接/离线" }
            );
            println!(
                "父设备驱动服务                : {}",
                st.apple_parent_service.as_deref().unwrap_or("<未知>")
            );
            println!(
                "UpperFilters                  : {}",
                if st.upper_filters.is_empty() {
                    "<空>".into()
                } else {
                    st.upper_filters.join(", ")
                }
            );
            println!(
                "LowerFilters                  : {}",
                if st.lower_filters.is_empty() {
                    "<空>".into()
                } else {
                    st.lower_filters.join(", ")
                }
            );
            println!(
                "实时驱动栈 (Device_Stack)     : {} ({})",
                if st.device_stack.is_empty() {
                    "<未在线/未获取>".into()
                } else {
                    st.device_stack.join(" -> ")
                },
                if st.filter_live_in_stack {
                    "✅ libusb0 已载入"
                } else if st.apple_parent_present {
                    "❌ libusb0 未载入（需刷新设备节点）"
                } else {
                    "设备未在线"
                }
            );
            let ready = st.is_ready();
            println!(
                "QuickTime 纯 USB 投屏状态     : {}",
                if ready {
                    "✅ 就绪（免 AirPlay，60 FPS 纯 USB 投屏与反控可用）"
                } else {
                    "⚠️ 未就绪（直接启动 iscrcpy.exe 可自动提示安装，或运行 `iscrcpy driver install`）"
                }
            );
            if ready { 0 } else { 1 }
        }
        DriverAction::Install | DriverAction::Uninstall => {
            let script_name = match action {
                DriverAction::Install => "install-usb-filter.ps1",
                DriverAction::Uninstall => "uninstall-usb-filter.ps1",
                DriverAction::Status => unreachable!(),
            };
            let Some(script) = locate_script(script_name) else {
                eprintln!("未找到脚本 scripts/{script_name}");
                return 1;
            };
            let log_path = std::env::temp_dir().join(format!(
                "iscrcpy-driver-cmd-{}.log",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&log_path);
            let mut owned_args: Vec<String> = Vec::new();
            if let Some(u) = udid {
                owned_args.push("-Serial".into());
                owned_args.push(u.to_string());
            }
            if matches!(action, DriverAction::Install) {
                owned_args.push("-LogPath".into());
                owned_args.push(log_path.to_string_lossy().into_owned());
            }
            let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
            match run_powershell_script(&script, &arg_refs, true) {
                Ok(ScriptExecOutcome::Success) => {
                    let _ = std::fs::remove_file(&log_path);
                    println!();
                    let _ = cmd_driver(udid, &DriverAction::Status);
                    0
                }
                Ok(ScriptExecOutcome::UserCancelled) => {
                    let _ = std::fs::remove_file(&log_path);
                    eprintln!("已取消管理员权限（UAC）授权。");
                    1223
                }
                Ok(ScriptExecOutcome::Failed(code)) => {
                    let tail = read_log_tail(&log_path, 12);
                    let _ = std::fs::remove_file(&log_path);
                    if !tail.is_empty() {
                        eprintln!("{tail}");
                    }
                    eprintln!("驱动操作脚本执行失败（退出码 {code}）");
                    code
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&log_path);
                    eprintln!("启动 PowerShell 脚本失败: {e}");
                    1
                }
            }
        }
    }
}

async fn cmd_devices(json: bool) -> i32 {
    match list_devices().await {
        Ok(devs) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&devs).unwrap_or_default());
            } else if devs.is_empty() {
                println!("未检测到已连接的 iOS 设备。");
            } else {
                for d in devs {
                    println!(
                        "{} | {} | {} (iOS {}) | {} | dev_mode={:?} ddi={:?}",
                        d.udid,
                        d.name,
                        d.product_type,
                        d.product_version,
                        d.connection_type,
                        d.developer_mode_enabled,
                        d.ddi_mounted
                    );
                }
            }
            0
        }
        Err(e) => {
            eprintln!("错误: {e}");
            1
        }
    }
}

async fn cmd_info(udid: Option<&str>) -> i32 {
    match connect_usb_tunnel(udid, true).await {
        Ok(mut tunnel) => {
            let metrics = tunnel.query_display_metrics().await.unwrap_or_default();
            let lan_ip = select_lan_ipv4();
            let cd_display = iscrcpy_core::video::coredevice::probe_supported(&mut tunnel).await;
            let has_hid = tunnel.has_service("com.apple.coredevice.hid.universalhidservice");
            let has_pb = tunnel.has_service("com.apple.coredevice.pasteboardservice");
            let has_ori = tunnel.has_service("com.apple.coredevice.devicecontrol");
            let drv = inspect_filter_driver_status(Some(&tunnel.info.udid));
            let qt_ready = drv.is_ready();

            println!("设备名称       : {} ({})", tunnel.info.name, tunnel.info.product_type);
            println!("UDID           : {}", tunnel.info.udid);
            println!("系统版本       : iOS {} ({})", tunnel.info.product_version, tunnel.info.build_version);
            println!(
                "屏幕参数       : {}x{} (原生 {}x{}, {}Hz, 方向={})",
                metrics.width,
                metrics.height,
                metrics.native_width,
                metrics.native_height,
                metrics.refresh_rate,
                metrics.orientation
            );
            println!("USB HID 控制   : {}", if has_hid { "✅ 可用 (免App/免签名)" } else { "❌ 未就绪" });
            println!("双向剪贴板     : {}", if has_pb { "✅ 可用" } else { "❌ 未就绪" });
            println!("硬件旋转控制   : {}", if has_ori { "✅ 可用" } else { "❌ 未就绪" });
            println!(
                "QuickTime 滤镜 : {}",
                if qt_ready {
                    "✅ 已安装（纯 USB 60 FPS，零 AirPlay）"
                } else {
                    "⚠️ 未安装（运行 `iscrcpy driver install` 一次性开启纯 USB 60 FPS）"
                }
            );
            println!(
                "默认视频通道   : {}",
                if cd_display {
                    "CoreDevice DisplayStream (纯 USB HEVC 60 FPS)"
                } else {
                    "QuickTime 纯 USB (0xFF/0x2A, Valeria=true, 60 FPS, 零 AirPlay)"
                }
            );
            println!("备用 LAN IP    : {:?}", lan_ip);
            0
        }
        Err(e) => {
            eprintln!("错误: {e}");
            1
        }
    }
}

async fn cmd_control(udid: Option<&str>, action: &ControlAction) -> i32 {
    let mut tunnel = match connect_usb_tunnel(udid, true).await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("连接设备失败: {e}");
            return 1;
        }
    };

    if let ControlAction::Screenshot { out } = action {
        match capture_single_png(&mut tunnel).await {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(out, &bytes) {
                    eprintln!("写入截图失败: {e}");
                    return 1;
                }
                println!("已保存截图 {} ({} 字节)", out.display(), bytes.len());
                return 0;
            }
            Err(e) => {
                eprintln!("截屏失败: {e}");
                return 1;
            }
        }
    }

    let metrics = tunnel.query_display_metrics().await.unwrap_or_default();
    let orient = iscrcpy_core::control::DeviceOrientation::from_wire(&metrics.orientation);
    let mut ctrl = match CoreDeviceController::connect(&mut tunnel, orient).await {
        Ok(c) => c.with_display_metrics(&metrics),
        Err(e) => {
            eprintln!("连接 USB HID 控制器失败: {e}");
            return 1;
        }
    };

    let cmd = match action {
        ControlAction::Tap { x, y } => iscrcpy_core::control::ControlCommand::Tap {
            point: iscrcpy_core::control::NormPoint::new(*x, *y),
        },
        ControlAction::Drag {
            x1,
            y1,
            x2,
            y2,
            steps,
            delay_ms,
        } => iscrcpy_core::control::ControlCommand::Drag {
            from: iscrcpy_core::control::NormPoint::new(*x1, *y1),
            to: iscrcpy_core::control::NormPoint::new(*x2, *y2),
            steps: *steps,
            step_delay_ms: *delay_ms,
        },
        ControlAction::Text { text } => iscrcpy_core::control::ControlCommand::InputText {
            text: text.clone(),
        },
        ControlAction::Home => iscrcpy_core::control::ControlCommand::Home,
        ControlAction::Rotate { ccw } => iscrcpy_core::control::ControlCommand::Rotate {
            clockwise: !*ccw,
        },
        ControlAction::Screenshot { .. } => unreachable!(),
    };

    let res = ctrl.execute(cmd).await;
    ctrl.shutdown().await;
    match res {
        Ok(()) => {
            println!("控制指令执行成功");
            0
        }
        Err(e) => {
            eprintln!("控制指令执行失败: {e}");
            1
        }
    }
}

async fn cmd_bench(
    cli: &Cli,
    duration_secs: u64,
    wait_secs: u64,
    save_frame: Option<PathBuf>,
) -> i32 {
    let auto_mirror = !cli.no_auto_mirror;
    let cfg = SessionConfig {
        udid: cli.udid.clone(),
        video_backend: cli.video.into(),
        enable_control: !cli.no_control,
        auto_mount_ddi: true,
        quicktime_audio: cli.qt_audio,
        auto_mirror,
        enable_usb_preview: false,
        airplay_name: cli.airplay_name.clone(),
        airplay_port: cli.port,
        airplay_ip: cli.airplay_ip,
        max_fps: cli.max_fps,
        record_path: cli.record.clone(),
        ..SessionConfig::default()
    };

    println!("正在连接设备并启动纯 USB 实机基准测试...");
    let session = match Session::start(cfg).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("启动会话失败: {e}");
            return 1;
        }
    };

    println!(
        "设备: {} ({}, iOS {}) | 视频后端: {:?} | USB HID 控制: {}",
        session.device.name,
        session.device.product_type,
        session.device.product_version,
        session.selected_video,
        if session.control.is_some() { "已连接" } else { "未启用" }
    );

    let wait_start = Instant::now();
    let mut got_first = false;
    while wait_start.elapsed() < Duration::from_secs(wait_secs) {
        if session.mailbox.stats().decoded_frames > 0 {
            got_first = true;
            break;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("\n收到 Ctrl+C，正在优雅退出并恢复 USB 配置...");
                session.stop().await;
                return 130;
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }

    if !got_first {
        eprintln!(
            "等待首帧超时 ({wait_secs}s)。请确认设备已解锁亮屏；若尚未安装 USB 滤镜驱动，请运行 `iscrcpy driver install`。"
        );
        session.stop().await;
        return 2;
    }

    if let Some(path) = &save_frame {
        if let Some(frame) = session.mailbox.latest() {
            match frame.save_png(path) {
                Ok(()) => println!(
                    "已保存解码首帧 PNG: {} ({}x{}, {:?})",
                    path.display(),
                    frame.width,
                    frame.height,
                    frame.format
                ),
                Err(e) => eprintln!("保存首帧 PNG 失败: {e}"),
            }
        }
    }

    println!("首帧已解码！开始 {duration_secs}s 连续 USB 触控滚动 + 帧率/解码压测...");
    let stats_start = session.mailbox.stats();
    let t0 = Instant::now();
    let mut step_idx = 0u32;
    while t0.elapsed() < Duration::from_secs(duration_secs) {
        if let Some(ctrl) = &session.control {
            if step_idx % 2 == 0 {
                let _ = ctrl.drag(0.68, 0.72, 0.68, 0.28, 12, 16);
            } else {
                let _ = ctrl.drag(0.68, 0.28, 0.68, 0.72, 12, 16);
            }
            step_idx += 1;
        }
        tokio::time::sleep(Duration::from_millis(320)).await;
    }

    let dt = t0.elapsed().as_secs_f64();
    let stats_end = session.mailbox.stats();
    let d_enc = stats_end.encoded_frames.saturating_sub(stats_start.encoded_frames);
    let d_dec = stats_end.decoded_frames.saturating_sub(stats_start.decoded_frames);
    let d_bytes = stats_end.bytes_received.saturating_sub(stats_start.bytes_received);
    let avg_fps = d_dec as f64 / dt;
    let mbps = (d_bytes as f64 * 8.0) / (dt * 1_000_000.0);

    println!("\n=== 实机验收结果 ===");
    println!("视频后端    : {}", session.mailbox.backend_name());
    println!("解码分辨率  : {}x{}", stats_end.width, stats_end.height);
    println!("测试时长    : {:.2}s", dt);
    println!("编码帧数    : {} ({:.1} FPS)", d_enc, d_enc as f64 / dt);
    println!("硬解输出帧  : {} ({:.1} FPS)", d_dec, avg_fps);
    println!("平均码率    : {:.2} Mbps", mbps);
    println!("USB 控制测试: 发送 {} 次连续滑动", step_idx);
    println!(
        "25 FPS 达标 : {}",
        if avg_fps >= 25.0 { "✅ PASS" } else { "⚠️ BELOW 25 FPS" }
    );

    session.stop().await;
    if avg_fps >= 25.0 { 0 } else { 3 }
}

fn cmd_firewall_help() -> i32 {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "iscrcpy.exe".into());
    println!("提示：默认 QuickTime 纯 USB 模式完全无需防火墙放行。仅在使用 `--video airplay` 时执行：");
    println!(
        "New-NetFirewallRule -DisplayName \"iScrcpy AirPlay\" -Direction Inbound -Action Allow -Program \"{exe}\" -Profile Any"
    );
    0
}

fn cmd_run_gui(rt: &tokio::runtime::Runtime, cli: &Cli) -> i32 {
    if let Err(code) = ensure_quicktime_driver_ready(rt, cli, true) {
        return code;
    }

    let auto_mirror = !cli.no_auto_mirror;
    let cfg = SessionConfig {
        udid: cli.udid.clone(),
        video_backend: cli.video.into(),
        enable_control: !cli.no_control,
        auto_mount_ddi: true,
        quicktime_audio: cli.qt_audio,
        auto_mirror,
        enable_usb_preview: true,
        airplay_name: cli.airplay_name.clone(),
        airplay_port: cli.port,
        airplay_ip: cli.airplay_ip,
        max_fps: cli.max_fps,
        record_path: cli.record.clone(),
        ..SessionConfig::default()
    };

    let session = match rt.block_on(Session::start(cfg)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("连接设备失败: {e}");
            if prompts_enabled(cli) {
                show_error_dialog("iScrcpy — 启动失败", &format!("连接设备或启动投屏失败：\n\n{e}"));
            }
            return 1;
        }
    };

    println!(
        "已连接 {} ({}, iOS {}) | 视频: {:?} | 控制: {}",
        session.device.name,
        session.device.product_type,
        session.device.product_version,
        session.selected_video,
        if session.control.is_some() {
            "USB CoreDevice HID (免App/免签名)"
        } else {
            "只读模式"
        }
    );
    if matches!(session.selected_video, VideoBackendKind::AirPlay) {
        println!(
            "AirPlay 接收器 '{}' 已就绪（端口 {}，LAN IP: {:?}）",
            cli.airplay_name,
            cli.port,
            cli.airplay_ip.or_else(select_lan_ipv4)
        );
    }

    let mut win_cfg = WindowConfig::from_device(&session.device, &session.display);
    win_cfg.always_on_top = cli.always_on_top;

    let res = iscrcpy_render::run_window(
        win_cfg,
        session.mailbox.clone(),
        session.control.clone(),
        rt.handle().clone(),
    );
    rt.block_on(session.stop());

    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("窗口渲染异常: {e}");
            1
        }
    }
}
