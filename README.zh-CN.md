# iScrcpy (iOS Screen Copy)

[English](README.md) | 简体中文

Windows 原生、**零 iOS App、免签名、免 Mac** 的 iOS / iPadOS 纯 USB 60 FPS 实时投屏与高速反控工具及开源 SDK（Rust + C ABI），设计目标类比 Android [scrcpy](https://github.com/genymobile/scrcpy)。

## 演示预览

> 以下演示为 Windows 11 真机 USB 直连 iPad 实录，已对设备名称及桌面相册/定位等敏感信息做模糊脱敏处理。

![iScrcpy (iOS Screen Copy) 纯 USB 实时投屏与 iPad 反控演示](docs/assets/demo.gif)

---

## 核心特性

- **零 iOS App / 免签名 / 100% 画面一致**：无需在 iPhone/iPad 安装 WebDriverAgent 或自签 App，无需 Mac，不替换 Apple 官方 USB 驱动，无需 `wintun`。
- **纯 USB 60 FPS 视频管线（默认零 AirPlay）**：
  - **iOS 27.0+**：自动启用原生纯 USB `CoreDevice DisplayStream`（HEVC RTP 经用户态 IPv6 UDP 隧道）。
  - **iOS 17–26（默认主力）**：纯 Rust **QuickTime USB (`0xFF/0x2A`, `Valeria=true`)** 硬件 H.264 60 FPS 流——完全不走 AirPlay，播放 B 站 / YouTube 等视频时设备与电脑画面 100% 同步，不会触发「此视频正在 AirPlay 设备上播放」或退出断流（需一次性挂载逐设备 `libusb-win32` 滤镜驱动）。
  - **可选 AirPlay 镜像 (`--video airplay`)**：仅手动指定时启用，支持原生 Windows Bonjour 定向物理网卡广播与自动连屏。
  - **离线扩展与兜底**：内置 `usb-agent`（ReplayKit 经 `usbmux` TCP 推流）及纯 USB `DVT / ScreenCapture` 截屏流。
- **纯 USB 极速反控（<5ms）**：基于 Apple CoreDevice 用户态 RSD 隧道与 `UniversalHidService`（`dtuhidd`），原生支持 **5 指多点触控、实时跟手拖拽、原生边缘手势（底部 Home 条上滑、右上角下拉控制中心）、滚轮惯性滑动、双指捏合缩放、虚拟 USB 硬件键盘、双向剪贴板（支持中文/Unicode 瞬时粘贴）以及 90° 旋转**；QuickTime 隐藏配置下内置纯 Rust `0xFE` USBMux 共存桥，保证单根数据线同时承载 60 FPS 视频与反控。
- **Windows 原生低延迟渲染管线**：Media Foundation `CODECAPI_AVLowLatencyMode` 硬件 H.264/HEVC 解码直出 NV12 → Direct3D 11 HLSL GPU 着色器渲染 + **1-slot 最新帧覆写邮箱**，杜绝帧队列积压。
- **USB PCM 音频实时播放（可选 `--qt-audio`）**：默认不抢占音频，iPad/iPhone 扬声器照常发声；加 `--qt-audio` 后将 QuickTime 纯 USB `EAT!` 音频包解析为 48 kHz / 16-bit 立体声 LPCM 经 **Windows WASAPI** 低延迟播放，并支持运行时静音与音量调节。
- **MP4 音画合流热录屏**：纯 Rust MP4 封装（`avcC`/`hvcC` + Media Foundation AAC-LC 编码），录制中随时开始/停止，自动写 `moov`，支持方向矩阵与视频参数变化自动分段。
- **MuMu 风格暗黑窄顶栏 + 多设备标签页**：36px 自绘一体化暗色顶栏、设备 Tab（在线/录制/静音状态）、高频快捷按钮与 `...` 折叠菜单、状态 HUD 与 Toast；多台 USB iOS 设备以标签页同窗管理，支持 **多机同步控制**。
- **游戏级交互**：光标中心滚轮/捏合、`Ctrl+拖动` 双指缩放旋转、`Shift+拖动` 双指平移、双击黑边自适应窗口、1:1 像素、全屏、OBS 友好的纯净无边框采集模式；可视化 **键鼠映射**（WASD 摇杆 + 鼠标视角 + 映射点击/长按）与内置 FPS 键位方案；XInput 手柄映射。
- **桌面级体验**：断线自动重连、`config.toml` 配置持久化、截图直进 Windows 剪贴板并保存 PNG、拖放 `.ipa` 安装 / 拖图片写入设备剪贴板、JSON 操作宏录制与回放、全局老板键（`Ctrl+Alt+H` 一键隐藏并静音）。
- **可嵌入开源 SDK（Rust + C ABI）**：同时产出 Rust crate 与 `iscrcpy_core.dll`（配标准 C 头文件 [`bindings/include/iscrcpy.h`](bindings/include/iscrcpy.h) 与 Python `ctypes` 示例），便于 C++ / C# / Python / Electron / Tauri 集成。
- **中英双语界面**：窗口 UI、CLI 帮助与提示支持中文 / English，默认跟随系统语言自动选择，可用 `--lang zh|en` 或环境变量 `ISCRCPY_LANG` 覆盖。

---

## 快速开始

### 环境要求

1. **系统**：Windows 10 / 11（x64）。
2. **Apple USB 驱动**：系统已安装 Apple Mobile Device Service（安装 iTunes / Apple Devices 即可）。
3. **iOS / iPadOS 设备**：USB 连接电脑、解锁并信任此电脑，并在 **设置 → 隐私与安全性 → 开发者模式** 中开启开发者模式。
4. **逐设备 USB 滤镜驱动（首次自动引导）**：直接启动 `iscrcpy.exe` 时会自动检测当前 Apple 设备的 `libusb-win32` 逐设备滤镜状态，未安装时弹窗一键请求 UAC 管理员提权安装（仅向目标 Apple 复合父设备写入 `UpperFilters`，不替换原厂驱动），安装完成后自动继续投屏。也可手动管理：
   ```powershell
   .\target\release\iscrcpy.exe driver status      # 查看驱动与实时栈状态
   .\target\release\iscrcpy.exe driver install     # 手动提权安装逐设备滤镜
   .\target\release\iscrcpy.exe driver uninstall   # 一键卸载并恢复原厂驱动
   ```

### 下载预编译包

可直接到 [GitHub Releases](https://github.com/wellingfeng/iScrcpy/releases) 下载最新构建：

- `latest` Release：每次推送到 `main` 或手动运行 `Build Windows EXE` 工作流后自动构建并更新发布，包含：
  - `iscrcpy-windows-x86_64.zip`（推荐）：完整便携包，解压后保持目录结构直接运行其中的 `iscrcpy.exe` 即可（内含 `iscrcpy_core.dll`、`scripts/` 驱动安装卸载脚本与 `drivers/libusb-win32/` 驱动文件，缺驱动时一键提权安装功能依赖这些相对目录）。
  - `iscrcpy.exe`：单独的主程序文件（不含驱动脚本时无法使用自动安装滤镜功能）。
- 推送 `v*` 格式的标签（如 `git tag v0.1.0 && git push origin v0.1.0`）会自动创建对应的正式版本 Release，同样附带上述 zip 与单文件 exe。

推送到其它分支或向 `main` 提交 PR 也会触发 `windows-latest` 构建，并在对应 Actions 运行页面上传 30 天有效的 Artifacts（`iscrcpy-windows-x86_64` 与 `iscrcpy-exe-standalone`），不更新 Releases。

### 从源码构建

需要已安装 [Rust 工具链](https://rustup.rs/)（MSVC target）：

```powershell
cargo build --release
```

主要构建产物：
- 命令行与 D3D11 投屏客户端：`target\release\iscrcpy.exe`
- 动态链接库（C ABI）：`target\release\iscrcpy_core.dll`

---

## 常用命令

```powershell
# 1. 查看已连接的 USB iOS 设备与详细能力状态
.\target\release\iscrcpy.exe devices
.\target\release\iscrcpy.exe info

# 2. 启动实时投屏 + USB 反控窗口（默认纯 USB 60 FPS）
.\target\release\iscrcpy.exe
.\target\release\iscrcpy.exe --always-on-top        # 窗口置顶
.\target\release\iscrcpy.exe --no-driver-prompt     # 无人值守模式禁用驱动弹窗
.\target\release\iscrcpy.exe --auto-install-driver  # 缺驱动时跳过确认直接提权安装

# 3. MP4 音画合流录屏（录制中可按 Alt+E / 顶栏录制按钮热启停）
.\target\release\iscrcpy.exe --record recordings\demo.mp4

# 3.1 透明度/全屏/无边框/键鼠映射/多设备同步
.\target\release\iscrcpy.exe --fullscreen --sharpen 0.45
.\target\release\iscrcpy.exe --borderless                 # OBS 窗口采集友好
.\target\release\iscrcpy.exe --keymap profiles\fps.json --keymap-enable
.\target\release\iscrcpy.exe --sync                       # 多台 USB 设备同窗标签页 + 同步控制
.\target\release\iscrcpy.exe --qt-audio                  # 开启 USB 音频到电脑播放（默认关闭，iPad 扬声器发声）
.\target\release\iscrcpy.exe --gamepad                    # XInput 手柄映射
.\target\release\iscrcpy.exe --no-reconnect --no-config   # 关闭自动重连 / 不读写配置

# 4. 仅查看（禁用反控）或手动指定视频后端
.\target\release\iscrcpy.exe --no-control
.\target\release\iscrcpy.exe --video quicktime
.\target\release\iscrcpy.exe --video airplay        # 可选局域网 AirPlay 镜像
.\target\release\iscrcpy.exe --video screenshot     # 纯 USB 截屏兜底模式

# 5. 脚本化 USB 控制（毫秒级执行，适合自动化测试）
.\target\release\iscrcpy.exe control tap 0.5 0.5
.\target\release\iscrcpy.exe control drag 0.5 0.7 0.5 0.3
.\target\release\iscrcpy.exe control text "你好 iScrcpy"
.\target\release\iscrcpy.exe control home
.\target\release\iscrcpy.exe control rotate
.\target\release\iscrcpy.exe control screenshot shot.png
.\target\release\iscrcpy.exe control volume-up            # 音量加（volume-down / volume-mute）
.\target\release\iscrcpy.exe control notification         # 通知中心
.\target\release\iscrcpy.exe control power                # 电源键
.\target\release\iscrcpy.exe control clipboard-image pic.png

# 5.1 操作宏 / 键位模板 / IPA 安装
.\target\release\iscrcpy.exe keymap init profiles\fps.json
.\target\release\iscrcpy.exe macro info recordings\macros\macro_xxx.json
.\target\release\iscrcpy.exe macro replay recordings\macros\macro_xxx.json --speed 1.5 --loops 3
.\target\release\iscrcpy.exe install app.ipa

# 6. 实机自动化验收（连续 USB 拖拽 + 帧率/硬解/码率基准测试）
.\target\release\iscrcpy.exe bench --duration 5 --save-frame first_frame.png
```

---

## 窗口交互与快捷键

| 操作 / 快捷键 | 功能 |
| :--- | :--- |
| 左键点击 / 按住拖动 | 单指触控、跟手拖拽与原生边缘手势（底部 Home 条上滑 / 右上角下拉控制中心） |
| 鼠标滚轮 | 惯性上下滑动 |
| `Ctrl + 滚轮` | 双指捏合缩放 |
| `Shift + 滚轮` | 双指横向滑动 |
| `Ctrl + 左键拖动` | 双指捏合缩放 + 旋转（以按下点为中心） |
| `Shift + 左键拖动` | 双指同向平行拖动 |
| 双击视频黑边 | 自动调整窗口到当前画面比例（去黑边） |
| 右键 | 返回主屏幕（Home / `Cmd+H`） |
| 中键 | 多任务切换器（App Switcher） |
| 键盘直接输入 | 透传至虚拟 USB 硬件键盘（`mainKeyboard`） |
| `Ctrl + V` | 将 Windows 剪贴板（含中文 / Emoji）同步至 iOS 并粘贴 |
| `Ctrl + C` | 复制 iOS 选中文本并同步回 Windows 剪贴板 |
| `Alt + H` | 主屏幕（Home） |
| `Alt + S` | 多任务切换器 |
| `Alt + C` | 控制中心 |
| `Alt + R` / `Ctrl + Shift + R` | 顺时针旋转屏幕 90°（`Alt + R` 被其他程序全局占用时可用备用键 `Ctrl + Shift + R`） |
| `Alt + M` | 通过 USB HID 自动连接 AirPlay 屏幕镜像 |
| `Alt + P` | 截图保存 PNG **并复制到 Windows 剪贴板** |
| `Alt + L` | 锁屏 |
| `Alt + F` / `F11` | 全屏 / 退出全屏 |
| `Alt + G` | 1:1 原始像素 / 自适应切换 |
| `Alt + B` | 纯净无边框采集模式（隐藏顶栏，适合 OBS 窗口采集） |
| `Alt + E` | 开始 / 停止 MP4 音画录制 |
| `Alt + V` | 静音 / 取消静音（开启 `--qt-audio` 时控制电脑播放，否则发送 iPad 静音键） |
| `Alt + ↑` / `Alt + ↓` | 音量加 / 减 |
| `Alt + Y` | 多设备同步控制开关 |
| `F7` | 开始 / 结束操作宏录制（保存 JSON 到 `recordings/macros/`） |
| `F10` | 回放上次操作宏 |
| `F8` / `F9` | 键鼠映射开关 / 键位叠加层显示开关 |
| `Ctrl + Tab` / `Ctrl + 1..9` | 多设备标签页切换 |
| `Ctrl + Alt + H` | 全局老板键：隐藏窗口并静音，再按恢复 |

### 键鼠映射配置（JSON）

`iscrcpy keymap init profiles\fps.json` 会生成内置 FPS 方案模板，支持 `tap`（点击）、`hold`（长按）、`stick`（WASD 摇杆）、`look`（鼠标右键/指定键相对视角）四种绑定以及 `gamepad` 配置：

```json
{
  "name": "内置 FPS 方案",
  "opacity": 0.55,
  "show_overlay": true,
  "bindings": [
    { "type": "stick", "center": [0.16, 0.78], "radius": 0.14,
      "up": "KeyW", "down": "KeyS", "left": "KeyA", "right": "KeyD" },
    { "type": "look", "x": 0.72, "y": 0.5, "mouse_button": "right", "sensitivity": 1.0 },
    { "type": "tap", "key": "Space", "x": 0.86, "y": 0.82 },
    { "type": "hold", "key": "KeyE", "x": 0.72, "y": 0.64 }
  ],
  "gamepad": { "enabled": true, "buttons": { "a": [0.86, 0.82], "b": [0.80, 0.74] } }
}
```

### 配置文件

窗口位置/大小、置顶、全屏、无边框、锐化、静音、音量、HUD、同步控制、键位路径与上次宏路径会自动保存到 `%APPDATA%\iScrcpy\config.toml`；启动参数可临时覆盖，`--no-config` 可完全禁用读写。

> 说明：OBS 采集请使用「窗口采集」配合 `Alt+B` 纯净无边框模式；Windows 虚拟摄像头输出暂未内置（避免引入需要注册的 COM 驱动组件）。

---

## SDK 集成（C / Python / Rust）

编译后可直接通过 `target\release\iscrcpy_core.dll` 与 [`bindings/include/iscrcpy.h`](bindings/include/iscrcpy.h) 在外部语言中嵌入投屏帧采集与 USB 反控。运行内置 Python `ctypes` 示例：

```powershell
python bindings\python\example_control.py
```

Rust 项目可直接依赖工作区内的 `crates/iscrcpy-core`，通过 `Session::start(SessionConfig::default())` 获取 `FrameMailbox` 与 `ControlHandle`。

---

## 仓库结构

| 目录 / 文件 | 说明 |
| :--- | :--- |
| `crates/iscrcpy-core` | 核心 SDK（USB RSD 用户态隧道、CoreDevice HID/键盘/剪贴板/旋转、多级视频管线、Media Foundation 硬解、C ABI 导出） |
| `crates/iscrcpy-render` | Windows 原生 Direct3D 11 零拷贝 NV12 → BGRA 着色器与交互窗口 |
| `crates/iscrcpy-cli` | `iscrcpy` 命令行入口与驱动检测引导 |
| `bindings/` | C 头文件 [`iscrcpy.h`](bindings/include/iscrcpy.h) 与 Python 示例 [`example_control.py`](bindings/python/example_control.py) |
| `drivers/libusb-win32/` | 内置已签名 `libusb-win32` 1.2.6.0 逐设备滤镜驱动组件（LGPL） |
| `scripts/` | 逐设备 USB 滤镜安装与卸载脚本（含 SHA-256 校验与回滚） |
| `agent-ios/` | 可选的离线纯 USB ReplayKit 录屏扩展源码与构建脚本 |
| `docs/ARCHITECTURE.md` | 协议实测记录与防蓝屏低延迟架构说明 |
| `docs/assets/` | README 演示动图（已做敏感信息模糊脱敏） |

---

## 许可证

本项目采用 **GPL-3.0-or-later** 许可证（见 [`LICENSE`](LICENSE) 与 `Cargo.toml`）。`drivers/libusb-win32/` 目录下随附的 `libusb-win32` 组件遵循其自带的 LGPL 许可（见 `drivers/libusb-win32/COPYING_LGPL.txt`）。
