use thiserror::Error;

/// Unified error type for `iscrcpy-core`.
#[derive(Debug, Error)]
pub enum IscrcpyError {
    NoDevice,

    Device(String),

    DdiUnavailable(String),

    Video(String),

    Decode(String),

    Control(String),

    Io(#[from] std::io::Error),

    Unsupported(String),

    Config(String),
}

impl std::fmt::Display for IscrcpyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDevice => write!(
                f,
                "{}",
                crate::t!("未检测到 USB 连接的 iOS 设备，请确认数据线已连接并信任此电脑")
            ),
            Self::Device(m) => write!(f, "{}", crate::t!("设备连接或协议错误: {}", m)),
            Self::DdiUnavailable(m) => write!(
                f,
                "{}",
                crate::t!("Personalized DDI 未挂载或对应 CoreDevice 服务不可用: {}", m)
            ),
            Self::Video(m) => write!(f, "{}", crate::t!("视频流启动或接收失败: {}", m)),
            Self::Decode(m) => write!(f, "{}", crate::t!("硬件/软件解码失败: {}", m)),
            Self::Control(m) => write!(f, "{}", crate::t!("控制通道错误: {}", m)),
            Self::Io(e) => write!(f, "{}", crate::t!("IO 错误: {}", e)),
            Self::Unsupported(m) => write!(f, "{}", crate::t!("不支持的操作: {}", m)),
            Self::Config(m) => write!(f, "{}", crate::t!("配置或宏文件错误: {}", m)),
        }
    }
}

pub type Result<T> = std::result::Result<T, IscrcpyError>;

impl From<idevice::IdeviceError> for IscrcpyError {
    fn from(err: idevice::IdeviceError) -> Self {
        Self::Device(err.to_string())
    }
}
