//! Pluggable video ingestion backends and zero-backlog 1-slot frame mailbox.

pub mod airplay;
pub mod coredevice;
pub mod quicktime;
pub mod screenshot;
pub mod usb_agent;

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Compressed bitstream codec type (Annex-B framing with `00 00 00 01` start codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
}

/// Decoded pixel format produced by hardware/software decoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// Planar Y (`width * height`) followed by interleaved UV (`width * height / 2`), row pitch = `stride`.
    Nv12,
    /// Packed 32-bit BGRA (`B, G, R, A` per pixel), row pitch = `stride`.
    Bgra,
}

/// Decoded video frame ready for GPU upload or C ABI delivery.
#[derive(Debug)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
    pub pts_us: u64,
    pub seq: u64,
}

impl DecodedFrame {
    /// Convert this frame to tightly packed BGRA (`width * height * 4` bytes) for PNG export or C ABI.
    pub fn to_bgra(&self) -> Vec<u8> {
        match self.format {
            PixelFormat::Bgra => {
                let row_bytes = (self.width * 4) as usize;
                let stride = self.stride as usize;
                if stride == row_bytes && self.data.len() >= row_bytes * self.height as usize {
                    return self.data[..row_bytes * self.height as usize].to_vec();
                }
                let mut out = vec![0u8; row_bytes * self.height as usize];
                for y in 0..self.height as usize {
                    let src_off = y * stride;
                    let dst_off = y * row_bytes;
                    if src_off + row_bytes <= self.data.len() {
                        out[dst_off..dst_off + row_bytes]
                            .copy_from_slice(&self.data[src_off..src_off + row_bytes]);
                    }
                }
                out
            }
            PixelFormat::Nv12 => nv12_to_bgra(&self.data, self.width, self.height, self.stride),
        }
    }

    /// Save this frame as a PNG file.
    pub fn save_png(&self, path: impl AsRef<Path>) -> crate::error::Result<()> {
        let bgra = self.to_bgra();
        let mut rgba = Vec::with_capacity(bgra.len());
        for px in bgra.chunks_exact(4) {
            rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(255);
        }
        let file = File::create(path)?;
        let mut encoder = png::Encoder::new(file, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| crate::error::IscrcpyError::Video(format!("PNG 编码头失败: {e}")))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| crate::error::IscrcpyError::Video(format!("PNG 写入失败: {e}")))?;
        Ok(())
    }
}

/// Fast integer BT.709 / video-range NV12 -> BGRA conversion.
pub fn nv12_to_bgra(nv12: &[u8], width: u32, height: u32, stride: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;
    let uv_base = s * h;
    let mut out = vec![0u8; w * h * 4];
    if nv12.len() < uv_base + s * (h / 2) {
        return out;
    }
    for y in 0..h {
        let y_row = y * s;
        let uv_row = uv_base + (y / 2) * s;
        let dst_row = y * w * 4;
        for x in 0..w {
            let yv = nv12[y_row + x] as i32;
            let uv_idx = uv_row + (x & !1);
            let u = nv12[uv_idx] as i32 - 128;
            let v = nv12[uv_idx + 1] as i32 - 128;

            let c = (yv - 16).max(0) * 298;
            let r = ((c + 459 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 55 * u - 136 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 541 * u + 128) >> 8).clamp(0, 255) as u8;

            let o = dst_row + x * 4;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
            out[o + 3] = 255;
        }
    }
    out
}

/// Video backend selector exposed to CLI and SDK callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoBackendKind {
    /// Automatic best pure-USB backend: CoreDevice DisplayStream (iOS 27+) -> QuickTime USB 60fps (iOS 17-26, zero AirPlay).
    Auto,
    /// Native iOS 27.0+ CoreDevice DisplayStream (pure USB HEVC RTP).
    CoreDevice,
    /// Pure-USB QuickTime CMIO (`0xFF/0x2A`, `Valeria=true`) 60fps H.264 stream (zero iOS app, zero AirPlay, 100% screen parity).
    QuickTime,
    /// Optional AirPlay 1/2 60fps H.264 receiver (only used when explicitly requested via `--video airplay`).
    AirPlay,
    /// Pure-USB ReplayKit Broadcast Extension over usbmux TCP (60-120fps H.264/HEVC).
    UsbAgent,
    /// Zero-dependency pure-USB ScreenCaptureService / DVT screenshot polling (~4 FPS fallback).
    Screenshot,
}

/// Live stream telemetry snapshot.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct VideoStats {
    pub encoded_frames: u64,
    pub decoded_frames: u64,
    pub dropped_frames: u64,
    pub bytes_received: u64,
    pub fps: f64,
    pub width: u32,
    pub height: u32,
}

struct FpsWindow {
    window_start: Instant,
    window_frames: u64,
    last_fps: f64,
}

/// 1-slot latest-frame mailbox: producers overwrite unread older frames so display latency never accumulates.
pub struct FrameMailbox {
    latest: Mutex<Option<Arc<DecodedFrame>>>,
    seq: AtomicU64,
    encoded_frames: AtomicU64,
    decoded_frames: AtomicU64,
    dropped_frames: AtomicU64,
    bytes_received: AtomicU64,
    fps_window: Mutex<FpsWindow>,
    active_backend: Mutex<String>,
    recorder: Mutex<Option<File>>,
}

impl FrameMailbox {
    pub fn new(record_path: Option<&Path>) -> crate::error::Result<Arc<Self>> {
        let recorder = match record_path {
            Some(p) => Some(File::create(p)?),
            None => None,
        };
        Ok(Arc::new(Self {
            latest: Mutex::new(None),
            seq: AtomicU64::new(0),
            encoded_frames: AtomicU64::new(0),
            decoded_frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            fps_window: Mutex::new(FpsWindow {
                window_start: Instant::now(),
                window_frames: 0,
                last_fps: 0.0,
            }),
            active_backend: Mutex::new("initializing".into()),
            recorder: Mutex::new(recorder),
        }))
    }

    pub fn set_backend_name(&self, name: impl Into<String>) {
        if let Ok(mut g) = self.active_backend.lock() {
            *g = name.into();
        }
    }

    pub fn backend_name(&self) -> String {
        self.active_backend
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Record an incoming encoded Annex-B packet (for metrics + optional `--record`).
    pub fn record_encoded(&self, bytes: &[u8]) {
        self.encoded_frames.fetch_add(1, Ordering::Relaxed);
        self.bytes_received
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
        if let Ok(mut rec) = self.recorder.lock() {
            if let Some(file) = rec.as_mut() {
                let _ = file.write_all(bytes);
            }
        }
    }

    /// Publish a freshly decoded frame, overwriting any unconsumed older frame (1-slot drop-oldest).
    pub fn publish(&self, mut frame: DecodedFrame) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        frame.seq = seq;
        self.decoded_frames.fetch_add(1, Ordering::Relaxed);

        if let Ok(mut fw) = self.fps_window.lock() {
            fw.window_frames += 1;
            let dt = fw.window_start.elapsed().as_secs_f64();
            if dt >= 0.5 {
                fw.last_fps = fw.window_frames as f64 / dt;
                fw.window_frames = 0;
                fw.window_start = Instant::now();
            }
        }

        if let Ok(mut slot) = self.latest.lock() {
            if slot.is_some() {
                self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            }
            *slot = Some(Arc::new(frame));
        }
    }

    /// Publish an instant USB preview/warmup frame so the desktop window displays the live device
    /// immediately before the 60 FPS stream connects, without inflating live stream FPS/counters.
    pub fn publish_preview(&self, mut frame: DecodedFrame) {
        // Never overwrite an active live video stream with a slower preview frame.
        if self.decoded_frames.load(Ordering::Relaxed) > 0 {
            return;
        }
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        frame.seq = seq;
        if let Ok(mut slot) = self.latest.lock() {
            *slot = Some(Arc::new(frame));
        }
    }

    /// Clone the newest frame if its sequence number is newer than `last_seen_seq`.
    pub fn take_if_newer(&self, last_seen_seq: u64) -> Option<Arc<DecodedFrame>> {
        let guard = self.latest.lock().ok()?;
        let frame = guard.as_ref()?;
        if frame.seq > last_seen_seq {
            Some(Arc::clone(frame))
        } else {
            None
        }
    }

    /// Clone the newest frame regardless of sequence number (e.g. for screenshot save).
    pub fn latest(&self) -> Option<Arc<DecodedFrame>> {
        self.latest.lock().ok()?.clone()
    }

    pub fn stats(&self) -> VideoStats {
        let (w, h) = self
            .latest
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|f| (f.width, f.height)))
            .unwrap_or((0, 0));
        let fps = self
            .fps_window
            .lock()
            .map(|fw| {
                if fw.last_fps > 0.0 {
                    fw.last_fps
                } else {
                    let dt = fw.window_start.elapsed().as_secs_f64();
                    if dt > 0.1 {
                        fw.window_frames as f64 / dt
                    } else {
                        0.0
                    }
                }
            })
            .unwrap_or(0.0);
        VideoStats {
            encoded_frames: self.encoded_frames.load(Ordering::Relaxed),
            decoded_frames: self.decoded_frames.load(Ordering::Relaxed),
            dropped_frames: self.dropped_frames.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            fps,
            width: w,
            height: h,
        }
    }
}
