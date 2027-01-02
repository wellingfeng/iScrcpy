//! Pure-USB ReplayKit Broadcast Extension TCP video receiver (`usbmux` port forwarding).
//!
//! Wire framing (big-endian, minimal overhead):
//! - `[magic: 4 bytes "ISCR"] [codec: u8 (1=H264, 2=HEVC)] [flags: u8 (bit0=keyframe)] [reserved: u16]`
//! - `[pts_us: u64 BE]`
//! - `[payload_len: u32 BE]`
//! - `[Annex-B NAL payload bytes]`

use std::sync::Arc;
use std::time::Duration;

use idevice::usbmuxd::UsbmuxdAddr;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use crate::decoder::VideoDecoder;
use crate::error::{IscrcpyError, Result};
use crate::video::{FrameMailbox, VideoCodec};

pub const DEFAULT_USB_AGENT_VIDEO_PORT: u16 = 27183;
const FRAME_MAGIC: [u8; 4] = *b"ISCR";
const MAX_PACKET_SIZE: usize = 8 * 1024 * 1024;

/// Connect to the optional on-device ReplayKit Broadcast Extension over pure USB (`usbmux`)
/// and decode incoming Annex-B H.264/HEVC frames into `mailbox`.
pub async fn run_usb_agent_stream(
    device_id: u32,
    port: u16,
    mailbox: Arc<FrameMailbox>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    let mux = addr
        .connect(1)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("连接 usbmuxd 失败: {}", e)))?;
    let idev = mux
        .connect_to_device(device_id, port, "iscrcpy-usb-video")
        .await
        .map_err(|e| {
            IscrcpyError::Video(crate::t!(
                "无法连接 iOS ReplayKit USB 推流端口 {}（请先在设备上启动 iScrcpy 屏幕录制扩展）: {}",
                port,
                e
            ))
        })?;
    let mut socket = idev
        .get_socket()
        .ok_or_else(|| IscrcpyError::Video(crate::t!("usbmux socket 未建立")))?;

    mailbox.set_backend_name("ReplayKit USB (H.264/HEVC)");
    log::info!(
        "{}",
        crate::t!("已通过纯 USB usbmux 连接到设备推流端口 {}", port)
    );

    let mut decoder: Option<(VideoCodec, VideoDecoder)> = None;
    let mut header = [0u8; 20];

    loop {
        if *stop_rx.borrow() {
            break;
        }
        let read_hdr = tokio::select! {
            _ = stop_rx.changed() => break,
            res = tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut header)) => res,
        };
        let Ok(Ok(_)) = read_hdr else {
            if *stop_rx.borrow() {
                break;
            }
            continue;
        };

        if header[0..4] != FRAME_MAGIC {
            return Err(IscrcpyError::Video(crate::t!(
                "USB 视频帧魔数错误: {}",
                format!("{:02x?}", &header[0..4])
            )));
        }
        let codec = match header[4] {
            2 => VideoCodec::Hevc,
            _ => VideoCodec::H264,
        };
        let pts_us = u64::from_be_bytes(header[8..16].try_into().unwrap());
        let len = u32::from_be_bytes(header[16..20].try_into().unwrap()) as usize;
        if len == 0 || len > MAX_PACKET_SIZE {
            return Err(IscrcpyError::Video(crate::t!("非法 USB 视频包长度: {}", len)));
        }

        let mut payload = vec![0u8; len];
        socket.read_exact(&mut payload).await?;
        mailbox.record_encoded(&payload);

        let needs_init = decoder.as_ref().map(|(c, _)| *c != codec).unwrap_or(true);
        if needs_init {
            decoder = Some((codec, VideoDecoder::new(codec)?));
        }
        if let Some((_, dec)) = decoder.as_mut() {
            if let Ok(frames) = dec.decode(&payload, pts_us) {
                for f in frames {
                    mailbox.publish(f);
                }
            }
        }
    }

    Ok(())
}
