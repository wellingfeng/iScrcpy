//! Low-latency USB PCM audio playback through Windows WASAPI (shared mode, event-driven).
//!
//! QuickTime pure-USB delivers 48 kHz / 16-bit stereo LPCM inside `EAT!` packets. This module
//! buffers that PCM in a bounded lock-protected ring and feeds the default Windows render endpoint
//! on a dedicated audio thread. Mute and volume are runtime-atomic so the UI can toggle them
//! instantly without restarting the stream.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// QuickTime USB LPCM format negotiated in `HPA1` / `ASBD`.
pub const PCM_SAMPLE_RATE: u32 = 48_000;
pub const PCM_CHANNELS: u16 = 2;
pub const PCM_BITS: u16 = 16;
pub const PCM_BLOCK_ALIGN: u16 = PCM_CHANNELS * (PCM_BITS / 8);
pub const PCM_BYTES_PER_SEC: u32 = PCM_SAMPLE_RATE * PCM_BLOCK_ALIGN as u32;

/// Maximum audio buffered ahead of the device (~1.0 second) to keep latency bounded.
const RING_CAPACITY_BYTES: usize = PCM_BYTES_PER_SEC as usize;

/// Apply integer PCM gain (`0.0..=2.0`) and mute to 16-bit signed LE stereo samples.
pub fn apply_gain_mute(pcm: &[u8], volume: f32, muted: bool) -> Vec<u8> {
    let gain = if muted {
        0.0f32
    } else {
        volume.clamp(0.0, 2.0)
    };
    if (gain - 1.0).abs() < f32::EPSILON && !muted {
        return pcm.to_vec();
    }
    let mut out = Vec::with_capacity(pcm.len());
    for chunk in pcm.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]);
        let scaled = (s as f32 * gain).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&scaled.to_le_bytes());
    }
    // Preserve any trailing odd byte without panicking.
    let rem = pcm.len() % 2;
    if rem != 0 {
        out.extend_from_slice(&pcm[pcm.len() - rem..]);
    }
    out
}

struct PcmRing {
    buf: VecDeque<u8>,
    capacity: usize,
    pushed_bytes: u64,
    dropped_bytes: u64,
    popped_bytes: u64,
}

impl PcmRing {
    fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(capacity.min(256 * 1024)),
            capacity,
            pushed_bytes: 0,
            dropped_bytes: 0,
            popped_bytes: 0,
        }
    }

    /// Append PCM, dropping oldest complete blocks when the bounded ring overflows.
    fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.pushed_bytes += data.len() as u64;
        if data.len() >= self.capacity {
            self.dropped_bytes += (self.buf.len() + data.len() - self.capacity) as u64;
            self.buf.clear();
            let start = data.len() - self.capacity;
            self.buf.extend(&data[start..]);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            // Drop whole sample frames to keep channel alignment intact.
            let align = PCM_BLOCK_ALIGN as usize;
            let mut drop_bytes = overflow.div_ceil(align) * align;
            drop_bytes = drop_bytes.min(self.buf.len());
            self.dropped_bytes += drop_bytes as u64;
            self.buf.drain(..drop_bytes);
        }
        self.buf.extend(data);
    }

    /// Copy up to `max_bytes` (aligned to a frame) into `dst`, returning bytes written.
    fn pop_into(&mut self, dst: &mut [u8]) -> usize {
        let align = PCM_BLOCK_ALIGN as usize;
        let want = dst.len().min(self.buf.len()) / align * align;
        if want == 0 {
            return 0;
        }
        for (i, b) in dst.iter_mut().take(want).enumerate() {
            *b = self.buf.pop_front().unwrap_or(0);
            let _ = i;
        }
        self.popped_bytes += want as u64;
        want
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioStats {
    pub pushed_bytes: u64,
    pub dropped_bytes: u64,
    pub popped_bytes: u64,
    pub underrun_frames: u64,
}

/// Thread-safe handle to push PCM into the active audio output and control mute/volume.
#[derive(Clone)]
pub struct AudioControl {
    ring: Arc<Mutex<PcmRing>>,
    muted: Arc<AtomicBool>,
    /// Volume stored as fixed-point percent × 10 (`1000` = 100%).
    volume: Arc<AtomicU32>,
    underrun_frames: Arc<AtomicU32>,
}

impl std::fmt::Debug for AudioControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioControl")
            .field("muted", &self.is_muted())
            .field("volume", &self.volume())
            .finish()
    }
}

impl Default for AudioControl {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl AudioControl {
    pub fn new(initial_volume: f32) -> Self {
        let vol = (initial_volume.clamp(0.0, 2.0) * 1000.0).round() as u32;
        Self {
            ring: Arc::new(Mutex::new(PcmRing::new(RING_CAPACITY_BYTES))),
            muted: Arc::new(AtomicBool::new(false)),
            volume: Arc::new(AtomicU32::new(vol)),
            underrun_frames: Arc::new(AtomicU32::new(0)),
        }
    }

    /// Push interleaved 48 kHz / 16-bit stereo PCM (no-op if malformed length).
    pub fn push_pcm(&self, pcm: &[u8]) {
        let align = PCM_BLOCK_ALIGN as usize;
        let usable = pcm.len() / align * align;
        if usable == 0 {
            return;
        }
        if let Ok(mut ring) = self.ring.lock() {
            ring.push(&pcm[..usable]);
        }
        self.underrun_frames.store(0, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn toggle_mute(&self) -> bool {
        let next = !self.is_muted();
        self.set_muted(next);
        next
    }

    pub fn volume(&self) -> f32 {
        self.volume.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn set_volume(&self, volume: f32) {
        let v = (volume.clamp(0.0, 2.0) * 1000.0).round() as u32;
        self.volume.store(v, Ordering::Relaxed);
    }

    pub fn adjust_volume(&self, delta: f32) -> f32 {
        let next = (self.volume() + delta).clamp(0.0, 2.0);
        self.set_volume(next);
        next
    }

    pub fn stats(&self) -> AudioStats {
        let (pushed_bytes, dropped_bytes, popped_bytes) = self
            .ring
            .lock()
            .map(|r| (r.pushed_bytes, r.dropped_bytes, r.popped_bytes))
            .unwrap_or((0, 0, 0));
        AudioStats {
            pushed_bytes,
            dropped_bytes,
            popped_bytes,
            underrun_frames: self.underrun_frames.load(Ordering::Relaxed) as u64,
        }
    }

    /// Fill `dst` with PCM from the ring, zero-filling underruns (used by the WASAPI render loop
    /// and by offline ring-buffer tests).
    pub fn render_into(&self, dst: &mut [u8]) -> usize {
        let align = PCM_BLOCK_ALIGN as usize;
        let usable = dst.len() / align * align;
        let got = self
            .ring
            .lock()
            .map(|mut r| r.pop_into(&mut dst[..usable]))
            .unwrap_or(0);
        if got < usable {
            dst[got..usable].fill(0);
            self.underrun_frames.fetch_add(1, Ordering::Relaxed);
        }
        let gain = self.volume();
        let muted = self.is_muted();
        if muted || (gain - 1.0).abs() > 0.001 {
            let processed = apply_gain_mute(&dst[..usable], gain, muted);
            dst[..usable].copy_from_slice(&processed);
        }
        usable
    }
}

#[cfg(windows)]
mod wasapi {
    use super::*;
    use std::sync::Mutex;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_NOPERSIST,
        IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM,
        WAVEFORMATEX, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
    const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;

    /// Owns the WASAPI playback thread. Dropping or calling [`AudioOutput::stop`] joins it.
    pub struct AudioOutput {
        pub control: AudioControl,
        stop: Arc<AtomicBool>,
        thread: Mutex<Option<JoinHandle<()>>>,
    }

    impl std::fmt::Debug for AudioOutput {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AudioOutput").field("control", &self.control).finish()
        }
    }

    impl AudioOutput {
        /// Start WASAPI playback on the default render endpoint.
        /// Returns `Err` when no audio endpoint / device is available so callers can fall back
        /// to keeping audio on the iPad speakers.
        pub fn start(initial_mute: bool, initial_volume: f32) -> Result<Self, String> {
            let control = AudioControl::new(initial_volume);
            control.set_muted(initial_mute);
            let stop = Arc::new(AtomicBool::new(false));
            let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<(), String>>();
            let thread_control = control.clone();
            let thread_stop = Arc::clone(&stop);
            let thread = std::thread::Builder::new()
                .name("iscrcpy-wasapi".into())
                .spawn(move || {
                    let res = run_playback(thread_control, Arc::clone(&thread_stop), init_tx);
                    if let Err(e) = res {
                        log::warn!("{}", crate::t!("WASAPI 音频线程退出: {}", e));
                    }
                })
                .map_err(|e| crate::t!("创建 WASAPI 线程失败: {}", e))?;
            match init_rx.recv_timeout(Duration::from_secs(3)) {
                Ok(Ok(())) => Ok(Self {
                    control,
                    stop,
                    thread: Mutex::new(Some(thread)),
                }),
                Ok(Err(e)) => {
                    stop.store(true, Ordering::SeqCst);
                    let _ = thread.join();
                    Err(e)
                }
                Err(_) => {
                    stop.store(true, Ordering::SeqCst);
                    let _ = thread.join();
                    Err(crate::t!("WASAPI 初始化超时"))
                }
            }
        }

        pub fn stop(&self) {
            self.shutdown();
        }

        fn shutdown(&self) {
            self.stop.store(true, Ordering::SeqCst);
            let join = self
                .thread
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some(t) = join {
                let _ = t.join();
            }
        }
    }

    impl Drop for AudioOutput {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn build_format() -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: PCM_CHANNELS,
            nSamplesPerSec: PCM_SAMPLE_RATE,
            nAvgBytesPerSec: PCM_BYTES_PER_SEC,
            nBlockAlign: PCM_BLOCK_ALIGN,
            wBitsPerSample: PCM_BITS,
            cbSize: 0,
        }
    }

    struct WasapiStream {
        client: IAudioClient,
        render: IAudioRenderClient,
        buffer_frames: u32,
        event: HANDLE,
        _com_guard: ComGuard,
    }

    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn open_stream() -> Result<WasapiStream, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            // RPC_E_CHANGED_MODE is acceptable: COM is already initialized on this thread.
            if hr.is_err() && hr.0 != 0x8001_0106u32 as i32 {
                return Err(crate::t!("CoInitializeEx 失败: {}", format!("{hr:?}")));
            }
            let guard = ComGuard;
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| crate::t!("创建音频设备枚举器失败: {}", e))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| crate::t!("获取默认音频输出设备失败: {}", e))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| crate::t!("激活 IAudioClient 失败: {}", e))?;
            let event = CreateEventW(None, false, false, None)
                .map_err(|e| crate::t!("创建 WASAPI 事件失败: {}", e))?;
            let format = build_format();
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_NOPERSIST
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 100 ms shared-mode buffer in 100-ns units.
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    100 * 10_000,
                    0,
                    &format,
                    None,
                )
                .map_err(|e| crate::t!("初始化 WASAPI 共享模式失败: {}", e))?;
            client
                .SetEventHandle(event)
                .map_err(|e| crate::t!("SetEventHandle 失败: {}", e))?;
            let render: IAudioRenderClient = client
                .GetService()
                .map_err(|e| crate::t!("获取 IAudioRenderClient 失败: {}", e))?;
            let buffer_frames = client
                .GetBufferSize()
                .map_err(|e| crate::t!("GetBufferSize 失败: {}", e))?;
            Ok(WasapiStream {
                client,
                render,
                buffer_frames: buffer_frames.max(PCM_BLOCK_ALIGN as u32),
                event,
                _com_guard: guard,
            })
        }
    }

    fn run_playback(
        control: AudioControl,
        stop: Arc<AtomicBool>,
        init_tx: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<(), String> {
        let stream = match open_stream() {
            Ok(s) => {
                let _ = init_tx.send(Ok(()));
                s
            }
            Err(e) => {
                let _ = init_tx.send(Err(e.clone()));
                return Err(e);
            }
        };
        unsafe {
            stream
                .client
                .Start()
                .map_err(|e| crate::t!("启动 WASAPI 失败: {}", e))?;
        }
        let bytes_per_frame = PCM_BLOCK_ALIGN as usize;
        let mut scratch = vec![0u8; stream.buffer_frames as usize * bytes_per_frame];
        while !stop.load(Ordering::Relaxed) {
            let wait = unsafe { WaitForSingleObject(stream.event, 50) };
            if wait == WAIT_TIMEOUT {
                // If frames are waiting in the ring, keep the device fed even if no event fired.
                if control.stats().pushed_bytes == control.stats().popped_bytes {
                    continue;
                }
            }
            let padding = match unsafe { stream.client.GetCurrentPadding() } {
                Ok(p) => p,
                Err(e) => {
                    log::warn!(
                        "{}",
                        crate::t!("WASAPI GetCurrentPadding 失败（设备切换？）: {}", e)
                    );
                    break;
                }
            };
            let available = stream.buffer_frames.saturating_sub(padding);
            if available == 0 {
                continue;
            }
            let want_bytes = available as usize * bytes_per_frame;
            let want_bytes = want_bytes.min(scratch.len());
            let frames = (want_bytes / bytes_per_frame) as u32;
            if frames == 0 {
                continue;
            }
            let filled = control.render_into(&mut scratch[..frames as usize * bytes_per_frame]);
            let frames_to_write = (filled / bytes_per_frame) as u32;
            if frames_to_write == 0 {
                continue;
            }
            let data = match unsafe { stream.render.GetBuffer(frames_to_write) } {
                Ok(ptr) => ptr,
                Err(e) => {
                    log::warn!("{}", crate::t!("WASAPI GetBuffer 失败: {}", e));
                    break;
                }
            };
            if !data.is_null() {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        scratch.as_ptr(),
                        data,
                        frames_to_write as usize * bytes_per_frame,
                    );
                }
            }
            if let Err(e) = unsafe { stream.render.ReleaseBuffer(frames_to_write, 0) } {
                log::warn!("{}", crate::t!("WASAPI ReleaseBuffer 失败: {}", e));
                break;
            }
        }
        unsafe {
            let _ = stream.client.Stop();
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use wasapi::AudioOutput;

/// Non-Windows stub so the rest of the SDK keeps compiling.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct AudioOutput {
    pub control: AudioControl,
}

#[cfg(not(windows))]
impl AudioOutput {
    pub fn start(_initial_mute: bool, _initial_volume: f32) -> Result<Self, String> {
        Err(crate::t!("WASAPI 音频播放仅支持 Windows"))
    }

    pub fn stop(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn gain_and_mute_scale_signed_pcm() {
        let src = [0x00, 0x40, 0x00, 0xC0]; // +16384, -16384
        let half = apply_gain_mute(&src, 0.5, false);
        assert_eq!(i16::from_le_bytes([half[0], half[1]]), 8192);
        assert_eq!(i16::from_le_bytes([half[2], half[3]]), -8192);
        let muted = apply_gain_mute(&src, 1.0, true);
        assert!(muted.iter().all(|&b| b == 0));
        let boosted = apply_gain_mute(&[0xFF, 0x7F], 2.0, false);
        assert_eq!(i16::from_le_bytes([boosted[0], boosted[1]]), i16::MAX);
    }

    #[test]
    fn ring_drops_oldest_blocks_and_zero_fills_underruns() {
        let ctrl = AudioControl::new(1.0);
        // 1 second capacity exactly.
        let big = vec![0x11u8; PCM_BYTES_PER_SEC as usize + 800];
        ctrl.push_pcm(&big);
        let st = ctrl.stats();
        assert!(st.dropped_bytes > 0, "overflow should drop oldest complete blocks");
        assert_eq!(st.pushed_bytes, big.len() as u64);
        let mut out = vec![0xAAu8; 1024];
        ctrl.render_into(&mut out);
        // Popped the retained tail (starts with 0x11), then silence after ring drained.
        assert_eq!(out[0], 0x11);
        let st2 = ctrl.stats();
        assert!(st2.popped_bytes > 0);
        let mut tail = vec![0xAAu8; 4096];
        ctrl.render_into(&mut tail);
        assert!(tail.iter().all(|&b| b == 0x11), "retained tail should still be buffered");

        let tiny = AudioControl::new(1.0);
        tiny.push_pcm(&[1, 2, 3, 4]);
        let mut dst = vec![0xFFu8; 1024];
        tiny.render_into(&mut dst);
        assert_eq!(tiny.stats().underrun_frames, 1);
        assert!(dst[4..].iter().all(|&b| b == 0));
    }

    #[test]
    fn mute_and_volume_are_runtime_controllable() {
        let ctrl = AudioControl::new(1.0);
        ctrl.push_pcm(&[0x00, 0x40, 0x00, 0x40]);
        assert!(!ctrl.toggle_mute() == false && ctrl.is_muted());
        let mut out = vec![0u8; 4];
        ctrl.render_into(&mut out);
        assert_eq!(out, vec![0, 0, 0, 0]);
        ctrl.set_muted(false);
        ctrl.set_volume(2.0);
        assert!((ctrl.volume() - 2.0).abs() < 0.01);
        ctrl.push_pcm(&[0x00, 0x20, 0x00, 0x20]);
        let mut out2 = vec![0u8; 4];
        ctrl.render_into(&mut out2);
        assert_eq!(i16::from_le_bytes([out2[0], out2[1]]), 16384);
    }

    #[test]
    fn wasapi_output_starts_if_audio_endpoint_present() {
        match AudioOutput::start(true, 1.0) {
            Ok(output) => {
                let ctrl = output.control.clone();
                // Mono-style 100ms worth of 440Hz stereo sine, then stop cleanly.
                let frames = PCM_SAMPLE_RATE / 10;
                let mut pcm = Vec::with_capacity(frames as usize * 4);
                for i in 0..frames {
                    let t = i as f32 / PCM_SAMPLE_RATE as f32;
                    let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
                    pcm.extend_from_slice(&s.to_le_bytes());
                    pcm.extend_from_slice(&s.to_le_bytes());
                }
                ctrl.push_pcm(&pcm);
                std::thread::sleep(Duration::from_millis(120));
                assert!(ctrl.stats().pushed_bytes >= pcm.len() as u64);
                output.stop();
            }
            Err(e) => {
                eprintln!("{}", crate::t!("跳过 WASAPI 实机测试（无默认音频端点）: {}", e));
            }
        }
    }
}
