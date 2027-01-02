//! Zero-dependency pure-USB screenshot polling fallback (`ScreenCaptureService` / `DVT Screenshot`).
//! Always available on iOS 17–26 with zero network/firewall requirements (~4 FPS).

use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use idevice::services::dvt::remote_server::RemoteServerClient;
use idevice::services::dvt::screenshot::ScreenshotClient;
use tokio::sync::watch;

use crate::device::UsbRsdTunnel;
use crate::error::{IscrcpyError, Result};
use crate::video::{DecodedFrame, FrameMailbox, PixelFormat};

/// Capture a single PNG screenshot from the device directly over the DVT port (`Send`-safe for `tokio::spawn`).
pub async fn capture_single_png(tunnel: &mut UsbRsdTunnel) -> Result<Vec<u8>> {
    let dvt_port = tunnel
        .handshake
        .services
        .get("com.apple.instruments.dtservicehub")
        .ok_or_else(|| IscrcpyError::Video(crate::t!("设备未暴露 dtservicehub")))?
        .port;
    let stream = tunnel
        .adapter
        .connect(dvt_port)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("连接 DVT 截屏端口失败: {}", e)))?;
    let mut rsc = RemoteServerClient::new(stream);
    rsc.read_message(0).await?;
    let mut ss = ScreenshotClient::new(&mut rsc).await?;
    let png = ss.take_screenshot().await?;
    Ok(png)
}

/// Continuously stream preview frames over USB until `stop_rx` triggers OR `mailbox` receives a
/// live video stream frame (`decoded_frames > 0`), keeping the DVT connection open for max speed.
pub async fn run_preview_fallback_until_live(
    tunnel: &mut UsbRsdTunnel,
    mailbox: &Arc<FrameMailbox>,
    stop_rx: &mut watch::Receiver<bool>,
) {
    let Some(dvt_port) = tunnel
        .handshake
        .services
        .get("com.apple.instruments.dtservicehub")
        .map(|s| s.port)
    else {
        return;
    };
    let Ok(stream) = tunnel.adapter.connect(dvt_port).await else {
        return;
    };
    let mut rsc = RemoteServerClient::new(stream);
    if rsc.read_message(0).await.is_err() {
        return;
    }
    let Ok(mut ss) = ScreenshotClient::new(&mut rsc).await else {
        return;
    };

    let start = Instant::now();
    while !*stop_rx.borrow() && mailbox.stats().decoded_frames == 0 {
        let png = tokio::select! {
            _ = stop_rx.changed() => break,
            res = ss.take_screenshot() => match res {
                Ok(b) => b,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    continue;
                }
            }
        };
        if mailbox.stats().decoded_frames > 0 {
            break;
        }
        let pts = start.elapsed().as_micros() as u64;
        if let Ok(frame) = decode_png_to_bgra(&png, pts) {
            mailbox.publish_preview(frame);
        }
    }
}

/// Continuously stream frames over pure USB via DVT / CoreDevice screenshots as a fallback backend.
pub async fn run_screenshot_stream(
    mut tunnel: UsbRsdTunnel,
    mailbox: Arc<FrameMailbox>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    mailbox.set_backend_name("USB DVT Screenshot (Fallback)");
    let start = Instant::now();

    // Prefer DVT ScreenshotClient since it avoids extra XPC wrapping (~3.8-4.2 FPS on iPad mini 7).
    let dvt_port = tunnel
        .handshake
        .services
        .get("com.apple.instruments.dtservicehub")
        .ok_or_else(|| IscrcpyError::Video(crate::t!("设备未暴露 dtservicehub")))?
        .port;
    let stream = tunnel
        .adapter
        .connect(dvt_port)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("连接 DVT 截屏服务端口失败: {}", e)))?;
    let mut rsc = RemoteServerClient::new(stream);
    rsc.read_message(0).await?;
    let mut ss = ScreenshotClient::new(&mut rsc).await?;

    while !*stop_rx.borrow() {
        let png_bytes = tokio::select! {
            _ = stop_rx.changed() => break,
            res = ss.take_screenshot() => {
                match res {
                    Ok(b) => b,
                    Err(e) => {
                        log::warn!("{}", crate::t!("DVT 截屏失败: {}", e));
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                }
            }
        };
        mailbox.record_encoded(&png_bytes);
        let pts_us = start.elapsed().as_micros() as u64;
        if let Ok(frame) = decode_png_to_bgra(&png_bytes, pts_us) {
            mailbox.publish(frame);
        }
    }
    Ok(())
}

/// Decode a PNG image buffer into a [`DecodedFrame`] in 8-bit BGRA format
/// (strips 16-bit Display P3 PNG channels from iOS 17–26 DVT screenshots down to 8-bit).
pub fn decode_png_to_bgra(png_bytes: &[u8], pts_us: u64) -> Result<DecodedFrame> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::STRIP_16 | png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|e| IscrcpyError::Decode(crate::t!("PNG 解析失败: {}", e)))?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| IscrcpyError::Decode(crate::t!("PNG 解码失败: {}", e)))?;
    let src = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    match info.color_type {
        png::ColorType::Rgba => {
            for px in src.chunks_exact(4) {
                bgra.push(px[2]);
                bgra.push(px[1]);
                bgra.push(px[0]);
                bgra.push(px[3]);
            }
        }
        png::ColorType::Rgb => {
            for px in src.chunks_exact(3) {
                bgra.push(px[2]);
                bgra.push(px[1]);
                bgra.push(px[0]);
                bgra.push(255);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in src.chunks_exact(2) {
                bgra.push(px[0]);
                bgra.push(px[0]);
                bgra.push(px[0]);
                bgra.push(px[1]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in src {
                bgra.push(g);
                bgra.push(g);
                bgra.push(g);
                bgra.push(255);
            }
        }
        other => {
            return Err(IscrcpyError::Decode(crate::t!(
                "不支持的 PNG 颜色格式: {}",
                format!("{other:?}")
            )));
        }
    }
    Ok(DecodedFrame {
        width: w,
        height: h,
        stride: w * 4,
        format: PixelFormat::Bgra,
        data: bgra,
        pts_us,
        seq: 0,
    })
}
