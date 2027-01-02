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
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Live stream consumers attached to a video/audio session (WASAPI playback + MP4 recorder).
#[derive(Clone, Default)]
pub struct StreamSink {
    pub audio: Option<crate::audio::AudioControl>,
    pub recorder: Option<Arc<crate::recorder::Recorder>>,
}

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
            .map_err(|e| crate::error::IscrcpyError::Video(crate::t!("PNG 编码头失败: {}", e)))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| crate::error::IscrcpyError::Video(crate::t!("PNG 写入失败: {}", e)))?;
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

/// Map QuickTime sample attachment index 29 (`satt`) display orientation values to clockwise
/// quarter turns. Unknown values are left unrotated instead of guessing.
pub fn quicktime_display_rotation_turns(value: Option<u32>) -> Option<u8> {
    match value {
        Some(0) => Some(0),
        Some(3) => Some(2),
        Some(4) => Some(1),
        Some(7) => Some(3),
        _ => None,
    }
}

/// Rotate an NV12 decoded frame clockwise by `turns * 90°`, updating dimensions and layout.
/// Returns `false` (leaving the frame untouched) when the format or buffer is incompatible.
pub fn rotate_nv12_frame_clockwise(frame: &mut DecodedFrame, turns: u32) -> bool {
    let turns = turns % 4;
    if turns == 0 {
        return true;
    }
    if frame.format != PixelFormat::Nv12 {
        return false;
    }
    let w = frame.width as usize;
    let h = frame.height as usize;
    let stride = frame.stride as usize;
    if w < 2 || h < 2 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || stride < w {
        return false;
    }
    let y_plane_end = stride * h;
    let uv_bytes = stride * (h / 2);
    if frame.data.len() < y_plane_end + uv_bytes {
        return false;
    }
    let (out_w, out_h) = if turns % 2 == 1 { (h, w) } else { (w, h) };
    let out_stride = out_w;
    let mut out = vec![0u8; out_stride * out_h + out_stride * (out_h / 2)];

    match turns {
        1 => {
            // 90° clockwise: (x, y) -> (h - 1 - y, x)
            for y in 0..h {
                let src = &frame.data[y * stride..y * stride + w];
                for (x, &px) in src.iter().enumerate() {
                    out[x * out_stride + (h - 1 - y)] = px;
                }
            }
        }
        2 => {
            // 180°: (x, y) -> (w - 1 - x, h - 1 - y)
            for y in 0..h {
                let src = &frame.data[y * stride..y * stride + w];
                let dst_off = (h - 1 - y) * out_stride;
                let dst = &mut out[dst_off..dst_off + w];
                for (x, &px) in src.iter().enumerate() {
                    dst[w - 1 - x] = px;
                }
            }
        }
        _ => {
            // 270° clockwise (90° counter-clockwise): (x, y) -> (y, w - 1 - x)
            for y in 0..h {
                let src = &frame.data[y * stride..y * stride + w];
                for (x, &px) in src.iter().enumerate() {
                    out[(w - 1 - x) * out_stride + y] = px;
                }
            }
        }
    }

    // Chroma is interleaved U,V pairs at half resolution; rotate each pair as one 2-byte texel.
    let uw = w / 2;
    let uh = h / 2;
    let src_uv = &frame.data[y_plane_end..y_plane_end + uv_bytes];
    let dst_uv_base = out_stride * out_h;
    match turns {
        1 => {
            for sy in 0..uh {
                let src_row = sy * stride;
                for sx in 0..uw {
                    let d = dst_uv_base + sx * out_stride + (uh - 1 - sy) * 2;
                    let s = src_row + sx * 2;
                    out[d] = src_uv[s];
                    out[d + 1] = src_uv[s + 1];
                }
            }
        }
        2 => {
            for sy in 0..uh {
                let src_row = sy * stride;
                let dst_row = (uh - 1 - sy) * out_stride;
                for sx in 0..uw {
                    let d = dst_uv_base + dst_row + (uw - 1 - sx) * 2;
                    let s = src_row + sx * 2;
                    out[d] = src_uv[s];
                    out[d + 1] = src_uv[s + 1];
                }
            }
        }
        _ => {
            for sy in 0..uh {
                let src_row = sy * stride;
                for sx in 0..uw {
                    let d = dst_uv_base + (uw - 1 - sx) * out_stride + sy * 2;
                    let s = src_row + sx * 2;
                    out[d] = src_uv[s];
                    out[d + 1] = src_uv[s + 1];
                }
            }
        }
    }

    frame.width = out_w as u32;
    frame.height = out_h as u32;
    frame.stride = out_stride as u32;
    frame.data = out;
    true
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
    display_rotation_turns: AtomicU64,
    encoded_frames: AtomicU64,
    decoded_frames: AtomicU64,
    dropped_frames: AtomicU64,
    bytes_received: AtomicU64,
    fps_window: Mutex<FpsWindow>,
    last_publish: Mutex<Instant>,
    active_backend: Mutex<String>,
    recorder: Mutex<Option<File>>,
    reconnect_requested: std::sync::atomic::AtomicBool,
    #[cfg(windows)]
    wake: Option<WakeEvent>,
}

#[cfg(windows)]
struct WakeEvent(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for WakeEvent {}
#[cfg(windows)]
unsafe impl Sync for WakeEvent {}

#[cfg(windows)]
impl WakeEvent {
    fn new() -> Option<Self> {
        unsafe {
            windows::Win32::System::Threading::CreateEventW(None, false, false, None)
                .ok()
                .map(Self)
        }
    }

    fn set(&self) {
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(self.0);
        }
    }

    fn wait(&self, timeout_ms: u32) -> bool {
        unsafe {
            windows::Win32::System::Threading::WaitForSingleObject(self.0, timeout_ms)
                == windows::Win32::Foundation::WAIT_OBJECT_0
        }
    }

    fn raw(&self) -> windows::Win32::Foundation::HANDLE {
        self.0
    }
}

#[cfg(windows)]
impl Drop for WakeEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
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
            display_rotation_turns: AtomicU64::new(0),
            encoded_frames: AtomicU64::new(0),
            decoded_frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            fps_window: Mutex::new(FpsWindow {
                window_start: Instant::now(),
                window_frames: 0,
                last_fps: 0.0,
            }),
            last_publish: Mutex::new(Instant::now()),
            active_backend: Mutex::new("initializing".into()),
            recorder: Mutex::new(recorder),
            reconnect_requested: std::sync::atomic::AtomicBool::new(false),
            #[cfg(windows)]
            wake: WakeEvent::new(),
        }))
    }

    #[cfg(windows)]
    pub fn wake_handle(&self) -> Option<windows::Win32::Foundation::HANDLE> {
        self.wake.as_ref().map(WakeEvent::raw)
    }

    fn signal_wake(&self) {
        #[cfg(windows)]
        if let Some(w) = &self.wake {
            w.set();
        }
    }

    /// Block until a frame newer than `last_seq` arrives or `timeout_ms` elapses.
    pub fn wait_for_newer(&self, last_seq: u64, timeout_ms: u32) -> Option<Arc<DecodedFrame>> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        loop {
            if let Some(frame) = self.take_if_newer(last_seq) {
                return Some(frame);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let wait_ms = remaining.as_millis().clamp(1, u32::MAX as u128) as u32;
            #[cfg(windows)]
            {
                if let Some(w) = &self.wake {
                    w.wait(wait_ms.min(50));
                } else {
                    std::thread::sleep(remaining.min(Duration::from_millis(5)));
                }
            }
            #[cfg(not(windows))]
            {
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
        }
    }

    /// Time elapsed since the last decoded frame was published (live stream staleness probe).
    pub fn last_publish_elapsed(&self) -> Duration {
        self.last_publish
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_default()
    }

    /// Ask the CLI session supervisor to reconnect this device (menu "立即重连").
    pub fn request_reconnect(&self) {
        self.reconnect_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Consume and clear a pending manual reconnect request.
    pub fn take_reconnect_request(&self) -> bool {
        self.reconnect_requested
            .swap(false, std::sync::atomic::Ordering::SeqCst)
    }

    pub fn set_backend_name(&self, name: impl Into<String>) {
        if let Ok(mut g) = self.active_backend.lock() {
            *g = name.into();
        }
    }

    /// Latest QuickTime `satt` display rotation (clockwise quarter turns, 0..=3).
    pub fn set_display_rotation_turns(&self, turns: u8) {
        self.display_rotation_turns
            .store((turns & 3) as u64, Ordering::Relaxed);
    }

    pub fn display_rotation_turns(&self) -> u8 {
        (self.display_rotation_turns.load(Ordering::Relaxed) & 3) as u8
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
        if let Ok(mut lp) = self.last_publish.lock() {
            *lp = Instant::now();
        }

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
        self.signal_wake();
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
        if let Ok(mut lp) = self.last_publish.lock() {
            *lp = Instant::now();
        }
        if let Ok(mut slot) = self.latest.lock() {
            *slot = Some(Arc::new(frame));
        }
        self.signal_wake();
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
        let stale = self
            .last_publish
            .lock()
            .map(|t| t.elapsed() > Duration::from_millis(1200))
            .unwrap_or(false);
        let fps = if stale {
            0.0
        } else {
            self.fps_window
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
                .unwrap_or(0.0)
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn nv12_pattern(width: u32, height: u32, stride: u32) -> DecodedFrame {
        let w = width as usize;
        let h = height as usize;
        let s = stride as usize;
        let mut data = vec![0u8; s * h + s * (h / 2)];
        for y in 0..h {
            for x in 0..w {
                data[y * s + x] = (y * 17 + x * 3 + 1) as u8;
            }
        }
        let uv_base = s * h;
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let idx = uv_base + y * s + x * 2;
                data[idx] = (x * 2 + 1) as u8;
                data[idx + 1] = (y * 3 + 7) as u8;
            }
        }
        DecodedFrame {
            width,
            height,
            stride,
            format: PixelFormat::Nv12,
            data,
            pts_us: 0,
            seq: 0,
        }
    }

    #[test]
    fn quicktime_display_rotation_mapping_matches_verified_values() {
        assert_eq!(quicktime_display_rotation_turns(Some(0)), Some(0));
        assert_eq!(quicktime_display_rotation_turns(Some(3)), Some(2));
        assert_eq!(quicktime_display_rotation_turns(Some(4)), Some(1));
        assert_eq!(quicktime_display_rotation_turns(Some(7)), Some(3));
        assert_eq!(quicktime_display_rotation_turns(None), None);
        for unknown in [1, 2, 5, 6, 8, 99] {
            assert_eq!(quicktime_display_rotation_turns(Some(unknown)), None);
        }
    }

    #[test]
    fn nv12_rotation_handles_turns_and_stride_padding() {
        let original = nv12_pattern(6, 4, 10);
        // 4 clockwise turns must restore the exact original bytes and geometry.
        let mut rotated = nv12_pattern(6, 4, 10);
        for _ in 0..4 {
            assert!(rotate_nv12_frame_clockwise(&mut rotated, 1));
        }
        assert_eq!(rotated.width, original.width);
        assert_eq!(rotated.height, original.height);
        assert_eq!(rotated.stride, original.width); // tight repack after first rotation
        let tight_original = {
            let mut f = nv12_pattern(6, 4, 10);
            // Repack to tight stride for comparison
            let w = f.width as usize;
            let h = f.height as usize;
            let s = f.stride as usize;
            let mut data = vec![0u8; w * h + w * (h / 2)];
            for y in 0..h {
                data[y * w..y * w + w].copy_from_slice(&f.data[y * s..y * s + w]);
            }
            let uv_base = s * h;
            for y in 0..h / 2 {
                data[w * h + y * w..w * h + y * w + w]
                    .copy_from_slice(&f.data[uv_base + y * s..uv_base + y * s + w]);
            }
            f.width = w as u32;
            f.height = h as u32;
            f.stride = w as u32;
            f.data = data;
            f
        };
        assert_eq!(rotated.data, tight_original.data);

        // One clockwise turn swaps dimensions and maps top-left luma/UV correctly.
        let mut once = nv12_pattern(6, 4, 10);
        assert!(rotate_nv12_frame_clockwise(&mut once, 1));
        assert_eq!((once.width, once.height), (4, 6));
        // source (x=1,y=0) -> dest (x=3,y=1)
        assert_eq!(once.data[1 * 4 + 3], (0 * 17 + 1 * 3 + 1) as u8);
        let src_uv = 10 * 4; // source UV row 0, pair 0
        let dst_uv = 4 * 6;
        // source pair (sx=0, sy=0) -> dest (x=1, y=0)
        assert_eq!(
            once.data[dst_uv + 1 * 2],
            nv12_pattern(6, 4, 10).data[src_uv]
        );
        assert_eq!(
            once.data[dst_uv + 1 * 2 + 1],
            nv12_pattern(6, 4, 10).data[src_uv + 1]
        );
        // 3 turns clockwise == 1 turn counter-clockwise
        let mut reverse = nv12_pattern(6, 4, 10);
        assert!(rotate_nv12_frame_clockwise(&mut reverse, 3));
        assert_eq!((reverse.width, reverse.height), (4, 6));
        assert_eq!(reverse.data[0 * 4 + 0], original.data[0 * 10 + 5]);
        // odd-sized NV12 is rejected without modifying the frame
        let mut odd = nv12_pattern(6, 4, 10);
        odd.width = 5;
        let before = odd.data.clone();
        assert!(!rotate_nv12_frame_clockwise(&mut odd, 1));
        assert_eq!(odd.data, before);
    }

    #[test]
    fn mailbox_reports_zero_fps_when_frames_stop() {
        let mailbox = FrameMailbox::new(None).unwrap();
        assert_eq!(mailbox.stats().fps, 0.0);
        mailbox.publish(nv12_pattern(4, 4, 4));
        assert!(mailbox.stats().fps >= 0.0);
        *mailbox.last_publish.lock().unwrap() = Instant::now() - Duration::from_secs(5);
        assert_eq!(mailbox.stats().fps, 0.0);
    }
}
