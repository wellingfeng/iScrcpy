use thiserror::Error;

/// Unified error type for `iscrcpy-core`.
#[derive(Debug, Error)]
pub enum IscrcpyError {
    #[error("未检测到 USB 连接的 iOS 设备，请确认数据线已连接并信任此电脑")]
    NoDevice,

    #[error("设备连接或协议错误: {0}")]
    Device(String),

    #[error("Personalized DDI 未挂载或对应 CoreDevice 服务不可用: {0}")]
    DdiUnavailable(String),

    #[error("视频流启动或接收失败: {0}")]
    Video(String),

    #[error("硬件/软件解码失败: {0}")]
    Decode(String),

    #[error("控制通道错误: {0}")]
    Control(String),

    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("不支持的操作: {0}")]
    Unsupported(String),

    #[error("配置或宏文件错误: {0}")]
    Config(String),
}

pub type Result<T> = std::result::Result<T, IscrcpyError>;

impl From<idevice::IdeviceError> for IscrcpyError {
    fn from(err: idevice::IdeviceError) -> Self {
        Self::Device(err.to_string())
    }
}
