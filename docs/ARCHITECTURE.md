# iScrcpy (iOS Screen Copy) 架构与协议设计

## 1. 实机协议勘测结论（iPad mini 7 / iOS 26.5）

在 Windows 11 + Apple Mobile Device Service 环境下对真机实测结果：

| 能力 / 服务 | 通道 / 服务名 | iOS 26.5 真机实测 | iOS 27.0+ |
| :--- | :--- | :--- | :--- |
| 用户态 IPv6 隧道（免 wintun） | `CoreDeviceProxy` + `jktcp` | ✅ 0.3s 建连（MTU 16000） | ✅ |
| 5 指触控 / 实时拖拽 | `com.apple.coredevice.hid.universalhidservice` (`service_id=257`) | ✅ 实测生效（`0..65535` 物理竖屏坐标系，四方向自动变换） | ✅ |
| 虚拟 USB 硬件键盘 | `UniversalHidService::create_main_keyboard` | ✅ 实测生效（含 `Cmd+H`/`Cmd+V`） | ✅ |
| 双向剪贴板 / 中文注入 | `com.apple.coredevice.pasteboardservice` | ✅ 实测生效 | ✅ |
| 硬件旋转控制 | `com.apple.coredevice.devicecontrol` | ✅ 实测生效 | ✅ |
| 原生纯 USB HEVC 视频流 | `com.apple.coredevice.displayservice` | ⚠️ 返回错误码 `9021`（需 iOS 27.0+） | ✅ 原生 60 FPS HEVC RTP |
| **QuickTime 纯 USB 投屏（默认主力）** | USB 隐藏配置 `0xFF/0x2A` (`Valeria=true`) + 内嵌 `0xFF/0xFE` USBMux 共存桥 | ✅ 零 AirPlay、零 iOS App、60 FPS H.264，B站/视频播放 100% 画面一致 | ✅ |
| AirPlay 屏幕镜像（仅 `--video airplay` 可选） | `_airplay._tcp` / `_raop._tcp` + 原生 Bonjour (`dnssd.dll`) | ⚠️ 60 FPS，但视频 App 会识别外接屏触发「正在 AirPlay 上播放」 | ⚠️ 同左 |
| DVT / ScreenCapture 截屏 | `dtservicehub` / `screencaptureservice` | ✅ ~3.8–4.0 FPS（纯 USB 零驱动兜底） | ✅ |

## 2. 端到端纯 USB 60 FPS + USB 反控共存数据流

```mermaid
flowchart LR
    subgraph IOS["iOS / iPadOS 真机（QuickTime 隐藏配置，零 AirPlay）"]
        QT["USB 接口 0xFF/0x2A (QuickTime CMIO, Valeria=true)"]
        MUX["USB 接口 0xFF/0xFE (USBMux v2)"]
        HID["dtuhidd (UniversalHID + mainKeyboard + Pasteboard)"]
    end

    subgraph PC["Windows Host (单进程纯 Rust + per-device libusb0 滤镜)"]
        SUB["隔离子进程 usb-switch (0x40/0x52 + CM_Register_Notification 防蓝屏)"]
        QTH["QuickTimeUsbHandle (0x2A) + StreamFramer + QtSessionProtocol"]
        DEC["Media Foundation 低延迟硬解 (NV12, 0帧积压)"]
        MB["FrameMailbox (1-slot 最新帧覆写)"]
        GPU["D3D11 SwapChain + HLSL NV12->BGRA 着色器"]
        MUXB["LocalUsbMuxBridge (0xFE -> 127.0.0.1:ephemeral)"]
        TUN["CoreDeviceProxy + jktcp + RSD 隧道"]
        CTRL["ControlHandle (四方向坐标映射 + TouchMove 合并)"]
    end

    SUB -. "激活/恢复隐藏配置" .-> QT
    QT -- "60fps AVCC H.264" --> QTH --> DEC --> MB --> GPU
    GPU -- "鼠标/滚轮/键盘/剪贴板" --> CTRL --> TUN --> MUXB <--> MUX --> HID
```

## 3. 关键工程与安全设计

1. **杜绝视频 App AirPlay 劫持**：QuickTime USB 握手 `HPD1` 明确发送 `Valeria = true`，使 iOS 直接镜像主帧缓冲而不暴露 AirPlay 外接屏幕；B站/YouTube 等视频播放器全程在 iPad 原地播放，退出后也绝不会因 `TEARDOWN` 断流导致画面不同步。
2. **Windows 防蓝屏（BSOD-Proof）USB 配置切换**：
   - 仅将已签名的 `libusb0.sys` 作为目标 Apple 复合父设备（`USB\VID_05AC&PID_XXXX\<SERIAL>`）的逐设备 `UpperFilter`，不替换原厂 `usbccgp` / `AppleLowerFilter` / `WINUSB`；
   - 每次 `0x40/0x52` 配置切换都在独立短生命周期子进程（`iscrcpy usb-switch activate|restore`）中执行，注册 `CM_Register_Notification` 等待精确 `REMOVAL -> ARRIVAL -> 750ms` 稳定，且绝不在失效句柄上调用 `usb_close` 或盲目重试；
   - 退出严格按序关闭：`HID 控制 -> 0xFE USBMux 桥 -> 0x2A QuickTime (HPA0/HPD0 + RELS) -> 隔离恢复普通配置 3`。
3. **单线视控共存**：`libusb-win32` 每个 `usb_dev_handle` 仅持有一个接口槽，因此进程内以双句柄分别 claim `0x2A`（视频）与 `0xFE`（USBMux），并由纯 Rust `LocalUsbMuxBridge` 在本地回环提供标准 `usbmuxd` plist 服务，无缝对接 `idevice` CoreDevice HID 控制。
4. **零积压输入与零缓冲解码**：`ControlHandle` 合并排队 `TouchMove`；Media Foundation 在 `SetInputType` 前通过 `IMFTransform::GetAttributes()` 启用 `CODECAPI_AVLowLatencyMode = 1`，搭配 `MF_MT_MINIMUM_DISPLAY_APERTURE` 裁剪消除宏块绿边。

## 4. 音频 / 录制 / 桌面壳扩展（v0.2）

```mermaid
flowchart LR
    QT["QuickTime USB 0x2A"] --> FR["StreamFramer / QtSessionProtocol"]
    FR -- "FEED (AVCC H.264)" --> DEC["解码线程 MF 低延迟硬解"]
    FR -- "EAT! (LPCM 48k/16bit/2ch)" --> AUD["AudioControl 环形缓冲"]
    DEC -- "NV12 帧" --> MB["FrameMailbox + Win32 Event"]
    DEC -- "Annex-B AU" --> REC["Recorder (MP4 muxer)"]
    AUD -- "PCM" --> WASAPI["WASAPI 共享模式播放线程"]
    AUD -- "PCM" --> AAC["MF AAC-LC 编码器"] --> REC
    REC --> MP4["ftyp + mdat + moov (.mp4)"]
    MB -- "MsgWaitForMultipleObjects 零延迟唤醒" --> D3D["D3D11 FLIP_DISCARD + CAS"]
    D3D --> OV["GDI 覆盖层纹理 (顶栏/Tab/HUD/键位)"]
```

- **音频链路**：`ASYN/EAT!` 包内 `sbuf → fdsc(mdia/soun + asbd)` 解析 48 kHz 16-bit 立体声 LPCM，写入 1 秒有界环形缓冲（溢出丢最旧完整帧），WASAPI 事件驱动线程按设备缓冲拉取并做运行时增益/静音；录制链路复用同一 PCM 送入 MF AAC-LC 编码器。
- **MP4 录制器**：纯 Rust 逐样本封装，每个样本独立 chunk 写入 `mdat`（16 字节 large-size 头），停止时追加 `moov`（`avcC`/`hvcC`、`mp4a`+`esds`、`stts`/`stss`/`stsc`/`stsz`/`stco`/`co64`），视频参数变化自动切分新分段；录制/停止线程安全且可随时热切换。
- **渲染窗口**：自绘 `WM_NCCALCSIZE` 无边框窗口 + DWM 圆角/暗色模式；`FLIP_DISCARD` 双缓冲 SwapChain；事件驱动主循环通过 `FrameMailbox` Win32 自动重置事件零延迟唤醒；覆盖层使用 GDI 离屏 BGRA DIB（不透明 UI 层 + 白模 alpha 键位层）上传为 D3D11 纹理做 Alpha 混合。
- **多设备会话管理**：每个设备独立管理线程（current-thread Tokio runtime）持有 `SessionResources`（邮箱/录制器/WASAPI），通过持久 `ControlHandle` 路由器屏蔽重连过程；断线或手动请求时优雅 `Session::stop()` 恢复 USB 配置后自动重连；标签页切换共用同一窗口与输入映射。
- **键鼠映射与宏**：Windows VK 映射为 `TouchDown/Move/Up`（摇杆/视角/按下）与 `Tap`；所有窗口指令统一经过输入发送层，F7 录制带毫秒时间戳的 JSON 宏，CLI 支持倍速与循环回放。
