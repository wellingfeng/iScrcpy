# ScrcpyForiOS (`iScrcpy`)

Windows 原生、**零 iOS App、免签名、免 Mac** 的 iOS / iPadOS 纯 USB 60 FPS 实时投屏与高速反控工具及开源 SDK（Rust + C ABI），设计目标类比 Android [scrcpy](https://github.com/genymobile/scrcpy)。

## 演示预览

> 以下演示均为 Windows 11 真机 USB 直连 iPad 实录，已对设备名称、序列号/UDID、IP 地址及桌面相册/定位等敏感信息做模糊脱敏处理。

![ScrcpyForiOS 命令行一键启动与 iPad 实机反控演示](docs/assets/demo-1-cli-launch.gif)

<details>
<summary>查看更多演示版本（共 4 套，可按需切换主图）</summary>

### 1. 终端一键启动 + 桌面滑屏与计算器点按（默认主图）
展示从 PowerShell 执行 `.\target\release\iscrcpy.exe` 到自动弹出 D3D11 投屏窗口、左右翻页、点击计算器及底部 Home 条上滑返桌面全流程：

![方案 1：终端启动与桌面交互](docs/assets/demo-1-cli-launch.gif)

### 2. 紧凑投屏窗口特写 + 控制中心亮度跟手拖动
聚焦投屏窗口本体，依次演示快速启动出画、主屏翻页、计算器交互、底部上滑返桌面、右上角下拉控制中心并实时拖动亮度条：

![方案 2：紧凑窗口特写与控制中心](docs/assets/demo-2-window-showcase.gif)

### 3. 左右分屏：实时日志 + Windows 实体键盘输入
左侧实时显示 USB 握手与解码日志，右侧同步演示通过虚拟 USB 硬件键盘（`mainKeyboard`）直接向 iPad 计算器键入算式及原生边缘手势：

![方案 3：分屏日志与实体键盘输入](docs/assets/demo-3-side-by-side-keyboard.gif)

### 4. 轻量极速纯净版（推荐低带宽/快速加载）
紧凑单窗极速启动，1.5 秒内出画，展示翻页、计算器点按、原生上滑返桌面与控制中心下拉：

![方案 4：轻量极速纯净版](docs/assets/demo-4-minimal-fast.gif)

</details>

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
- **可嵌入开源 SDK（Rust + C ABI）**：同时产出 Rust crate 与 `iscrcpy_core.dll`（配标准 C 头文件 [`bindings/include/iscrcpy.h`](bindings/include/iscrcpy.h) 与 Python `ctypes` 示例），便于 C++ / C# / Python / Electron / Tauri 集成。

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

仓库已配置 GitHub Actions（`.github/workflows/build-windows.yml`）：每次推送到任意分支、向 `main` 提交 PR 或手动运行 `Build Windows EXE` 工作流时，都会自动在 `windows-latest` 上构建并上传产物：

- `iscrcpy-windows-x86_64.zip`（推荐）：完整便携包，解压后保持目录结构直接运行其中的 `iscrcpy.exe` 即可（内含 `iscrcpy_core.dll`、`scripts/` 驱动安装卸载脚本与 `drivers/libusb-win32/` 驱动文件，缺驱动时一键提权安装功能依赖这些相对目录）。
- `iscrcpy-exe-standalone`：单独的 `iscrcpy.exe`（不含驱动脚本时无法使用自动安装滤镜功能）。

推送 `v*` 格式的标签（如 `git tag v0.1.0 && git push origin v0.1.0`）还会自动创建 GitHub Release 并附带上述 zip 压缩包。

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

# 3. 同步录屏保存原始 H.264 / HEVC Annex-B 码流
.\target\release\iscrcpy.exe --record capture.h264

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
| 右键 | 返回主屏幕（Home / `Cmd+H`） |
| 中键 | 多任务切换器（App Switcher） |
| 键盘直接输入 | 透传至虚拟 USB 硬件键盘（`mainKeyboard`） |
| `Ctrl + V` | 将 Windows 剪贴板（含中文 / Emoji）同步至 iOS 并粘贴 |
| `Ctrl + C` | 复制 iOS 选中文本并同步回 Windows 剪贴板 |
| `Alt + H` | 主屏幕（Home） |
| `Alt + S` | 多任务切换器 |
| `Alt + C` | 控制中心 |
| `Alt + R` | 顺时针旋转屏幕 90° |
| `Alt + M` | 通过 USB HID 自动连接 AirPlay 屏幕镜像 |
| `Alt + P` | 保存当前硬解画面为 PNG 截图 |
| `Alt + L` | 锁屏 |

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
