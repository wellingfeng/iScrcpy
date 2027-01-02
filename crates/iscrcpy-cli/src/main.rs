//! `iscrcpy` — scrcpy-like CLI for zero-app pure-USB iOS real-time screen mirroring and control.

use std::io::{IsTerminal, Write};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use iscrcpy_core::config::AppConfig;
use iscrcpy_core::control::CoreDeviceController;
use iscrcpy_core::device::{DeviceInfo, connect_usb_tunnel, list_devices};
use iscrcpy_core::i18n::{self, Lang};
use iscrcpy_core::input_map::KeymapProfile;
use iscrcpy_core::macro_tool::{MacroFile, replay_macro};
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
use iscrcpy_core::{
    Session, SessionConfig, SessionResources, control::ControlCommand, control::ControlHandle,
    video::FrameMailbox,
};
use iscrcpy_core::t;
use iscrcpy_render::{DeviceTab, TransferTarget, WindowConfig};

mod i18n_en;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum VideoModeArg {
    /// auto: best pure-USB backend (CoreDevice on iOS 27+, QuickTime on iOS 17-26, 60 FPS, zero AirPlay)
    Auto,
    /// quicktime: pure-USB mirroring (0xFF/0x2A, Valeria=true, 100% screen parity, zero AirPlay, no iOS app)
    Quicktime,
    /// coredevice: native iOS 27.0+ CoreDevice DisplayStream (pure-USB HEVC RTP)
    Coredevice,
    /// airplay: optional LAN AirPlay mirroring (opt-in only)
    Airplay,
    /// usb-agent: optional ReplayKit pure-USB extension stream
    UsbAgent,
    /// screenshot: pure-USB DVT screenshot fallback (~4 FPS)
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

    /// 界面语言：auto(跟随系统) | zh | en
    #[arg(long, default_value = "auto", global = true)]
    lang: String,

    /// 视频后端：auto(默认纯USB) | quicktime(纯USB 60fps) | coredevice(iOS 27+) | airplay | usb-agent | screenshot
    #[arg(long, value_enum, default_value_t = VideoModeArg::Auto, global = true)]
    video: VideoModeArg,

    /// 只读投屏，不启用 USB HID 反控
    #[arg(long, global = true)]
    no_control: bool,

    /// 开启 USB PCM 音频采集并由 Windows 播放（默认关闭，保留 iPad/iPhone 扬声器发声；开启后 MP4 录制同步收录 AAC）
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

    /// 启动时自动开始 MP4 录制到指定路径（也可在窗口中按 Alt+E 随时启停 MP4 录制）
    #[arg(short = 'r', long, global = true)]
    record: Option<PathBuf>,

    /// 窗口置顶
    #[arg(long, global = true)]
    always_on_top: bool,

    /// 关闭 USB PCM 音频采集与 Windows WASAPI 播放（保留 iOS 设备扬声器发声）
    #[arg(long, global = true)]
    no_audio: bool,

    /// 关闭断线自动重连
    #[arg(long, global = true)]
    no_reconnect: bool,

    /// 忽略并禁止保存配置文件（%APPDATA%\iScrcpy\config.toml）
    #[arg(long, global = true)]
    no_config: bool,

    /// 启动即进入全屏
    #[arg(long, global = true)]
    fullscreen: bool,

    /// 启动即进入纯净无边框模式（适合 OBS 窗口采集）
    #[arg(long, global = true)]
    borderless: bool,

    /// AMD CAS 风格锐化强度（0.0~1.0）
    #[arg(long, global = true)]
    sharpen: Option<f32>,

    /// 键鼠映射配置 JSON（不指定时内置 FPS 方案，按 F8 启用/关闭）
    #[arg(long, global = true)]
    keymap: Option<PathBuf>,

    /// 启动即启用键鼠映射
    #[arg(long, global = true)]
    keymap_enable: bool,

    /// 隐藏状态 HUD
    #[arg(long, global = true)]
    no_hud: bool,

    /// 启动即开启多设备同步控制
    #[arg(long, global = true)]
    sync: bool,

    /// 仅打开单台设备（默认所有 USB 设备以标签页打开）
    #[arg(long, global = true)]
    single: bool,

    /// 启用手柄映射（XInput → 虚拟触控）
    #[arg(long, global = true)]
    gamepad: bool,

    /// 截屏保存目录（默认 screenshots）
    #[arg(long, global = true)]
    screenshot_dir: Option<PathBuf>,

    /// 录屏与宏保存目录（默认 recordings）
    #[arg(long, global = true)]
    record_dir: Option<PathBuf>,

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
    /// 操作宏：回放 / 查看 JSON 宏文件
    Macro {
        #[command(subcommand)]
        action: MacroAction,
    },
    /// 键鼠映射配置工具
    Keymap {
        #[command(subcommand)]
        action: KeymapAction,
    },
    /// 通过 USB 上传并安装 .ipa 到设备
    Install {
        /// .ipa 文件路径
        path: PathBuf,
    },
    /// 内部：无设备合成画面预览（用于界面/渲染冒烟测试）
    #[command(hide = true, name = "preview")]
    Preview {
        #[arg(long, default_value_t = 1280)]
        width: u32,
        #[arg(long, default_value_t = 720)]
        height: u32,
    },
}

#[derive(Subcommand, Debug)]
enum MacroAction {
    /// 回放 JSON 操作宏
    Replay {
        file: PathBuf,
        /// 回放倍速（1.0 为原速）
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// 循环次数（0 表示无限循环直到 Ctrl+C）
        #[arg(long, default_value_t = 1)]
        loops: u32,
    },
    /// 查看宏文件信息
    Info { file: PathBuf },
}

#[derive(Subcommand, Debug)]
enum KeymapAction {
    /// 导出内置 FPS 键鼠映射模板
    Init { out: PathBuf },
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
    /// 音量加（Consumer HID）
    VolumeUp,
    /// 音量减（Consumer HID）
    VolumeDown,
    /// 静音切换（Consumer HID）
    VolumeMute,
    /// 拉下通知中心
    Notification,
    /// 按电源键
    Power,
    /// 将图片写入设备剪贴板
    ClipboardImage { path: PathBuf },
}

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("iscrcpy_core=info,iscrcpy_render=info,iscrcpy=info,warn"),
    )
    .init();

    // Resolve the UI language before parsing so that `--help` and every message below are
    // localized. Priority: `--lang` flag > ISCRCPY_LANG / LANG env > OS UI language.
    let lang = env_lang_flag()
        .and_then(|v| i18n::parse_lang(&v))
        .unwrap_or_else(i18n::detect_system_lang);
    i18n::set_lang(lang);
    i18n::register(i18n_en::CLI_EN);
    // Let the elevated PowerShell driver scripts inherit the UI language.
    // SAFETY: called once at startup before any other threads exist.
    unsafe { std::env::set_var("ISCRCPY_LANG", lang.as_str()) };

    let cmd = localize_cmd(Cli::command(), lang);
    let cli = Cli::from_arg_matches(&cmd.get_matches()).expect("failed to parse CLI arguments");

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
        Some(Commands::Macro { action }) => rt.block_on(cmd_macro(cli.udid.as_deref(), action)),
        Some(Commands::Keymap { action }) => cmd_keymap(action),
        Some(Commands::Install { path }) => rt.block_on(cmd_install(cli.udid.as_deref(), path)),
        Some(Commands::Preview { width, height }) => cmd_preview(&rt, &cli, *width, *height),
        Some(Commands::UsbSwitch { .. }) | Some(Commands::Driver { .. }) => unreachable!(),
        None => cmd_run_gui(&rt, &cli),
    };

    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

/// Extract the raw `--lang <value>` / `--lang=<value>` flag from the process arguments.
fn env_lang_flag() -> Option<String> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--lang" {
            return it.next();
        }
        if let Some(v) = a.strip_prefix("--lang=") {
            return Some(v.to_string());
        }
    }
    None
}

/// Localize clap help texts (command about, arg help, subcommands) through the i18n table.
/// `--help` output is emitted while parsing, so this must run before `get_matches()`.
fn localize_cmd(mut cmd: clap::Command, lang: Lang) -> clap::Command {
    if let Some(about) = cmd.get_about().map(|a| i18n::tr(&a.to_string())) {
        cmd = cmd.about(about);
    }
    if let Some(about) = cmd.get_long_about().map(|a| i18n::tr(&a.to_string())) {
        cmd = cmd.long_about(about);
    }
    let help_pairs: Vec<(String, String)> = cmd
        .get_arguments()
        .filter_map(|arg| {
            arg.get_help()
                .map(|h| (arg.get_id().as_str().to_string(), h.to_string()))
        })
        .collect();
    for (id, h) in help_pairs {
        cmd = cmd.mut_arg(id, |a| a.help(i18n::tr(&h)));
    }
    let long_pairs: Vec<(String, String)> = cmd
        .get_arguments()
        .filter_map(|arg| {
            arg.get_long_help()
                .map(|h| (arg.get_id().as_str().to_string(), h.to_string()))
        })
        .collect();
    for (id, h) in long_pairs {
        cmd = cmd.mut_arg(id, |a| a.long_help(i18n::tr(&h)));
    }
    let subs: Vec<String> = cmd
        .get_subcommands()
        .map(|s| s.get_name().to_string())
        .collect();
    for s in subs {
        cmd = cmd.mut_subcommand(s, |c| localize_cmd(c, lang));
    }
    cmd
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

    let msg = t!("未检测到通过 USB 连接的 iPhone / iPad，且当前系统尚未安装 QuickTime 纯 USB 滤镜驱动。\n\n\
               请先使用数据线连接设备并解锁（如弹出「信任此电脑」请点击信任），然后重新启动 iscrcpy.exe，\
               程序会自动检测并引导一键安装驱动。");
    eprintln!("⚠️ {msg}");
    if gui_dialogs {
        show_warning_dialog(&t!("iScrcpy — 请先连接 iOS 设备"), &msg);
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
            .unwrap_or(&t!("已连接的 Apple USB 设备"))
            .to_string()
    };

    let reasons = st.missing_reasons();
    let bullets = reasons
        .iter()
        .map(|r| format!("• {r}"))
        .collect::<Vec<_>>()
        .join("\n");

    eprintln!("⚠️ {}", t!("检测到设备 [{}] 尚未就绪 QuickTime 纯 USB 滤镜驱动：", device_desc));
    for r in &reasons {
        eprintln!("   - {r}");
    }

    let only_needs_reactivation = st.is_installed() && st.apple_parent_present && !st.filter_live_in_stack;

    let accepted = if cli.auto_install_driver {
        println!("{}", t!("已启用 --auto-install-driver，正在自动启动管理员安装/激活..."));
        true
    } else if !prompts_ok {
        eprintln!("{}", t!("提示：请运行 `iscrcpy driver install` 完成驱动安装与激活（或去掉 --no-driver-prompt）。"));
        return Err(1);
    } else if gui_dialogs {
        let (title, prompt) = if only_needs_reactivation {
            (
                t!("iScrcpy — 需要刷新激活纯 USB 投屏驱动"),
                t!("检测到设备 [{}] 已写入 libusb-win32 逐设备滤镜，\
                     但尚未载入当前 USB 实时驱动栈（通常因为 Apple 服务占用导致此前未完成刷新）。\n\n\
                     点击「是」将以管理员权限短暂暂停 Apple Mobile Device Service、刷新该 USB 节点使滤镜立即生效，\
                     随后自动恢复服务并直接继续启动投屏窗口（无需拔插、无需重新打开程序）。\n\n\
                     是否立即激活并继续启动？", device_desc),
            )
        } else {
            (
                t!("iScrcpy — 需要安装纯 USB 投屏驱动"),
                t!("检测到当前设备尚未安装 QuickTime 纯 USB 滤镜驱动：\n\
                     设备：{}\n\n\
                     缺失项：\n{}\n\n\
                     说明：安装程序仅向当前 Apple USB 设备挂载逐设备 libusb-win32 滤镜，\
                     不替换 Apple 官方驱动，可随时通过 `iscrcpy driver uninstall` 完整卸载。\n\
                     安装完成后将自动生效并直接继续启动纯 USB 60 FPS 投屏与反控窗口（无需退出重开）。\n\n\
                     是否立即以管理员权限自动安装驱动并继续启动？", device_desc, bullets),
            )
        };
        prompt_yes_no_dialog(&title, &prompt)
    } else if std::io::stdin().is_terminal() {
        print!("{}", t!("是否立即以管理员权限自动安装/激活逐设备 USB 滤镜驱动并继续？[Y/n]: "));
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
        eprintln!("{}", t!("当前处于非交互终端，未自动弹窗。请运行 `iscrcpy driver install` 完成安装，或添加 `--auto-install-driver`。"));
        return Err(1);
    };

    if !accepted {
        eprintln!("{}", t!("已取消自动安装。如需稍后手动安装，请运行：iscrcpy driver install"));
        return Err(1);
    }

    let Some(script) = locate_script("install-usb-filter.ps1") else {
        let err_msg = t!("未找到驱动安装脚本 scripts\\install-usb-filter.ps1，请确认 drivers 与 scripts 目录完整。");
        eprintln!("❌ {err_msg}");
        if gui_dialogs {
            show_error_dialog(&t!("iScrcpy — 缺少驱动安装脚本"), &err_msg);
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
    println!("{}", t!("正在请求管理员权限（UAC）安装逐设备 USB 滤镜驱动，请在系统弹窗中点击「是」..."));

    let outcome = match run_powershell_script(&script, &arg_refs, true) {
        Ok(o) => o,
        Err(e) => {
            let msg = t!("启动驱动安装程序失败：{}", e);
            eprintln!("❌ {msg}");
            if gui_dialogs {
                show_error_dialog(&t!("iScrcpy — 驱动安装失败"), &msg);
            }
            return Err(1);
        }
    };

    match outcome {
        ScriptExecOutcome::UserCancelled => {
            let _ = std::fs::remove_file(&log_path);
            let msg = t!("已取消管理员权限（UAC）授权，纯 USB 滤镜驱动尚未安装。\n\n\
                       下次启动 iscrcpy.exe 时可再次自动安装，或在命令行执行：iscrcpy driver install");
            eprintln!("⚠️ {msg}");
            if gui_dialogs {
                show_warning_dialog(&t!("iScrcpy — 已取消驱动安装"), &msg);
            }
            return Err(1);
        }
        ScriptExecOutcome::Failed(code) => {
            let tail = read_log_tail(&log_path, 12);
            let _ = std::fs::remove_file(&log_path);
            let msg = if tail.is_empty() {
                t!("逐设备 USB 滤镜驱动安装失败（退出码 {}）。请确认设备已通过 USB 连接并解锁后重试。", code)
            } else {
                t!("逐设备 USB 滤镜驱动安装失败（退出码 {}）：\n\n{}", code, tail)
            };
            eprintln!("❌ {msg}");
            if gui_dialogs {
                show_error_dialog(&t!("iScrcpy — 驱动安装失败"), &msg);
            }
            return Err(1);
        }
        ScriptExecOutcome::Success => {
            let _ = std::fs::remove_file(&log_path);
            println!("{}", t!("✅ 驱动安装完成，正在等待 USB 设备重新枚举并验证滤镜生效..."));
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
        println!("{}", t!("✅ 纯 USB 60 FPS 滤镜驱动已实时生效，直接继续启动投屏与反控窗口..."));
        return Ok(());
    }

    if gui_dialogs {
        loop {
            let retry = prompt_yes_no_dialog(
                &t!("iScrcpy — 请重新插拔数据线以继续启动"),
                &t!("逐设备 USB 滤镜驱动已写入，但其它程序占用了该 USB 接口导致未能自动完成节点重载。\n\n\
                 请拔下并重新插上 iPad / iPhone 数据线（保持设备亮屏解锁），插回后点击「是(Y)」直接继续启动；\n\
                 点击「否(N)」取消启动。"),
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
                        println!("{}", t!("✅ 重新插拔后滤镜已生效，直接继续启动纯 USB 60 FPS 投屏..."));
                        return Ok(());
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }

    let msg = t!("驱动已写入注册表，但当前 USB 会话尚未完成滤镜加载。请重新拔插一次设备数据线后再次启动 iscrcpy.exe。");
    eprintln!("⚠️ {msg}");
    Err(1)
}

fn cmd_driver(udid: Option<&str>, action: &DriverAction) -> i32 {
    match action {
        DriverAction::Status => {
            let st = inspect_filter_driver_status(udid);
            println!(
                "libusb0.dll (System32)        : {}",
                if st.libusb0_dll_present { t!("✅ 已安装") } else { t!("❌ 缺失") }
            );
            println!(
                "libusb0.sys (System32\\drivers): {}",
                if st.libusb0_sys_present { t!("✅ 已安装") } else { t!("❌ 缺失") }
            );
            println!(
                "{}",
                t!("libusb0 内核服务 (Services)   : {}",
                if st.libusb0_service_present { t!("✅ 已注册") } else { t!("❌ 缺失") }
                ));
            println!(
                "{}",
                t!("Apple 复合父设备 InstanceId   : {} ({})",
                st.apple_parent_instance_id
                    .as_deref()
                    .unwrap_or(&t!("<未检测到>")),
                if st.apple_parent_present { t!("在线") } else { t!("未连接/离线") }
                ));
            println!(
                "{}",
                t!("父设备驱动服务                : {}",
                st.apple_parent_service.as_deref().unwrap_or(&t!("<未知>"))
                ));
            println!(
                "UpperFilters                  : {}",
                if st.upper_filters.is_empty() {
                    t!("<空>")
                } else {
                    st.upper_filters.join(", ")
                }
            );
            println!(
                "LowerFilters                  : {}",
                if st.lower_filters.is_empty() {
                    t!("<空>")
                } else {
                    st.lower_filters.join(", ")
                }
            );
            println!(
                "{}",
                t!("实时驱动栈 (Device_Stack)     : {} ({})",
                if st.device_stack.is_empty() {
                    t!("<未在线/未获取>")
                } else {
                    st.device_stack.join(" -> ")
                },
                if st.filter_live_in_stack {
                    t!("✅ libusb0 已载入")
                } else if st.apple_parent_present {
                    t!("❌ libusb0 未载入（需刷新设备节点）")
                } else {
                    t!("设备未在线")
                }
                ));
            let ready = st.is_ready();
            println!(
                "{}",
                t!("QuickTime 纯 USB 投屏状态     : {}",
                if ready {
                    t!("✅ 就绪（免 AirPlay，60 FPS 纯 USB 投屏与反控可用）")
                } else {
                    t!("⚠️ 未就绪（直接启动 iscrcpy.exe 可自动提示安装，或运行 `iscrcpy driver install`）")
                }
                ));
            if ready { 0 } else { 1 }
        }
        DriverAction::Install | DriverAction::Uninstall => {
            let script_name = match action {
                DriverAction::Install => "install-usb-filter.ps1",
                DriverAction::Uninstall => "uninstall-usb-filter.ps1",
                DriverAction::Status => unreachable!(),
            };
            let Some(script) = locate_script(script_name) else {
                eprintln!("{}", t!("未找到脚本 scripts/{}", script_name));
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
                    eprintln!("{}", t!("已取消管理员权限（UAC）授权。"));
                    1223
                }
                Ok(ScriptExecOutcome::Failed(code)) => {
                    let tail = read_log_tail(&log_path, 12);
                    let _ = std::fs::remove_file(&log_path);
                    if !tail.is_empty() {
                        eprintln!("{tail}");
                    }
                    eprintln!("{}", t!("驱动操作脚本执行失败（退出码 {}）", code));
                    code
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&log_path);
                    eprintln!("{}", t!("启动 PowerShell 脚本失败: {}", e));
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
                println!("{}", t!("未检测到已连接的 iOS 设备。"));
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
            eprintln!("{}", t!("错误: {}", e));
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

            println!("{}", t!("设备名称       : {} ({})", tunnel.info.name, tunnel.info.product_type));
            println!("UDID           : {}", tunnel.info.udid);
            println!("{}", t!("系统版本       : iOS {} ({})", tunnel.info.product_version, tunnel.info.build_version));
            println!(
                "{}",
                t!("屏幕参数       : {}x{} (原生 {}x{}, {}Hz, 方向={})",
                metrics.width,
                metrics.height,
                metrics.native_width,
                metrics.native_height,
                metrics.refresh_rate,
                metrics.orientation
                ));
            println!("{}", t!("USB HID 控制   : {}", if has_hid { t!("✅ 可用 (免App/免签名)") } else { t!("❌ 未就绪") }));
            println!("{}", t!("双向剪贴板     : {}", if has_pb { t!("✅ 可用") } else { t!("❌ 未就绪") }));
            println!("{}", t!("硬件旋转控制   : {}", if has_ori { t!("✅ 可用") } else { t!("❌ 未就绪") }));
            println!(
                "{}",
                t!(
                "QuickTime 滤镜 : {}",
                if qt_ready {
                    t!("✅ 已安装（纯 USB 60 FPS，零 AirPlay）")
                } else {
                    t!("⚠️ 未安装（运行 `iscrcpy driver install` 一次性开启纯 USB 60 FPS）")
                }
                ));
            println!(
                "{}",
                t!(
                "默认视频通道   : {}",
                if cd_display {
                    t!("CoreDevice DisplayStream (纯 USB HEVC 60 FPS)")
                } else {
                    t!("QuickTime 纯 USB (0xFF/0x2A, Valeria=true, 60 FPS, 零 AirPlay)")
                }
                ));
            println!("备用 LAN IP    : {:?}", lan_ip);
            0
        }
        Err(e) => {
            eprintln!("{}", t!("错误: {}", e));
            1
        }
    }
}

async fn cmd_control(udid: Option<&str>, action: &ControlAction) -> i32 {
    let mut tunnel = match connect_usb_tunnel(udid, true).await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}", t!("连接设备失败: {}", e));
            return 1;
        }
    };

    if let ControlAction::Screenshot { out } = action {
        match capture_single_png(&mut tunnel).await {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(out, &bytes) {
                    eprintln!("{}", t!("写入截图失败: {}", e));
                    return 1;
                }
                println!("{}", t!("已保存截图 {} ({} 字节)", out.display(), bytes.len()));
                return 0;
            }
            Err(e) => {
                eprintln!("{}", t!("截屏失败: {}", e));
                return 1;
            }
        }
    }

    let metrics = tunnel.query_display_metrics().await.unwrap_or_default();
    let orient = iscrcpy_core::control::DeviceOrientation::from_wire(&metrics.orientation);
    let mut ctrl = match CoreDeviceController::connect(&mut tunnel, orient).await {
        Ok(c) => c.with_display_metrics(&metrics),
        Err(e) => {
            eprintln!("{}", t!("连接 USB HID 控制器失败: {}", e));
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
        ControlAction::VolumeUp => ControlCommand::VolumeUp,
        ControlAction::VolumeDown => ControlCommand::VolumeDown,
        ControlAction::VolumeMute => ControlCommand::VolumeMute,
        ControlAction::Notification => ControlCommand::NotificationCenter,
        ControlAction::Power => ControlCommand::PowerButton,
        ControlAction::ClipboardImage { path } => {
            let data = match std::fs::read(path) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("{}", t!("读取图片失败: {}", e));
                    return 1;
                }
            };
            let uti = iscrcpy_core::transfer::image_uti_for_path(path);
            ControlCommand::SetClipboardImage {
                data,
                uti: uti.to_string(),
            }
        }
    };

    let res = ctrl.execute(cmd).await;
    ctrl.shutdown().await;
    match res {
        Ok(()) => {
            println!("{}", t!("控制指令执行成功"));
            0
        }
        Err(e) => {
            eprintln!("{}", t!("控制指令执行失败: {}", e));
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
        quicktime_audio: cli.qt_audio && !cli.no_audio,
        audio: cli.qt_audio && !cli.no_audio,
        auto_mirror,
        enable_usb_preview: false,
        airplay_name: cli.airplay_name.clone(),
        airplay_port: cli.port,
        airplay_ip: cli.airplay_ip,
        max_fps: cli.max_fps,
        record_path: cli.record.clone(),
        ..SessionConfig::default()
    };

    println!("{}", t!("正在连接设备并启动纯 USB 实机基准测试..."));
    let session = match Session::start(cfg).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}", t!("启动会话失败: {}", e));
            return 1;
        }
    };

    println!(
        "{}",
        t!("设备: {} ({}, iOS {}) | 视频后端: {} | USB HID 控制: {}",
        session.device.name,
        session.device.product_type,
        session.device.product_version,
        format!("{:?}", session.selected_video),
        if session.control.is_some() { t!("已连接") } else { t!("未启用") })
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
                eprintln!("\n{}", t!("收到 Ctrl+C，正在优雅退出并恢复 USB 配置..."));
                session.stop().await;
                return 130;
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }

    if !got_first {
        eprintln!(
            "{}",
            t!("等待首帧超时 ({}s)。请确认设备已解锁亮屏；若尚未安装 USB 滤镜驱动，请运行 `iscrcpy driver install`。", wait_secs)
        );
        session.stop().await;
        return 2;
    }

    if let Some(path) = &save_frame {
        if let Some(frame) = session.mailbox.latest() {
            match frame.save_png(path) {
                Ok(()) => println!(
                    "{}",
                    t!("已保存解码首帧 PNG: {} ({}x{}, {})",
                    path.display(),
                    frame.width,
                    frame.height,
                    format!("{:?}", frame.format))
                ),
                Err(e) => eprintln!("{}", t!("保存首帧 PNG 失败: {}", e)),
            }
        }
    }

    println!("{}", t!("首帧已解码！开始 {}s 连续 USB 触控滚动 + 帧率/解码压测...", duration_secs));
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

    println!("\n{}", t!("=== 实机验收结果 ==="));
    println!("{}", t!("视频后端    : {}", session.mailbox.backend_name()));
    println!("{}", t!("解码分辨率  : {}x{}", stats_end.width, stats_end.height));
    println!("{}", t!("测试时长    : {:.2}s", dt));
    println!("{}", t!("编码帧数    : {} ({:.1} FPS)", d_enc, d_enc as f64 / dt));
    println!("{}", t!("硬解输出帧  : {} ({:.1} FPS)", d_dec, avg_fps));
    println!("{}", t!("平均码率    : {:.2} Mbps", mbps));
    println!("{}", t!("USB 控制测试: 发送 {} 次连续滑动", step_idx));
    println!(
        "{}",
        t!("25 FPS 达标 : {}", if avg_fps >= 25.0 { t!("✅ PASS") } else { t!("⚠️ BELOW 25 FPS") })
    );

    session.stop().await;
    if avg_fps >= 25.0 { 0 } else { 3 }
}

fn cmd_firewall_help() -> i32 {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "iscrcpy.exe".into());
    println!("{}", t!("提示：默认 QuickTime 纯 USB 模式完全无需防火墙放行。仅在使用 `--video airplay` 时执行："));
    println!(
        "New-NetFirewallRule -DisplayName \"iScrcpy AirPlay\" -Direction Inbound -Action Allow -Program \"{exe}\" -Profile Any"
    );
    0
}

async fn cmd_macro(udid: Option<&str>, action: &MacroAction) -> i32 {
    match action {
        MacroAction::Info { file } => match MacroFile::load(file) {
            Ok(m) => {
                println!("{}", t!("宏文件      : {}", file.display()));
                println!("{}", t!("版本        : {}", m.version));
                println!("{}", t!("名称        : {}", m.name.as_deref().unwrap_or(&t!("<未命名>"))));
                println!("{}", t!("事件数      : {}", m.events.len()));
                println!("{}", t!("总时长(等待): {} ms", m.duration_ms()));
                0
            }
            Err(e) => {
                eprintln!("{}", t!("读取宏失败: {}", e));
                1
            }
        },
        MacroAction::Replay {
            file,
            speed,
            loops,
        } => {
            let m = match MacroFile::load(file) {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("{}", t!("读取宏失败: {}", e));
                    return 1;
                }
            };
            let mut tunnel = match connect_usb_tunnel(udid, true).await {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{}", t!("连接设备失败: {}", e));
                    return 1;
                }
            };
            let metrics = tunnel.query_display_metrics().await.unwrap_or_default();
            let orient = iscrcpy_core::control::DeviceOrientation::from_wire(&metrics.orientation);
            let ctrl = match CoreDeviceController::connect(&mut tunnel, orient).await {
                Ok(c) => c.with_display_metrics(&metrics),
                Err(e) => {
                    eprintln!("{}", t!("连接 USB HID 控制器失败: {}", e));
                    return 1;
                }
            };
            let (handle, join) = ctrl.spawn();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_sig = Arc::clone(&stop);
            let sig = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                stop_sig.store(true, Ordering::SeqCst);
            });
            println!(
                "{}",
                t!("开始回放 {}（{} 事件，{}x 速度，循环 {} 次，Ctrl+C 停止）...",
                file.display(),
                m.events.len(),
                speed,
                if *loops == 0 {
                    t!("无限")
                } else {
                    loops.to_string()
                })
            );
            let res = replay_macro(&handle, &m, *speed, *loops, Some(stop)).await;
            sig.abort();
            drop(handle);
            let _ = tokio::time::timeout(Duration::from_secs(3), join).await;
            match res {
                Ok(()) => {
                    println!("{}", t!("宏回放完成"));
                    0
                }
                Err(e) => {
                    eprintln!("{}", t!("宏回放失败: {}", e));
                    1
                }
            }
        }
    }
}

fn cmd_keymap(action: &KeymapAction) -> i32 {
    match action {
        KeymapAction::Init { out } => {
            let profile = KeymapProfile::builtin_default();
            match profile.save(out) {
                Ok(()) => {
                    println!("{}", t!("已写入内置键位模板: {}", out.display()));
                    0
                }
                Err(e) => {
                    eprintln!("{}", t!("写入键位模板失败: {}", e));
                    1
                }
            }
        }
    }
}

async fn cmd_install(udid: Option<&str>, path: &PathBuf) -> i32 {
    let target_udid = if let Some(u) = udid {
        u.to_string()
    } else {
        match list_devices().await {
            Ok(devs) => match devs
                .into_iter()
                .find(|d| d.connection_type.eq_ignore_ascii_case("USB"))
                .or_else(|| None)
            {
                Some(d) => d.udid,
                None => {
                    eprintln!("{}", t!("未检测到 USB 连接的 iOS 设备"));
                    return 1;
                }
            },
            Err(e) => {
                eprintln!("{}", t!("枚举设备失败: {}", e));
                return 1;
            }
        }
    };
    println!("{}", t!("正在上传并安装 {} 到 {} ...", path.display(), target_udid));
    match iscrcpy_core::transfer::install_ipa(None, &target_udid, path).await {
        Ok(remote) => {
            println!("{}", t!("IPA 安装成功（设备临时路径 {}）", remote));
            0
        }
        Err(e) => {
            eprintln!("{}", t!("IPA 安装失败: {}", e));
            1
        }
    }
}

fn cmd_preview(rt: &tokio::runtime::Runtime, cli: &Cli, width: u32, height: u32) -> i32 {
    hide_exclusive_gui_console();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ControlCommand>();
    rt.spawn(async move {
        while rx.recv().await.is_some() {}
    });
    let control = ControlHandle::from_sender(tx);
    let mailbox = match FrameMailbox::new(None) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{}", t!("创建帧邮箱失败: {}", e));
            return 1;
        }
    };
    mailbox.set_backend_name("内部 UI 测试流 (合成画面，非 iPad)");
    let recorder = iscrcpy_core::recorder::Recorder::new_shared();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&shutdown);
    let mb = mailbox.clone();
    let w = width.max(320);
    let h = height.max(240);
    let frame_thread = std::thread::Builder::new()
        .name("iscrcpy-preview-frames".into())
        .spawn(move || {
            let t0 = Instant::now();
            while !stop.load(Ordering::SeqCst) {
                let t = t0.elapsed().as_secs_f32();
                let mut data =
                    vec![0u8; (w * h + w * (h / 2)) as usize];
                let bx = ((t * 0.28).fract() * w as f32) as u32;
                let by = (h / 2) as u32;
                for y in 0..h {
                    let row = (y * w) as usize;
                    for x in 0..w {
                        let mut yv = 40.0
                            + 140.0 * (x as f32 / w as f32)
                            + 45.0 * (y as f32 / h as f32);
                        if x.abs_diff(bx) < 70 && y.abs_diff(by) < 70 {
                            yv = 235.0;
                        }
                        data[row + x as usize] = yv.clamp(16.0, 235.0) as u8;
                    }
                }
                let uv_base = (w * h) as usize;
                for y in 0..h / 2 {
                    for x in 0..w / 2 {
                        let idx = uv_base + (y * w + x * 2) as usize;
                        let u = 128.0
                            + 42.0
                                * (x as f32 / w as f32 * std::f32::consts::TAU + t).sin();
                        let v = 128.0
                            + 42.0
                                * (y as f32 / h as f32 * std::f32::consts::TAU + t * 0.7)
                                    .cos();
                        data[idx] = u as u8;
                        data[idx + 1] = v as u8;
                    }
                }
                mb.publish(iscrcpy_core::video::DecodedFrame {
                    width: w,
                    height: h,
                    stride: w,
                    format: iscrcpy_core::video::PixelFormat::Nv12,
                    data,
                    pts_us: (t * 1_000_000.0) as u64,
                    seq: 0,
                });
                std::thread::sleep(Duration::from_millis(33));
            }
        });
    let frame_thread = match frame_thread {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}", t!("启动演示帧线程失败: {}", e));
            return 1;
        }
    };
    let keymap = KeymapProfile::builtin_default().resolve().ok();
    let preview_w = w + 60;
    let preview_h = ((preview_w as f64 * h as f64 / w as f64).round() as u32) + 36;
    let win_cfg = WindowConfig {
        title: t!("iScrcpy 内部 UI 测试（非真机）"),
        initial_width: preview_w,
        initial_height: preview_h,
        initial_x: None,
        initial_y: None,
        always_on_top: cli.always_on_top,
        fullscreen: cli.fullscreen,
        borderless: cli.borderless,
        sharpen: cli.sharpen.unwrap_or(0.35).clamp(0.0, 1.0),
        show_hud: !cli.no_hud,
        keymap: Some(keymap.unwrap_or_else(|| KeymapProfile::builtin_default().resolve().unwrap())),
        keymap_enabled: cli.keymap_enable,
        keymap_overlay_visible: cli.keymap_enable,
        sync_control: false,
        audio_muted: true,
        audio_volume: 1.0,
        screenshot_dir: PathBuf::from(cli.screenshot_dir.clone().unwrap_or_else(|| "screenshots".into())),
        record_dir: PathBuf::from(cli.record_dir.clone().unwrap_or_else(|| "recordings".into())),
        last_macro_path: None,
        tabs: vec![DeviceTab {
            title: t!("内部 UI 测试（非真机）"),
            detail: t!("Synthetic NV12 · 合成测试画面，非 iPad 屏幕"),
            mailbox,
            control,
            recorder,
            audio: None,
            transfer: TransferTarget {
                udid: "preview".into(),
                bridge_addr: Arc::new(Mutex::new(None)),
            },
        }],
        shutdown: Arc::clone(&shutdown),
    };
    let res = iscrcpy_render::run_window(win_cfg, rt.handle().clone());
    shutdown.store(true, Ordering::SeqCst);
    let _ = frame_thread.join();
    match res {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("{}", t!("预览窗口失败: {}", e));
            1
        }
    }
}

fn spawn_control_router(
    rt: &tokio::runtime::Runtime,
) -> (ControlHandle, Arc<Mutex<Option<ControlHandle>>>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<ControlCommand>();
    let slot: Arc<Mutex<Option<ControlHandle>>> = Arc::new(Mutex::new(None));
    let slot_task = Arc::clone(&slot);
    rt.spawn(async move {
        while let Some(cmd) = rx.recv().await {
            let cur = slot_task.lock().ok().and_then(|g| g.clone());
            if let Some(h) = cur {
                let _ = h.send(cmd);
            }
        }
    });
    (ControlHandle::from_sender(tx), slot)
}

#[allow(clippy::too_many_arguments)]
async fn supervise_device(
    udid: String,
    cfg: SessionConfig,
    resources: SessionResources,
    slot: Arc<Mutex<Option<ControlHandle>>>,
    bridge: Arc<Mutex<Option<std::net::SocketAddr>>>,
    mailbox: Arc<FrameMailbox>,
    shutdown: Arc<AtomicBool>,
    reconnect: bool,
) {
    let mut backoff = 2u64;
    while !shutdown.load(Ordering::SeqCst) {
        let session = match Session::start_with_resources(cfg.clone(), resources.clone()).await {
            Ok(s) => {
                if let Ok(mut g) = slot.lock() {
                    *g = s.control.clone();
                }
                if let Ok(mut b) = bridge.lock() {
                    *b = s.usbmux_addr;
                }
                log::info!("[{udid}] {}", t!("会话已连接"));
                backoff = 2;
                s
            }
            Err(e) => {
                log::warn!("[{udid}] {}", t!("启动会话失败: {}", e));
                if let Ok(mut g) = slot.lock() {
                    *g = None;
                }
                if let Ok(mut b) = bridge.lock() {
                    *b = None;
                }
                mailbox.set_backend_name("连接断开，等待重试…");
                for _ in 0..backoff {
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                backoff = (backoff * 2).min(8);
                continue;
            }
        };

        let mut should_retry = false;
        loop {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            if mailbox.take_reconnect_request() {
                log::info!("[{udid}] {}", t!("收到手动重连请求"));
                should_retry = true;
                break;
            }
            let backend = mailbox.backend_name();
            let disconnected = (backend.contains("断开")
                || backend.contains("异常")
                || backend.contains("已退出"))
                && !backend.contains("等待");
            if disconnected {
                if reconnect {
                    log::warn!("[{udid}] {}", t!("检测到连接中断（{}），准备自动重连", backend));
                    should_retry = true;
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }

        if let Ok(mut g) = slot.lock() {
            *g = None;
        }
        if let Ok(mut b) = bridge.lock() {
            *b = None;
        }
        session.stop().await;
        if shutdown.load(Ordering::SeqCst) || !should_retry {
            break;
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
    }
}

#[cfg(windows)]
fn hide_exclusive_gui_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleWindow() -> *mut core::ffi::c_void;
        fn GetConsoleProcessList(lpdwProcessList: *mut u32, dwProcessCount: u32) -> u32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindow(hWnd: *mut core::ffi::c_void, nCmdShow: i32) -> i32;
    }
    unsafe {
        let hwnd = GetConsoleWindow();
        if hwnd.is_null() {
            return;
        }
        let mut pids = [0u32; 4];
        let n = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32);
        if n <= 1 {
            const SW_HIDE: i32 = 0;
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

#[cfg(not(windows))]
fn hide_exclusive_gui_console() {}

#[cfg(windows)]
fn another_iscrcpy_running() -> bool {
    use core::ffi::c_void;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    let self_pid = std::process::id();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == (-1isize as *mut c_void) {
            return false;
        }
        let mut entry: ProcessEntry32W = core::mem::zeroed();
        entry.dw_size = core::mem::size_of::<ProcessEntry32W>() as u32;
        let mut found = false;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                if entry.th32_process_id != self_pid {
                    let len = entry
                        .sz_exe_file
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.sz_exe_file.len());
                    let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]);
                    if name.eq_ignore_ascii_case("iscrcpy.exe") {
                        found = true;
                        break;
                    }
                }
                entry.dw_size = core::mem::size_of::<ProcessEntry32W>() as u32;
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

#[cfg(not(windows))]
fn another_iscrcpy_running() -> bool {
    false
}

fn recover_stale_quicktime_for_discovery(udid: Option<&str>) -> bool {
    if another_iscrcpy_running() {
        return false;
    }
    let hint = udid.unwrap_or("");
    let serial_opt = if hint.is_empty() { None } else { Some(hint) };
    if !inspect_filter_driver_status(serial_opt).is_ready() {
        return false;
    }
    match probe_apple_device(hint) {
        Ok(id) if id.quicktime_active() => {
            eprintln!(
                "{}",
                t!("检测到上次会话遗留的 QuickTime USB 配置 {}，正在先恢复正常 USB 枚举...",
                id.active_configuration
                ));
            iscrcpy_core::video::quicktime::restore_normal_usb_config(
                &id.serial,
                id.active_configuration,
            );
            std::thread::sleep(Duration::from_millis(2000));
            true
        }
        _ => false,
    }
}

fn list_usb_devices_resilient(
    rt: &tokio::runtime::Runtime,
    udid: Option<&str>,
) -> std::result::Result<Vec<DeviceInfo>, String> {
    let mut saw_ok = false;
    let mut last_err = String::new();
    for attempt in 0..4u32 {
        let listed = rt.block_on(list_devices());
        let usb: Vec<DeviceInfo> = match &listed {
            Ok(devs) => {
                let mut u: Vec<DeviceInfo> = devs
                    .iter()
                    .filter(|d| d.connection_type.eq_ignore_ascii_case("USB"))
                    .cloned()
                    .collect();
                if let Some(want) = udid {
                    u.retain(|d| serials_equal(&d.udid, want));
                }
                u
            }
            Err(_) => Vec::new(),
        };
        let degraded = match &listed {
            Ok(_) => usb.is_empty() || usb.iter().all(|d| d.product_type.is_empty()),
            Err(_) => true,
        };
        if attempt == 0 && degraded && recover_stale_quicktime_for_discovery(udid) {
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }
        match listed {
            Ok(_) => {
                saw_ok = true;
                if !usb.is_empty() {
                    return Ok(usb);
                }
            }
            Err(e) => last_err = e.to_string(),
        }
        if attempt + 1 < 4 {
            std::thread::sleep(Duration::from_millis(1000));
        }
    }
    if saw_ok {
        Ok(Vec::new())
    } else {
        Err(last_err)
    }
}

fn cmd_run_gui(rt: &tokio::runtime::Runtime, cli: &Cli) -> i32 {
    hide_exclusive_gui_console();
    if let Err(code) = ensure_quicktime_driver_ready(rt, cli, true) {
        return code;
    }

    let mut app_cfg = if cli.no_config {
        AppConfig::default()
    } else {
        AppConfig::load()
    };
    if let Some(dir) = &cli.screenshot_dir {
        app_cfg.screenshot_dir = dir.to_string_lossy().into_owned();
    }
    if let Some(dir) = &cli.record_dir {
        app_cfg.record_dir = dir.to_string_lossy().into_owned();
    }
    if app_cfg.screenshot_dir.trim().is_empty() {
        app_cfg.screenshot_dir = "screenshots".into();
    }
    if app_cfg.record_dir.trim().is_empty() {
        app_cfg.record_dir = "recordings".into();
    }

    let auto_mirror = !cli.no_auto_mirror;
    let mut usb_devs = match list_usb_devices_resilient(rt, cli.udid.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}", t!("枚举设备失败: {}", e));
            if prompts_enabled(cli) {
                show_error_dialog(&t!("iScrcpy — 启动失败"), &t!("枚举 USB 设备失败：\n\n{}", e));
            }
            return 1;
        }
    };
    if cli.single && usb_devs.len() > 1 {
        usb_devs.truncate(1);
    }
    if usb_devs.is_empty() {
        eprintln!("{}", t!("未检测到 USB 连接的 iOS 设备，请确认数据线已连接并解锁设备。"));
        if prompts_enabled(cli) {
            show_error_dialog(
                &t!("iScrcpy — 未检测到设备"),
                &t!("未检测到通过 USB 连接的 iPhone / iPad。\n\n请连接数据线并解锁设备（如弹出「信任此电脑」请点击信任）后重试。"),
            );
        }
        return 1;
    }
    // Skip extra devices that are missing the QuickTime pure-USB filter driver (the primary
    // device was already handled by ensure_quicktime_driver_ready above).
    let mut prepared_devs = Vec::new();
    for dev in usb_devs {
        let ios_major: u32 = dev
            .product_version
            .split('.')
            .next()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let needs_filter = match cli.video {
            VideoModeArg::Auto => ios_major < 27,
            VideoModeArg::Quicktime => true,
            _ => false,
        };
        if needs_filter && !inspect_filter_driver_status(Some(&dev.udid)).is_ready() {
            eprintln!(
                "⚠️ {}",
                t!("设备 [{}] 尚未安装/激活 QuickTime 纯 USB 滤镜驱动，已跳过该标签页；请运行 `iscrcpy -s {}` 单独启动并按提示安装驱动。",
                dev.name, dev.udid
                ));
            continue;
        }
        prepared_devs.push(dev);
    }
    if prepared_devs.is_empty() {
        eprintln!("{}", t!("没有已就绪的 USB 设备可显示。"));
        return 1;
    }
    let usb_devs = prepared_devs;

    // Key/mouse mapping profile (CLI path > saved config > built-in FPS defaults).
    let keymap_path = cli
        .keymap
        .clone()
        .or_else(|| app_cfg.keymap_path.as_ref().map(PathBuf::from));
    let keymap_profile = match &keymap_path {
        Some(p) => match KeymapProfile::load(p) {
            Ok(profile) => profile,
            Err(e) => {
                eprintln!("{}", t!("加载键位配置失败（{}）: {}", p.display(), e));
                return 1;
            }
        },
        None => KeymapProfile::builtin_default(),
    };
    let resolved_keymap = match keymap_profile.resolve() {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{}", t!("键位配置无效: {}", e));
            return 1;
        }
    };
    let keymap_enabled = cli.keymap_enable || cli.keymap.is_some() || app_cfg.keymap_enabled;
    let keymap_overlay_visible = if cli.keymap_enable || cli.keymap.is_some() {
        true
    } else {
        app_cfg.keymap_overlay_visible && keymap_enabled
    };

    // USB audio playback defaults OFF so the iPad/iPhone speaker keeps playing (scrcpy parity).
    // Enabled explicitly via `--qt-audio` (or `audio_enabled = true` in config); `--no-audio` wins.
    let audio_enabled = !cli.no_audio && (cli.qt_audio || app_cfg.audio_enabled);
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut device_tabs: Vec<DeviceTab> = Vec::new();
    let mut cfgs: Vec<SessionConfig> = Vec::new();
    let mut resources_list: Vec<(
        String,
        SessionResources,
        Arc<Mutex<Option<ControlHandle>>>,
        Arc<Mutex<Option<std::net::SocketAddr>>>,
        Arc<FrameMailbox>,
    )> = Vec::new();

    for (idx, dev) in usb_devs.iter().enumerate() {
        let resources = match SessionResources::new(
            audio_enabled,
            app_cfg.audio_muted,
            app_cfg.audio_volume,
        ) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("{}", t!("初始化会话资源失败: {}", e));
                return 1;
            }
        };
        if idx == 0 {
            if let Some(path) = &cli.record {
                if let Err(e) = resources.recorder.start(path) {
                    eprintln!("{}", t!("启动 MP4 录制失败: {}", e));
                    return 1;
                }
                println!("{}", t!("已开始 MP4 音画录制: {}", path.display()));
            }
        }
        let (handle, slot) = spawn_control_router(rt);
        let bridge = Arc::new(Mutex::new(None));
        let mailbox = resources.mailbox.clone();
        device_tabs.push(DeviceTab {
            title: dev.name.clone(),
            detail: format!("{} · iOS {}", dev.product_type, dev.product_version),
            mailbox: mailbox.clone(),
            control: handle,
            recorder: resources.recorder.clone(),
            audio: resources.audio_control(),
            transfer: TransferTarget {
                udid: dev.udid.clone(),
                bridge_addr: Arc::clone(&bridge),
            },
        });
        cfgs.push(SessionConfig {
            udid: Some(dev.udid.clone()),
            video_backend: cli.video.into(),
            enable_control: !cli.no_control,
            auto_mount_ddi: true,
            quicktime_audio: cli.qt_audio && !cli.no_audio,
            audio: audio_enabled,
            audio_muted: app_cfg.audio_muted,
            audio_volume: app_cfg.audio_volume,
            auto_mirror,
            enable_usb_preview: false,
            max_fps: cli.max_fps,
            record_path: None,
            ..SessionConfig::default()
        });
        resources_list.push((dev.udid.clone(), resources, slot, bridge, mailbox));
    }

    let reconnect = !cli.no_reconnect && app_cfg.reconnect;
    let mut managers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    for (i, (udid, resources, slot, bridge, mailbox)) in resources_list.into_iter().enumerate() {
        let cfg = cfgs[i].clone();
        let shutdown_task = Arc::clone(&shutdown);
        let thread_name = format!("iscrcpy-mgr-{}", &udid[..udid.len().min(8)]);
        let handle = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mgr_rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(r) => r,
                    Err(e) => {
                        log::error!("[{udid}] {}", t!("创建设备管理运行时失败: {}", e));
                        return;
                    }
                };
                mgr_rt.block_on(supervise_device(
                    udid,
                    cfg,
                    resources,
                    slot,
                    bridge,
                    mailbox,
                    shutdown_task,
                    reconnect,
                ));
            });
        match handle {
            Ok(h) => managers.push(h),
            Err(e) => {
                eprintln!("{}", t!("启动设备管理线程失败: {}", e));
            }
        }
    }

    if usb_devs.len() > 1 {
        println!(
            "{}",
            t!("已发现 {} 台 USB 设备，将在同一窗口以标签页显示（Ctrl+Tab / Ctrl+数字 切换）。",
            usb_devs.len()
            ));
    }

    // Optional XInput gamepad mapping
    let mut gamepad_handle = None;
    if cli.gamepad || app_cfg.gamepad {
        let gp_cfg = resolved_keymap.gamepad.clone();
        let target = device_tabs
            .first()
            .map(|t| t.control.clone())
            .unwrap_or_else(|| {
                let (h, _) = spawn_control_router(rt);
                h
            });
        match iscrcpy_core::gamepad::start_gamepad(target, gp_cfg) {
            Ok(h) => {
                gamepad_handle = Some(h);
                println!("{}", t!("已启用 XInput 手柄映射（左摇杆移动 / 右摇杆视角 / A/B/X/Y 映射 / Start=Home / Back=多任务）"));
            }
            Err(e) => {
                log::warn!("{}", t!("启用手柄映射失败: {}", e));
            }
        }
    }

    // Default initial window is portrait (matches typical iPhone/iPad hand-held orientation);
    // the render window refines exact aspect on first frame. Never auto-restore fullscreen or
    // borderless from config so a plain double-click always opens a normal window with title bar.
    let init_w = app_cfg.window.width.unwrap_or(600).max(420);
    let init_h = app_cfg.window.height.unwrap_or(940).max(432);
    let win_cfg = WindowConfig {
        title: "iScrcpy".into(),
        initial_width: init_w,
        initial_height: init_h,
        initial_x: app_cfg.window.x,
        initial_y: app_cfg.window.y,
        always_on_top: cli.always_on_top || app_cfg.window.always_on_top,
        fullscreen: cli.fullscreen,
        borderless: cli.borderless,
        sharpen: cli.sharpen.unwrap_or(app_cfg.sharpen).clamp(0.0, 1.0),
        show_hud: !cli.no_hud && app_cfg.show_hud,
        keymap: Some(resolved_keymap),
        keymap_enabled,
        keymap_overlay_visible,
        sync_control: cli.sync || app_cfg.sync_control,
        audio_muted: app_cfg.audio_muted,
        audio_volume: app_cfg.audio_volume,
        screenshot_dir: PathBuf::from(app_cfg.screenshot_dir.clone()),
        record_dir: PathBuf::from(app_cfg.record_dir.clone()),
        last_macro_path: app_cfg.last_macro_path.clone().map(PathBuf::from),
        tabs: device_tabs,
        shutdown: Arc::clone(&shutdown),
    };

    println!("{}", t!("窗口快捷键：Alt+H/S/C 主页/多任务/控制中心 · Alt+R 旋转 · Alt+P 截图入剪贴板 · Alt+E 录制 MP4 · Alt+F/F11 全屏 · Alt+G 1:1 · Alt+B 无边框 · Alt+V 静音 · Alt+↑/↓ 音量 · F7 宏录制 · F10 回放宏 · F8/F9 键位映射/叠加层 · Alt+Y 多机同步 · Ctrl+Alt+H 老板键"));

    let exit_res = iscrcpy_render::run_window(win_cfg, rt.handle().clone());
    shutdown.store(true, Ordering::SeqCst);
    let all_stopped = {
        let mut all = true;
        let deadline = Instant::now() + Duration::from_secs(25);
        for h in managers {
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if h.is_finished() {
                if h.join().is_err() {
                    all = false;
                }
            } else {
                all = false;
            }
        }
        all
    };
    drop(gamepad_handle);

    match exit_res {
        Ok(exit) => {
            app_cfg.window.x = Some(exit.x);
            app_cfg.window.y = Some(exit.y);
            app_cfg.window.width = Some(exit.width);
            app_cfg.window.height = Some(exit.height);
            app_cfg.window.always_on_top = exit.always_on_top;
            app_cfg.window.fullscreen = false;
            app_cfg.window.borderless = false;
            app_cfg.sharpen = exit.sharpen;
            app_cfg.audio_muted = exit.audio_muted;
            app_cfg.audio_volume = exit.audio_volume;
            app_cfg.sync_control = exit.sync_control;
            app_cfg.show_hud = exit.show_hud;
            app_cfg.keymap_enabled = exit.keymap_enabled;
            app_cfg.keymap_overlay_visible = exit.keymap_overlay_visible && exit.keymap_enabled;
            if cli.gamepad {
                app_cfg.gamepad = true;
            }
            if let Some(p) = &cli.keymap {
                app_cfg.keymap_path = Some(p.to_string_lossy().into_owned());
            }
            if let Some(p) = exit.last_macro_path {
                app_cfg.last_macro_path = Some(p.to_string_lossy().into_owned());
            }
            if !cli.no_config {
                if let Err(e) = app_cfg.save() {
                    log::warn!("{}", t!("保存配置失败: {}", e));
                }
            }
            if !all_stopped {
                eprintln!("⚠️ {}", t!("部分设备会话未在 20 秒内完成优雅退出，请检查设备 USB 配置。"));
            }
            0
        }
        Err(e) => {
            eprintln!("{}", t!("窗口渲染异常: {}", e));
            1
        }
    }
}
