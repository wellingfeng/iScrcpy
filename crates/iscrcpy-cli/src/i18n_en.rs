//! English translations for `iscrcpy` CLI strings.
//!
//! Keys are the Chinese source literals (clap help texts and `t!(...)` calls in
//! `main.rs`), values are the English equivalents. `{}` placeholders must match
//! the source in count and order.

pub const CLI_EN: &[(&str, &str)] = &[
    // ---- clap command about & arg help ----
    (
        "iScrcpy (iOS Screen Copy) — Windows 原生高速 iOS 纯 USB 投屏与反控工具（零 iOS App / 零 AirPlay / 60 FPS）",
        "iScrcpy (iOS Screen Copy) — fast native pure-USB iOS screen mirroring and control for Windows (zero iOS app / zero AirPlay / 60 FPS)",
    ),
    (
        "指定目标设备 UDID（默认自动选择首台 USB 连接的 iOS 设备）",
        "Target device UDID (defaults to the first USB-connected iOS device)",
    ),
    (
        "界面语言：auto(跟随系统) | zh | en",
        "UI language: auto(follow system) | zh | en",
    ),
    (
        "视频后端：auto(默认纯USB) | quicktime(纯USB 60fps) | coredevice(iOS 27+) | airplay | usb-agent | screenshot",
        "Video backend: auto(pure USB by default) | quicktime(pure USB 60fps) | coredevice(iOS 27+) | airplay | usb-agent | screenshot",
    ),
    (
        "只读投屏，不启用 USB HID 反控",
        "View-only mirroring, disable USB HID control",
    ),
    (
        "开启 USB PCM 音频采集并由 Windows 播放（默认关闭，保留 iPad/iPhone 扬声器发声；开启后 MP4 录制同步收录 AAC）",
        "Enable USB PCM audio capture and playback on Windows (off by default so iPad/iPhone speakers keep playing; MP4 recordings then include AAC)",
    ),
    (
        "AirPlay 模式下自动通过 USB HID 拉起控制中心并点击屏幕镜像连接",
        "In AirPlay mode, automatically open Control Center via USB HID and tap Screen Mirroring",
    ),
    (
        "关闭 AirPlay 模式下启动时自动拉起控制中心连接屏幕镜像",
        "Disable auto-opening Control Center to connect Screen Mirroring in AirPlay mode",
    ),
    (
        "AirPlay 广播名称（仅 `--video airplay` 时生效）",
        "AirPlay broadcast name (only effective with `--video airplay`)",
    ),
    (
        "AirPlay 控制端口（仅 `--video airplay` 时生效）",
        "AirPlay control port (only effective with `--video airplay`)",
    ),
    (
        "手动指定 AirPlay 广播的局域网 IPv4（仅 `--video airplay` 时生效）",
        "Manually set the LAN IPv4 used for AirPlay broadcast (only effective with `--video airplay`)",
    ),
    ("最大协商帧率", "Maximum negotiated frame rate"),
    (
        "启动时自动开始 MP4 录制到指定路径（也可在窗口中按 Alt+E 随时启停 MP4 录制）",
        "Start MP4 recording to the given path on launch (Alt+E in the window also starts/stops MP4 recording)",
    ),
    ("窗口置顶", "Keep the window always on top"),
    (
        "关闭 USB PCM 音频采集与 Windows WASAPI 播放（保留 iOS 设备扬声器发声）",
        "Disable USB PCM audio capture and Windows WASAPI playback (iOS device speakers keep playing)",
    ),
    ("关闭断线自动重连", "Disable automatic reconnect on disconnect"),
    (
        "忽略并禁止保存配置文件（%APPDATA%\\iScrcpy\\config.toml）",
        "Ignore and disable saving the config file (%APPDATA%\\iScrcpy\\config.toml)",
    ),
    ("启动即进入全屏", "Start in fullscreen"),
    (
        "启动即进入纯净无边框模式（适合 OBS 窗口采集）",
        "Start in clean borderless mode (OBS window-capture friendly)",
    ),
    ("AMD CAS 风格锐化强度（0.0~1.0）", "AMD CAS-style sharpening strength (0.0~1.0)"),
    (
        "键鼠映射配置 JSON（不指定时内置 FPS 方案，按 F8 启用/关闭）",
        "Key/mouse mapping config JSON (built-in FPS profile when omitted; toggle with F8)",
    ),
    ("启动即启用键鼠映射", "Enable key/mouse mapping on launch"),
    ("隐藏状态 HUD", "Hide the status HUD"),
    ("启动即开启多设备同步控制", "Enable multi-device sync control on launch"),
    (
        "仅打开单台设备（默认所有 USB 设备以标签页打开）",
        "Open a single device only (all USB devices open as tabs by default)",
    ),
    ("启用手柄映射（XInput → 虚拟触控）", "Enable gamepad mapping (XInput → virtual touch)"),
    ("截屏保存目录（默认 screenshots）", "Screenshot output directory (default: screenshots)"),
    (
        "录屏与宏保存目录（默认 recordings）",
        "Recording and macro output directory (default: recordings)",
    ),
    (
        "禁用启动时缺少纯 USB 滤镜驱动的自动安装提示弹窗（适合无人值守脚本）",
        "Disable the automatic driver-install prompt popup when the pure-USB filter driver is missing (for unattended scripts)",
    ),
    (
        "检测到缺少纯 USB 滤镜驱动时直接发起管理员 UAC 自动安装（跳过确认弹窗）",
        "When the pure-USB filter driver is missing, trigger elevated UAC installation directly (skip the confirmation popup)",
    ),
    ("列出所有已连接的 iOS 设备", "List all connected iOS devices"),
    (
        "查看当前 USB 设备信息、显示参数与 QuickTime 纯 USB 滤镜驱动状态",
        "Show USB device info, display metrics and QuickTime pure-USB filter driver status",
    ),
    (
        "检查、安装或卸载 QuickTime 纯 USB 所需的逐设备 libusb-win32 滤镜驱动",
        "Check, install or uninstall the per-device libusb-win32 filter driver required by QuickTime pure USB",
    ),
    (
        "通过 USB HID 直接向 iOS 设备发送单条控制命令（适合脚本自动化）",
        "Send a single control command to the iOS device over USB HID (for script automation)",
    ),
    (
        "实机自动化测试：验证纯 USB 60 FPS 视频流 + USB 触控反控共存",
        "On-device automation test: verify pure-USB 60 FPS video plus USB touch control coexist",
    ),
    ("连续滚动测速时长（秒）", "Continuous scroll benchmark duration (seconds)"),
    ("等待视频首帧超时（秒）", "Video first-frame wait timeout (seconds)"),
    (
        "保存首帧解码 PNG 截图以供视觉验收",
        "Save the first decoded frame as a PNG for visual acceptance",
    ),
    (
        "打印 Windows 防火墙放行命令（仅 `--video airplay` 模式需要）",
        "Print the Windows Firewall allow command (only needed with `--video airplay`)",
    ),
    (
        "内部专用：在短生命周期隔离子进程中执行安全的 USB 0x40/0x52 配置切换",
        "Internal: run the safe USB 0x40/0x52 configuration switch in a short-lived isolated subprocess",
    ),
    ("操作宏：回放 / 查看 JSON 宏文件", "Action macros: replay / inspect JSON macro files"),
    ("键鼠映射配置工具", "Key/mouse mapping configuration tool"),
    ("通过 USB 上传并安装 .ipa 到设备", "Upload and install an .ipa onto the device over USB"),
    (".ipa 文件路径", "Path to the .ipa file"),
    (
        "内部：无设备合成画面预览（用于界面/渲染冒烟测试）",
        "Internal: synthetic device-less preview (for UI/render smoke tests)",
    ),
    ("回放 JSON 操作宏", "Replay a JSON action macro"),
    ("回放倍速（1.0 为原速）", "Replay speed multiplier (1.0 = original speed)"),
    (
        "循环次数（0 表示无限循环直到 Ctrl+C）",
        "Loop count (0 = loop forever until Ctrl+C)",
    ),
    ("查看宏文件信息", "Show macro file info"),
    ("导出内置 FPS 键鼠映射模板", "Export the built-in FPS key/mouse mapping template"),
    (
        "只读检查 libusb-win32 系统文件与逐设备 UpperFilter 挂载状态",
        "Read-only check of libusb-win32 system files and per-device UpperFilter attachment",
    ),
    (
        "调用管理员提权安装逐设备 libusb-win32 滤镜（不替换 Apple 官方驱动）",
        "Elevate and install the per-device libusb-win32 filter (Apple's official driver is untouched)",
    ),
    (
        "完整卸载逐设备 libusb-win32 滤镜并恢复原厂驱动栈",
        "Fully uninstall the per-device libusb-win32 filter and restore the stock driver stack",
    ),
    ("归一化点击 (0.0..=1.0)", "Normalized tap (0.0..=1.0)"),
    ("归一化拖拽 (0.0..=1.0)", "Normalized drag (0.0..=1.0)"),
    (
        "输入文本（支持中文/Unicode，通过 Pasteboard + Cmd+V 瞬时注入）",
        "Input text (Chinese/Unicode supported, injected instantly via Pasteboard + Cmd+V)",
    ),
    ("返回主屏幕", "Go to the home screen"),
    ("旋转屏幕 90°", "Rotate the screen 90°"),
    ("保存单张原生 PNG 截图", "Save a single native PNG screenshot"),
    ("音量加（Consumer HID）", "Volume up (Consumer HID)"),
    ("音量减（Consumer HID）", "Volume down (Consumer HID)"),
    ("静音切换（Consumer HID）", "Toggle mute (Consumer HID)"),
    ("拉下通知中心", "Open Notification Center"),
    ("按电源键", "Press the power button"),
    ("将图片写入设备剪贴板", "Write an image to the device clipboard"),
    // ---- runtime messages ----
    (
        "未检测到通过 USB 连接的 iPhone / iPad，且当前系统尚未安装 QuickTime 纯 USB 滤镜驱动。\n\n请先使用数据线连接设备并解锁（如弹出「信任此电脑」请点击信任），然后重新启动 iscrcpy.exe，程序会自动检测并引导一键安装驱动。",
        "No iPhone / iPad connected over USB, and the QuickTime pure-USB filter driver is not installed yet.\n\nConnect the device with a cable and unlock it (tap Trust if prompted), then restart iscrcpy.exe; it will detect the device and guide you through the one-click driver installation.",
    ),
    (
        "iScrcpy — 请先连接 iOS 设备",
        "iScrcpy — connect an iOS device first",
    ),
    ("已连接的 Apple USB 设备", "connected Apple USB device"),
    (
        "检测到设备 [{}] 尚未就绪 QuickTime 纯 USB 滤镜驱动：",
        "Device [{}] is not ready for the QuickTime pure-USB filter driver:",
    ),
    (
        "已启用 --auto-install-driver，正在自动启动管理员安装/激活...",
        "--auto-install-driver is enabled, starting elevated install/activation automatically...",
    ),
    (
        "提示：请运行 `iscrcpy driver install` 完成驱动安装与激活（或去掉 --no-driver-prompt）。",
        "Tip: run `iscrcpy driver install` to install and activate the driver (or drop --no-driver-prompt).",
    ),
    (
        "iScrcpy — 需要刷新激活纯 USB 投屏驱动",
        "iScrcpy — refresh and activate the pure-USB mirroring driver",
    ),
    (
        "检测到设备 [{}] 已写入 libusb-win32 逐设备滤镜，但尚未载入当前 USB 实时驱动栈（通常因为 Apple 服务占用导致此前未完成刷新）。\n\n点击「是」将以管理员权限短暂暂停 Apple Mobile Device Service、刷新该 USB 节点使滤镜立即生效，随后自动恢复服务并直接继续启动投屏窗口（无需拔插、无需重新打开程序）。\n\n是否立即激活并继续启动？",
        "Device [{}] already has the libusb-win32 per-device filter written, but it is not loaded in the live USB driver stack yet (usually an earlier refresh was blocked by Apple services).\n\nClick Yes to briefly pause Apple Mobile Device Service with administrator rights, refresh the USB node so the filter takes effect immediately, then resume the service and continue into the mirroring window (no unplug, no restart).\n\nActivate now and continue?",
    ),
    (
        "iScrcpy — 需要安装纯 USB 投屏驱动",
        "iScrcpy — install the pure-USB mirroring driver",
    ),
    (
        "检测到当前设备尚未安装 QuickTime 纯 USB 滤镜驱动：\n设备：{}\n\n缺失项：\n{}\n\n说明：安装程序仅向当前 Apple USB 设备挂载逐设备 libusb-win32 滤镜，不替换 Apple 官方驱动，可随时通过 `iscrcpy driver uninstall` 完整卸载。\n安装完成后将自动生效并直接继续启动纯 USB 60 FPS 投屏与反控窗口（无需退出重开）。\n\n是否立即以管理员权限自动安装驱动并继续启动？",
        "The QuickTime pure-USB filter driver is not installed for the current device:\nDevice: {}\n\nMissing:\n{}\n\nNote: the installer only attaches the per-device libusb-win32 filter to this Apple USB device; Apple's official driver is untouched and you can fully remove it anytime with `iscrcpy driver uninstall`.\nAfter installation it takes effect immediately and continues into the pure-USB 60 FPS mirroring and control window (no restart needed).\n\nInstall the driver now with administrator rights and continue?",
    ),
    (
        "是否立即以管理员权限自动安装/激活逐设备 USB 滤镜驱动并继续？[Y/n]: ",
        "Install/activate the per-device USB filter driver with administrator rights and continue now? [Y/n]: ",
    ),
    (
        "当前处于非交互终端，未自动弹窗。请运行 `iscrcpy driver install` 完成安装，或添加 `--auto-install-driver`。",
        "Running in a non-interactive terminal, no dialog shown. Run `iscrcpy driver install` to install, or add `--auto-install-driver`.",
    ),
    (
        "已取消自动安装。如需稍后手动安装，请运行：iscrcpy driver install",
        "Automatic installation cancelled. To install manually later, run: iscrcpy driver install",
    ),
    (
        "未找到驱动安装脚本 scripts\\install-usb-filter.ps1，请确认 drivers 与 scripts 目录完整。",
        "Driver install script scripts\\install-usb-filter.ps1 not found; make sure the drivers and scripts folders are intact.",
    ),
    (
        "iScrcpy — 缺少驱动安装脚本",
        "iScrcpy — missing driver install script",
    ),
    (
        "正在请求管理员权限（UAC）安装逐设备 USB 滤镜驱动，请在系统弹窗中点击「是」...",
        "Requesting administrator rights (UAC) to install the per-device USB filter driver; click Yes in the system prompt...",
    ),
    (
        "启动驱动安装程序失败：{}",
        "Failed to start the driver installer: {}",
    ),
    (
        "iScrcpy — 驱动安装失败",
        "iScrcpy — driver installation failed",
    ),
    (
        "已取消管理员权限（UAC）授权，纯 USB 滤镜驱动尚未安装。\n\n下次启动 iscrcpy.exe 时可再次自动安装，或在命令行执行：iscrcpy driver install",
        "Administrator (UAC) authorization was cancelled; the pure-USB filter driver is not installed.\n\nIt can be installed automatically the next time iscrcpy.exe starts, or manually via: iscrcpy driver install",
    ),
    (
        "iScrcpy — 已取消驱动安装",
        "iScrcpy — driver installation cancelled",
    ),
    (
        "逐设备 USB 滤镜驱动安装失败（退出码 {}）。请确认设备已通过 USB 连接并解锁后重试。",
        "Per-device USB filter driver installation failed (exit code {}). Make sure the device is connected over USB and unlocked, then retry.",
    ),
    (
        "逐设备 USB 滤镜驱动安装失败（退出码 {}）：\n\n{}",
        "Per-device USB filter driver installation failed (exit code {}):\n\n{}",
    ),
    (
        "✅ 驱动安装完成，正在等待 USB 设备重新枚举并验证滤镜生效...",
        "✅ Driver installed; waiting for the USB device to re-enumerate and verifying the filter...",
    ),
    (
        "✅ 纯 USB 60 FPS 滤镜驱动已实时生效，直接继续启动投屏与反控窗口...",
        "✅ Pure-USB 60 FPS filter driver is live; continuing into the mirroring and control window...",
    ),
    (
        "iScrcpy — 请重新插拔数据线以继续启动",
        "iScrcpy — reconnect the cable to continue",
    ),
    (
        "逐设备 USB 滤镜驱动已写入，但其它程序占用了该 USB 接口导致未能自动完成节点重载。\n\n请拔下并重新插上 iPad / iPhone 数据线（保持设备亮屏解锁），插回后点击「是(Y)」直接继续启动；\n点击「否(N)」取消启动。",
        "The per-device USB filter driver was written, but another program holds the USB interface so the node could not be reloaded automatically.\n\nUnplug and replug the iPad / iPhone cable (keep the device awake and unlocked), then click Yes to continue launching; click No to cancel.",
    ),
    (
        "✅ 重新插拔后滤镜已生效，直接继续启动纯 USB 60 FPS 投屏...",
        "✅ Filter active after replug; continuing into pure-USB 60 FPS mirroring...",
    ),
    (
        "驱动已写入注册表，但当前 USB 会话尚未完成滤镜加载。请重新拔插一次设备数据线后再次启动 iscrcpy.exe。",
        "The driver is written to the registry, but the filter is not loaded in the current USB session. Replug the device cable once and start iscrcpy.exe again.",
    ),
    ("✅ 已安装", "✅ Installed"),
    ("❌ 缺失", "❌ Missing"),
    ("✅ 已注册", "✅ Registered"),
    (
        "libusb0 内核服务 (Services)   : {}",
        "libusb0 kernel service (Services): {}",
    ),
    (
        "Apple 复合父设备 InstanceId   : {} ({})",
        "Apple composite parent InstanceId: {} ({})",
    ),
    (
        "父设备驱动服务                : {}",
        "Parent device driver service    : {}",
    ),
    (
        "实时驱动栈 (Device_Stack)     : {} ({})",
        "Live driver stack (Device_Stack): {} ({})",
    ),
    (
        "QuickTime 纯 USB 投屏状态     : {}",
        "QuickTime pure-USB mirroring    : {}",
    ),
    ("<未检测到>", "<not detected>"),
    ("在线", "online"),
    ("未连接/离线", "not connected / offline"),
    ("<未知>", "<unknown>"),
    ("<空>", "<empty>"),
    ("<未在线/未获取>", "<not online / unavailable>"),
    ("✅ libusb0 已载入", "✅ libusb0 loaded"),
    ("❌ libusb0 未载入（需刷新设备节点）", "❌ libusb0 not loaded (refresh the device node)"),
    ("设备未在线", "device not online"),
    (
        "✅ 就绪（免 AirPlay，60 FPS 纯 USB 投屏与反控可用）",
        "✅ Ready (no AirPlay; 60 FPS pure-USB mirroring and control available)",
    ),
    (
        "⚠️ 未就绪（直接启动 iscrcpy.exe 可自动提示安装，或运行 `iscrcpy driver install`）",
        "⚠️ Not ready (launch iscrcpy.exe for an automatic install prompt, or run `iscrcpy driver install`)",
    ),
    (
        "未找到脚本 scripts/{}",
        "Script not found: scripts/{}",
    ),
    (
        "已取消管理员权限（UAC）授权。",
        "Administrator (UAC) authorization cancelled.",
    ),
    (
        "驱动操作脚本执行失败（退出码 {}）",
        "Driver script failed (exit code {})",
    ),
    (
        "启动 PowerShell 脚本失败: {}",
        "Failed to launch the PowerShell script: {}",
    ),
    ("未检测到已连接的 iOS 设备。", "No connected iOS devices detected."),
    ("错误: {}", "Error: {}"),
    (
        "设备名称       : {} ({})",
        "Device name     : {} ({})",
    ),
    (
        "系统版本       : iOS {} ({})",
        "OS version      : iOS {} ({})",
    ),
    (
        "屏幕参数       : {}x{} (原生 {}x{}, {}Hz, 方向={})",
        "Screen metrics  : {}x{} (native {}x{}, {}Hz, orientation={})",
    ),
    (
        "USB HID 控制   : {}",
        "USB HID control : {}",
    ),
    ("✅ 可用 (免App/免签名)", "✅ Available (no app / no signing)"),
    ("❌ 未就绪", "❌ Not ready"),
    (
        "双向剪贴板     : {}",
        "Two-way clipboard: {}",
    ),
    ("✅ 可用", "✅ Available"),
    (
        "硬件旋转控制   : {}",
        "HW rotation     : {}",
    ),
    (
        "QuickTime 滤镜 : {}",
        "QuickTime filter: {}",
    ),
    (
        "✅ 已安装（纯 USB 60 FPS，零 AirPlay）",
        "✅ Installed (pure USB 60 FPS, zero AirPlay)",
    ),
    (
        "⚠️ 未安装（运行 `iscrcpy driver install` 一次性开启纯 USB 60 FPS）",
        "⚠️ Not installed (run `iscrcpy driver install` once to enable pure USB 60 FPS)",
    ),
    (
        "默认视频通道   : {}",
        "Default video   : {}",
    ),
    (
        "CoreDevice DisplayStream (纯 USB HEVC 60 FPS)",
        "CoreDevice DisplayStream (pure USB HEVC 60 FPS)",
    ),
    (
        "QuickTime 纯 USB (0xFF/0x2A, Valeria=true, 60 FPS, 零 AirPlay)",
        "QuickTime pure USB (0xFF/0x2A, Valeria=true, 60 FPS, zero AirPlay)",
    ),
    ("连接设备失败: {}", "Failed to connect to the device: {}"),
    ("写入截图失败: {}", "Failed to write the screenshot: {}"),
    ("已保存截图 {} ({} 字节)", "Screenshot saved: {} ({} bytes)"),
    ("截屏失败: {}", "Screenshot failed: {}"),
    ("连接 USB HID 控制器失败: {}", "Failed to connect the USB HID controller: {}"),
    ("读取图片失败: {}", "Failed to read the image: {}"),
    ("控制指令执行成功", "Control command executed successfully"),
    ("控制指令执行失败: {}", "Control command failed: {}"),
    (
        "正在连接设备并启动纯 USB 实机基准测试...",
        "Connecting to the device and starting the pure-USB on-device benchmark...",
    ),
    ("启动会话失败: {}", "Failed to start the session: {}"),
    (
        "设备: {} ({}, iOS {}) | 视频后端: {} | USB HID 控制: {}",
        "Device: {} ({}, iOS {}) | video backend: {} | USB HID control: {}",
    ),
    ("已连接", "connected"),
    ("未启用", "disabled"),
    (
        "收到 Ctrl+C，正在优雅退出并恢复 USB 配置...",
        "Ctrl+C received; shutting down gracefully and restoring USB configuration...",
    ),
    (
        "等待首帧超时 ({}s)。请确认设备已解锁亮屏；若尚未安装 USB 滤镜驱动，请运行 `iscrcpy driver install`。",
        "First-frame wait timed out ({}s). Make sure the device is unlocked and its screen is on; if the USB filter driver is not installed, run `iscrcpy driver install`.",
    ),
    (
        "已保存解码首帧 PNG: {} ({}x{}, {})",
        "First decoded frame saved as PNG: {} ({}x{}, {})",
    ),
    ("保存首帧 PNG 失败: {}", "Failed to save the first-frame PNG: {}"),
    (
        "首帧已解码！开始 {}s 连续 USB 触控滚动 + 帧率/解码压测...",
        "First frame decoded! Running {}s of continuous USB touch scrolling + frame-rate/decode stress...",
    ),
    ("=== 实机验收结果 ===", "=== On-device acceptance results ==="),
    ("视频后端    : {}", "Video backend : {}"),
    ("解码分辨率  : {}x{}", "Decoded size  : {}x{}"),
    ("测试时长    : {:.2}s", "Duration      : {:.2}s"),
    ("编码帧数    : {} ({:.1} FPS)", "Encoded frames: {} ({:.1} FPS)"),
    ("硬解输出帧  : {} ({:.1} FPS)", "Decoded frames: {} ({:.1} FPS)"),
    ("平均码率    : {:.2} Mbps", "Avg bitrate   : {:.2} Mbps"),
    (
        "USB 控制测试: 发送 {} 次连续滑动",
        "USB control  : {} consecutive swipes sent",
    ),
    ("25 FPS 达标 : {}", "25 FPS pass   : {}"),
    ("✅ PASS", "✅ PASS"),
    ("⚠️ BELOW 25 FPS", "⚠️ BELOW 25 FPS"),
    (
        "提示：默认 QuickTime 纯 USB 模式完全无需防火墙放行。仅在使用 `--video airplay` 时执行：",
        "Tip: the default QuickTime pure-USB mode needs no firewall rules at all. Only run this when using `--video airplay`:",
    ),
    ("宏文件      : {}", "Macro file    : {}"),
    ("版本        : {}", "Version       : {}"),
    ("名称        : {}", "Name          : {}"),
    ("<未命名>", "<unnamed>"),
    ("事件数      : {}", "Events        : {}"),
    ("总时长(等待): {} ms", "Total (waits) : {} ms"),
    ("读取宏失败: {}", "Failed to read the macro: {}"),
    (
        "开始回放 {}（{} 事件，{}x 速度，循环 {} 次，Ctrl+C 停止）...",
        "Replaying {} ({} events, {}x speed, {} loop(s), Ctrl+C to stop)...",
    ),
    ("无限", "infinite"),
    ("宏回放完成", "Macro replay finished"),
    ("宏回放失败: {}", "Macro replay failed: {}"),
    (
        "已写入内置键位模板: {}",
        "Built-in keymap template written: {}",
    ),
    ("写入键位模板失败: {}", "Failed to write the keymap template: {}"),
    (
        "未检测到 USB 连接的 iOS 设备",
        "No USB-connected iOS devices detected",
    ),
    ("枚举设备失败: {}", "Failed to enumerate devices: {}"),
    (
        "正在上传并安装 {} 到 {} ...",
        "Uploading and installing {} to {} ...",
    ),
    (
        "IPA 安装成功（设备临时路径 {}）",
        "IPA installed successfully (device temp path {})",
    ),
    ("IPA 安装失败: {}", "IPA installation failed: {}"),
    ("创建帧邮箱失败: {}", "Failed to create the frame mailbox: {}"),
    ("启动演示帧线程失败: {}", "Failed to start the demo frame thread: {}"),
    (
        "iScrcpy 内部 UI 测试（非真机）",
        "iScrcpy internal UI test (not a real device)",
    ),
    ("内部 UI 测试（非真机）", "Internal UI test (not a real device)"),
    (
        "Synthetic NV12 · 合成测试画面，非 iPad 屏幕",
        "Synthetic NV12 · synthetic test pattern, not an iPad screen",
    ),
    ("预览窗口失败: {}", "Preview window failed: {}"),
    ("会话已连接", "session connected"),
    ("启动会话失败: {}", "failed to start the session: {}"),
    ("收到手动重连请求", "manual reconnect request received"),
    (
        "检测到连接中断（{}），准备自动重连",
        "connection lost ({}), preparing automatic reconnect",
    ),
    (
        "检测到上次会话遗留的 QuickTime USB 配置 {}，正在先恢复正常 USB 枚举...",
        "Stale QuickTime USB configuration {} from a previous session detected; restoring normal USB enumeration first...",
    ),
    ("枚举设备失败: {}", "failed to enumerate devices: {}"),
    (
        "iScrcpy — 启动失败",
        "iScrcpy — startup failed",
    ),
    (
        "枚举 USB 设备失败：\n\n{}",
        "Failed to enumerate USB devices:\n\n{}",
    ),
    (
        "未检测到 USB 连接的 iOS 设备，请确认数据线已连接并解锁设备。",
        "No USB-connected iOS devices detected; check the cable and unlock the device.",
    ),
    (
        "iScrcpy — 未检测到设备",
        "iScrcpy — no device detected",
    ),
    (
        "未检测到通过 USB 连接的 iPhone / iPad。\n\n请连接数据线并解锁设备（如弹出「信任此电脑」请点击信任）后重试。",
        "No iPhone / iPad connected over USB.\n\nConnect the cable and unlock the device (tap Trust if prompted), then retry.",
    ),
    (
        "设备 [{}] 尚未安装/激活 QuickTime 纯 USB 滤镜驱动，已跳过该标签页；请运行 `iscrcpy -s {}` 单独启动并按提示安装驱动。",
        "Device [{}] does not have the QuickTime pure-USB filter driver installed/activated; tab skipped. Run `iscrcpy -s {}` to start it alone and follow the prompts to install the driver.",
    ),
    ("没有已就绪的 USB 设备可显示。", "No ready USB devices to display."),
    (
        "加载键位配置失败（{}）: {}",
        "Failed to load the keymap config ({}): {}",
    ),
    ("键位配置无效: {}", "Invalid keymap config: {}"),
    ("初始化会话资源失败: {}", "Failed to initialize session resources: {}"),
    ("启动 MP4 录制失败: {}", "Failed to start MP4 recording: {}"),
    ("已开始 MP4 音画录制: {}", "MP4 recording started: {}"),
    (
        "创建设备管理运行时失败: {}",
        "failed to create the device manager runtime: {}",
    ),
    ("启动设备管理线程失败: {}", "Failed to start the device manager thread: {}"),
    (
        "已发现 {} 台 USB 设备，将在同一窗口以标签页显示（Ctrl+Tab / Ctrl+数字 切换）。",
        "{} USB devices found; they will open as tabs in one window (Ctrl+Tab / Ctrl+number to switch).",
    ),
    (
        "已启用 XInput 手柄映射（左摇杆移动 / 右摇杆视角 / A/B/X/Y 映射 / Start=Home / Back=多任务）",
        "XInput gamepad mapping enabled (left stick move / right stick look / A/B/X/Y mapped / Start=Home / Back=App Switcher)",
    ),
    ("启用手柄映射失败: {}", "failed to enable gamepad mapping: {}"),
    (
        "窗口快捷键：Alt+H/S/C 主页/多任务/控制中心 · Alt+R 旋转 · Alt+P 截图入剪贴板 · Alt+E 录制 MP4 · Alt+F/F11 全屏 · Alt+G 1:1 · Alt+B 无边框 · Alt+V 静音 · Alt+↑/↓ 音量 · F7 宏录制 · F10 回放宏 · F8/F9 键位映射/叠加层 · Alt+Y 多机同步 · Ctrl+Alt+H 老板键",
        "Window shortcuts: Alt+H/S/C Home/Switcher/Control Center · Alt+R rotate · Alt+P screenshot to clipboard · Alt+E record MP4 · Alt+F/F11 fullscreen · Alt+G 1:1 · Alt+B borderless · Alt+V mute · Alt+↑/↓ volume · F7 record macro · F10 replay macro · F8/F9 keymap/overlay · Alt+Y multi-device sync · Ctrl+Alt+H boss key",
    ),
    ("保存配置失败: {}", "failed to save config: {}"),
    (
        "部分设备会话未在 20 秒内完成优雅退出，请检查设备 USB 配置。",
        "Some device sessions did not shut down gracefully within 20 seconds; check the device USB configuration.",
    ),
    ("窗口渲染异常: {}", "Window render error: {}"),
];
