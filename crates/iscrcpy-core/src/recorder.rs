//! Pure-Rust MP4 recorder with hot start/stop and H.264/HEVC + AAC muxing.
//!
//! - Video: Annex-B access units are converted to 4-byte length-prefixed AVCC/HVCC samples and
//!   muxed with an `avcC`/`hvcC` decoder configuration box built from SPS/PPS/VPS.
//! - Audio: 48 kHz / 16-bit stereo LPCM is encoded to AAC-LC with the built-in Windows Media
//!   Foundation AAC encoder and muxed as an `mp4a` track with `esds` AudioSpecificConfig.
//! - Streaming layout: `ftyp` + `mdat` (16-byte large-size header) + samples written as they
//!   arrive + `moov` finalized on stop. Memory stays O(samples metadata), not O(file size).
//! - Hot start/stop is thread-safe: call [`Recorder::start`] / [`Recorder::stop`] from the UI
//!   thread while producing threads call [`Recorder::push_video`] / [`Recorder::push_pcm`].

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::error::{IscrcpyError, Result};
use crate::video::VideoCodec;

/// Codec configuration delivered alongside the encoded video access units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTrackConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl VideoTrackConfig {
    fn same_stream(&self, other: &Self) -> bool {
        self.codec == other.codec
            && self.width == other.width
            && self.height == other.height
            && self.sps == other.sps
            && self.pps == other.pps
            && self.vps == other.vps
    }
}

#[derive(Debug, Clone)]
pub struct RecorderSnapshot {
    pub recording: bool,
    pub path: Option<PathBuf>,
    pub part: u32,
    pub video_samples: u64,
    pub audio_samples: u64,
    pub bytes_written: u64,
    pub last_error: Option<String>,
}

impl Default for RecorderSnapshot {
    fn default() -> Self {
        Self {
            recording: false,
            path: None,
            part: 0,
            video_samples: 0,
            audio_samples: 0,
            bytes_written: 0,
            last_error: None,
        }
    }
}

/// Shared hot-recording controller attached to a session / tab.
pub struct Recorder {
    state: Mutex<RecState>,
    bytes_written: AtomicU64,
}

struct RecState {
    active: Option<ActiveRecording>,
    base_path: Option<PathBuf>,
    part: u32,
    last_error: Option<String>,
    video_samples_total: u64,
    audio_samples_total: u64,
}

struct ActiveRecording {
    path: PathBuf,
    file: File,
    mdat_box_offset: u64,
    data_bytes: u64,
    video: Option<VideoTrackState>,
    audio: Option<AudioTrackState>,
    aac: Option<AacEncoder>,
    aac_failed: bool,
    pcm_pending: Vec<u8>,
}

struct VideoTrackState {
    config: VideoTrackConfig,
    rotation_turns: u8,
    samples: Vec<VideoSample>,
    first_pts_us: Option<u64>,
}

struct VideoSample {
    offset: u64,
    size: u32,
    pts_us: u64,
    key: bool,
}

struct AudioTrackState {
    sample_rate: u32,
    channels: u16,
    samples: Vec<AudioSample>,
}

struct AudioSample {
    offset: u64,
    size: u32,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RecState {
                active: None,
                base_path: None,
                part: 0,
                last_error: None,
                video_samples_total: 0,
                audio_samples_total: 0,
            }),
            bytes_written: AtomicU64::new(0),
        }
    }

    pub fn new_shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    pub fn is_recording(&self) -> bool {
        self.state.lock().map(|s| s.active.is_some()).unwrap_or(false)
    }

    pub fn current_path(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.active.as_ref().map(|a| a.path.clone()))
    }

    pub fn snapshot(&self) -> RecorderSnapshot {
        match self.state.lock() {
            Ok(s) => RecorderSnapshot {
                recording: s.active.is_some(),
                path: s.active.as_ref().map(|a| a.path.clone()),
                part: s.part,
                video_samples: s.video_samples_total
                    + s.active.as_ref().and_then(|a| a.video.as_ref()).map(|v| v.samples.len() as u64).unwrap_or(0),
                audio_samples: s.audio_samples_total
                    + s.active.as_ref().and_then(|a| a.audio.as_ref()).map(|v| v.samples.len() as u64).unwrap_or(0),
                bytes_written: self.bytes_written.load(Ordering::Relaxed),
                last_error: s.last_error.clone(),
            },
            Err(_) => RecorderSnapshot::default(),
        }
    }

    /// Begin (or restart) recording to `path`. Any previous active recording is finalized first.
    pub fn start(&self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        let mut st = self
            .state
            .lock()
            .map_err(|_| IscrcpyError::Video(crate::t!("录制器状态锁损坏")))?;
        if st.active.is_some() {
            let _ = finalize_active(&mut st, &self.bytes_written);
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let active = ActiveRecording::create(path.clone())
            .map_err(|e| IscrcpyError::Video(crate::t!("启动 MP4 录制失败: {}", e)))?;
        st.base_path = Some(path);
        st.part = 1;
        st.active = Some(active);
        st.last_error = None;
        st.video_samples_total = 0;
        st.audio_samples_total = 0;
        Ok(())
    }

    /// Stop the active recording, finalize `moov`, and return the produced file path.
    pub fn stop(&self) -> Result<Option<PathBuf>> {
        let mut st = self
            .state
            .lock()
            .map_err(|_| IscrcpyError::Video(crate::t!("录制器状态锁损坏")))?;
        match finalize_active(&mut st, &self.bytes_written) {
            Ok(p) => {
                st.active = None;
                Ok(p)
            }
            Err(e) => {
                st.last_error = Some(e.to_string());
                st.active = None;
                Err(IscrcpyError::Video(crate::t!("结束 MP4 录制失败: {}", e)))
            }
        }
    }

    /// Push one encoded Annex-B access unit. No-op while idle.
    pub fn push_video(
        &self,
        config: &VideoTrackConfig,
        annexb: &[u8],
        pts_us: u64,
        keyframe: bool,
        rotation_turns: u8,
    ) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if st.active.is_none() {
            return;
        }
        if annexb.is_empty() {
            return;
        }
        let need_rotate_type = st
            .active
            .as_ref()
            .and_then(|a| a.video.as_ref())
            .is_some_and(|v| !v.config.same_stream(config));
        if need_rotate_type {
            let base = st
                .active
                .as_ref()
                .map(|a| a.path.clone())
                .unwrap_or_default();
            let base = st
                .base_path
                .clone()
                .unwrap_or(base);
            let next_path = next_part_path(
                &base,
                st.part + 1,
            );
            log::info!(
                "{}",
                crate::t!("录制中视频参数发生变化，切分新分段: {}", next_path.display())
            );
            match finalize_active(&mut st, &self.bytes_written) {
                Ok(_) => {
                    let (v_count, a_count) = st
                        .active
                        .as_ref()
                        .map(|a| {
                            (
                                a.video.as_ref().map(|v| v.samples.len() as u64).unwrap_or(0),
                                a.audio.as_ref().map(|v| v.samples.len() as u64).unwrap_or(0),
                            )
                        })
                        .unwrap_or((0, 0));
                    st.video_samples_total += v_count;
                    st.audio_samples_total += a_count;
                    st.part += 1;
                    match ActiveRecording::create(next_path) {
                        Ok(a) => st.active = Some(a),
                        Err(e) => {
                            st.last_error = Some(e);
                            st.active = None;
                            return;
                        }
                    }
                }
                Err(e) => {
                    log::warn!("{}", crate::t!("切分录制分段失败: {}", e));
                    return;
                }
            }
        }
        let sample_data = match annexb_to_avcc(annexb, config.codec) {
            Some(d) if !d.is_empty() => d,
            _ => return,
        };
        let rel_pts = {
            let Some(active) = st.active.as_mut() else {
                return;
            };
            let video = active.video.get_or_insert_with(|| VideoTrackState {
                config: config.clone(),
                rotation_turns,
                samples: Vec::new(),
                first_pts_us: None,
            });
            video.rotation_turns = rotation_turns & 3;
            if video.samples.is_empty() && !keyframe {
                // Wait for the first random-access frame so the MP4 starts cleanly.
                return;
            }
            if video.first_pts_us.is_none() {
                video.first_pts_us = Some(pts_us);
            }
            pts_us.saturating_sub(video.first_pts_us.unwrap_or(0))
        };
        let write_res = {
            let Some(active) = st.active.as_mut() else {
                return;
            };
            active.write_sample(&sample_data)
        };
        match write_res {
            Ok(offset) => {
                if let Some(video) = st.active.as_mut().and_then(|a| a.video.as_mut()) {
                    video.samples.push(VideoSample {
                        offset,
                        size: sample_data.len() as u32,
                        pts_us: rel_pts,
                        key: keyframe,
                    });
                }
                let _ = self
                    .bytes_written
                    .fetch_add(sample_data.len() as u64, Ordering::Relaxed);
            }
            Err(e) => {
                st.last_error = Some(crate::t!("写入视频样本失败: {}", e));
            }
        }
    }

    /// Push interleaved 48 kHz / 16-bit stereo LPCM. No-op while idle.
    pub fn push_pcm(&self, pcm: &[u8]) {
        if pcm.is_empty() {
            return;
        }
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        let Some(active) = st.active.as_mut() else {
            return;
        };
        if active.aac.is_none() && !active.aac_failed {
            match AacEncoder::new(48_000, 2) {
                Ok(enc) => {
                    active.aac = Some(enc);
                    active.audio = Some(AudioTrackState {
                        sample_rate: 48_000,
                        channels: 2,
                        samples: Vec::new(),
                    });
                }
                Err(e) => {
                    active.aac_failed = true;
                    log::warn!(
                        "{}",
                        crate::t!("AAC 编码器初始化失败，本次录制将仅含视频: {}", e)
                    );
                }
            }
        }
        if active.aac.is_none() {
            return;
        }
        active.pcm_pending.extend_from_slice(pcm);
        let frame_bytes = 1024 * 4usize; // 1024 frames × 4 bytes (stereo 16-bit)
        let mut write_err: Option<String> = None;
        while active.pcm_pending.len() >= frame_bytes {
            let frame: Vec<u8> = active.pcm_pending.drain(..frame_bytes).collect();
            let encoded = active
                .aac
                .as_mut()
                .map(|enc| enc.encode_frame(&frame))
                .unwrap_or_default();
            if let Err(e) = active.write_aac_frames(encoded) {
                write_err = Some(crate::t!("写入 AAC 样本失败: {}", e));
            }
        }
        if write_err.is_some() {
            st.last_error = write_err;
        }
    }

    /// Number of bytes written into the current `mdat` payload (telemetry for tests).
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written.load(Ordering::Relaxed)
    }
}

impl ActiveRecording {
    fn create(path: PathBuf) -> std::result::Result<Self, String> {
        let mut file =
            File::create(&path).map_err(|e| crate::t!("创建 {} 失败: {}", path.display(), e))?;
        // ftyp box: isom / iso2 / avc1 / mp41
        let mut ftyp = Vec::new();
        write_box(&mut ftyp, b"ftyp", &{
            let mut p = Vec::new();
            p.extend_from_slice(b"isom");
            p.extend_from_slice(&0x200u32.to_be_bytes());
            for brand in [b"isom", b"iso2", b"avc1", b"mp41"] {
                p.extend_from_slice(brand);
            }
            p
        });
        file.write_all(&ftyp).map_err(|e| crate::t!("写入 ftyp 失败: {}", e))?;
        let mdat_box_offset = file
            .stream_position()
            .map_err(|e| crate::t!("获取文件位置失败: {}", e))?;
        // 16-byte large-size mdat header: size=1, 'mdat', 64-bit largesize placeholder.
        let mut header = Vec::with_capacity(16);
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(b"mdat");
        header.extend_from_slice(&16u64.to_be_bytes());
        file.write_all(&header)
            .map_err(|e| crate::t!("写入 mdat 头失败: {}", e))?;
        Ok(Self {
            path,
            file,
            mdat_box_offset,
            data_bytes: 0,
            video: None,
            audio: None,
            aac: None,
            aac_failed: false,
            pcm_pending: Vec::new(),
        })
    }

    fn write_sample(&mut self, data: &[u8]) -> std::io::Result<u64> {
        let offset = self.file.stream_position()?;
        self.file.write_all(data)?;
        self.data_bytes += data.len() as u64;
        Ok(offset)
    }

    fn write_aac_frames(&mut self, frames: Vec<Vec<u8>>) -> std::io::Result<()> {
        if self.audio.is_none() {
            return Ok(());
        }
        for frame in frames {
            if frame.is_empty() {
                continue;
            }
            let offset = self.write_sample(&frame)?;
            if let Some(audio) = self.audio.as_mut() {
                audio.samples.push(AudioSample {
                    offset,
                    size: frame.len() as u32,
                });
            }
        }
        Ok(())
    }

    /// Encode any leftover PCM (zero padded), drain encoder, and write final `moov`.
    fn finalize(&mut self) -> std::result::Result<(), String> {
        if let Some(mut enc) = self.aac.take() {
            let frame_bytes = 1024 * 4usize;
            if !self.pcm_pending.is_empty() {
                let mut last = std::mem::take(&mut self.pcm_pending);
                if last.len() < frame_bytes {
                    last.resize(frame_bytes, 0);
                }
                let encoded = enc.encode_frame(&last);
                self.write_aac_frames(encoded)
                    .map_err(|e| crate::t!("写入尾部 AAC 失败: {}", e))?;
            }
            let drained = enc.finish();
            self.write_aac_frames(drained)
                .map_err(|e| crate::t!("写入结尾 AAC 失败: {}", e))?;
        }
        let end_of_mdat = self
            .file
            .stream_position()
            .map_err(|e| crate::t!("获取 mdat 结尾位置失败: {}", e))?;
        let mdat_size = end_of_mdat - self.mdat_box_offset;
        // Patch the 64-bit largesize at offset+8; size field stays 1 ('large size').
        self.file
            .seek(SeekFrom::Start(self.mdat_box_offset + 8))
            .map_err(|e| crate::t!("定位 mdat 头失败: {}", e))?;
        self.file
            .write_all(&mdat_size.to_be_bytes())
            .map_err(|e| crate::t!("回写 mdat 大小失败: {}", e))?;
        self.file
            .seek(SeekFrom::Start(end_of_mdat))
            .map_err(|e| crate::t!("定位 moov 位置失败: {}", e))?;

        let moov = build_moov(self);
        self.file
            .write_all(&moov)
            .map_err(|e| crate::t!("写入 moov 失败: {}", e))?;
        self.file
            .flush()
            .map_err(|e| crate::t!("刷新 MP4 文件失败: {}", e))?;
        Ok(())
    }
}

fn finalize_active(st: &mut RecState, _bytes: &AtomicU64) -> std::result::Result<Option<PathBuf>, String> {
    let Some(active) = st.active.as_mut() else {
        return Ok(None);
    };
    active.finalize()?;
    Ok(Some(active.path.clone()))
}

fn next_part_path(base: &Path, part: u32) -> PathBuf {
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "recording".into());
    let ext = base
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mp4".into());
    let parent = base.parent().unwrap_or_else(|| Path::new(""));
    parent.join(format!("{stem}_part{part}.{ext}"))
}

/// Convert Annex-B (`00 00 00 01` / `00 00 01`) to length-prefixed AVCC/HVCC samples, stripping
/// parameter sets that already live in `avcC`/`hvcC`.
fn annexb_to_avcc(annexb: &[u8], codec: VideoCodec) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(annexb.len() + 16);
    let mut starts: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i + 3 <= annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 {
            if annexb[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
                continue;
            }
            if i + 4 <= annexb.len() && annexb[i + 2] == 0 && annexb[i + 3] == 1 {
                starts.push(i + 4);
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    if starts.is_empty() {
        return None;
    }
    for (idx, &start) in starts.iter().enumerate() {
        let end = starts.get(idx + 1).copied().unwrap_or(annexb.len());
        let mut nal_end = end;
        while nal_end > start && annexb[nal_end - 1] == 0 {
            nal_end -= 1;
        }
        if nal_end <= start {
            continue;
        }
        let nalu = &annexb[start..nal_end];
        let keep = match codec {
            VideoCodec::H264 => !matches!(nalu[0] & 0x1F, 7 | 8 | 9),
            VideoCodec::Hevc => !matches!((nalu[0] >> 1) & 0x3F, 32 | 33 | 34 | 35),
        };
        if !keep {
            continue;
        }
        out.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        out.extend_from_slice(nalu);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

// ============================================================================
// MP4 box serialization
// ============================================================================

fn write_box(out: &mut Vec<u8>, typ: &[u8; 4], payload: &[u8]) {
    let size = 8 + payload.len() as u32;
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(payload);
}

fn full_box(typ: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(4 + payload.len());
    p.push(version);
    p.extend_from_slice(&flags.to_be_bytes()[1..4]);
    p.extend_from_slice(payload);
    let mut out = Vec::with_capacity(8 + p.len());
    write_box(&mut out, typ, &p);
    out
}

fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn write_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn identity_matrix() -> [u32; 9] {
    [
        0x0001_0000,
        0,
        0,
        0,
        0x0001_0000,
        0,
        0,
        0,
        0x4000_0000,
    ]
}

fn rotation_matrix(turns: u8, stored_h: u32) -> [u32; 9] {
    let h = stored_h << 16;
    match turns & 3 {
        1 => [0, 0x0001_0000, 0, 0xFFFF_0000, 0, 0, h, 0, 0x4000_0000],
        2 => [
            0xFFFF_0000,
            0,
            0,
            0,
            0xFFFF_0000,
            0,
            (stored_h << 16).wrapping_sub(0),
            0,
            0x4000_0000,
        ],
        3 => [0, 0xFFFF_0000, 0, 0x0001_0000, 0, 0, 0, 0, 0x4000_0000],
        _ => identity_matrix(),
    }
}

fn build_moov(active: &ActiveRecording) -> Vec<u8> {
    let has_video = active
        .video
        .as_ref()
        .map(|v| !v.samples.is_empty())
        .unwrap_or(false);
    let has_audio = active
        .audio
        .as_ref()
        .map(|a| !a.samples.is_empty())
        .unwrap_or(false);

    let video_info = active.video.as_ref().map(build_video_track_info);
    let audio_info = active.audio.as_ref().map(build_audio_track_info);

    let movie_timescale = 1000u32;
    let mut max_ms = 0u32;
    if let Some(vi) = &video_info {
        let ms = ((vi.duration as u128 * movie_timescale as u128) / vi.timescale.max(1) as u128) as u32;
        max_ms = max_ms.max(ms);
    }
    if let Some(ai) = &audio_info {
        let ms = ((ai.duration as u128 * movie_timescale as u128) / ai.timescale.max(1) as u128) as u32;
        max_ms = max_ms.max(ms);
    }

    let mut mvhd_body = Vec::new();
    write_u32(&mut mvhd_body, 0); // creation_time
    write_u32(&mut mvhd_body, 0); // modification_time
    write_u32(&mut mvhd_body, movie_timescale);
    write_u32(&mut mvhd_body, max_ms);
    write_u32(&mut mvhd_body, 0x0001_0000); // rate 1.0
    write_u16(&mut mvhd_body, 0x0100); // volume 1.0
    mvhd_body.extend_from_slice(&[0u8; 10]); // reserved
    for v in identity_matrix() {
        write_u32(&mut mvhd_body, v);
    }
    mvhd_body.extend_from_slice(&[0u8; 24]); // pre_defined
    let next_track_id = 1
        + u32::from(has_video)
        + u32::from(has_audio);
    write_u32(&mut mvhd_body, next_track_id);
    let mvhd = full_box(b"mvhd", 0, 0, &mvhd_body);

    let mut moov_payload = mvhd;
    if let Some(vi) = &video_info {
        if has_video {
            moov_payload.extend_from_slice(&vi.trak_box(1, movie_timescale, true));
        }
    }
    if let Some(ai) = &audio_info {
        if has_audio {
            let track_id = 1 + u32::from(has_video);
            moov_payload.extend_from_slice(&ai.trak_box(track_id, movie_timescale, false));
        }
    }
    let mut out = Vec::new();
    write_box(&mut out, b"moov", &moov_payload);
    out
}

struct TrackInfo {
    timescale: u32,
    duration: u64,
    tkhd_width: u32,
    tkhd_height: u32,
    tkhd_volume: u16,
    matrix: [u32; 9],
    handler: &'static [u8; 4],
    handler_name: &'static str,
    stsd: Vec<u8>,
    stts: Vec<u8>,
    stss: Option<Vec<u8>>,
    stsz: Vec<u8>,
    chunks: Vec<u64>,
}

impl TrackInfo {
    fn trak_box(&self, track_id: u32, movie_timescale: u32, is_video: bool) -> Vec<u8> {
        let duration_movie = ((self.duration as u128 * movie_timescale as u128)
            / self.timescale.max(1) as u128) as u32;
        let mut tkhd_body = Vec::new();
        write_u32(&mut tkhd_body, 0);
        write_u32(&mut tkhd_body, 0);
        write_u32(&mut tkhd_body, track_id);
        write_u32(&mut tkhd_body, 0);
        write_u32(&mut tkhd_body, duration_movie);
        tkhd_body.extend_from_slice(&[0u8; 8]);
        write_u16(&mut tkhd_body, 0); // layer
        write_u16(&mut tkhd_body, 0); // alternate_group
        write_u16(&mut tkhd_body, self.tkhd_volume);
        write_u16(&mut tkhd_body, 0);
        for v in self.matrix {
            write_u32(&mut tkhd_body, v);
        }
        write_u32(&mut tkhd_body, self.tkhd_width << 16);
        write_u32(&mut tkhd_body, self.tkhd_height << 16);
        let mut trak = full_box(b"tkhd", 0, 0x000007, &tkhd_body);

        let mut mdhd_body = Vec::new();
        write_u32(&mut mdhd_body, 0);
        write_u32(&mut mdhd_body, 0);
        write_u32(&mut mdhd_body, self.timescale);
        write_u32(&mut mdhd_body, self.duration.min(u32::MAX as u64) as u32);
        write_u16(&mut mdhd_body, 0x55C4); // und
        write_u16(&mut mdhd_body, 0);
        let mdhd = full_box(b"mdhd", 0, 0, &mdhd_body);

        let mut hdlr_body = Vec::new();
        write_u32(&mut hdlr_body, 0);
        hdlr_body.extend_from_slice(self.handler);
        hdlr_body.extend_from_slice(&[0u8; 12]);
        hdlr_body.extend_from_slice(self.handler_name.as_bytes());
        hdlr_body.push(0);
        let hdlr = full_box(b"hdlr", 0, 0, &hdlr_body);

        let mhd = if is_video {
            let mut vmhd = Vec::new();
            write_u16(&mut vmhd, 0);
            vmhd.extend_from_slice(&[0u8; 6]);
            full_box(b"vmhd", 0, 1, &vmhd)
        } else {
            full_box(b"smhd", 0, 0, &[0u8; 4])
        };

        let mut url = Vec::new();
        url.push(0);
        url.extend_from_slice(&0x000001u32.to_be_bytes()[1..4]);
        let mut dref_payload = Vec::new();
        write_u32(&mut dref_payload, 1);
        write_box(&mut dref_payload, b"url ", &url);
        let dref = full_box(b"dref", 0, 0, &dref_payload);
        let mut dinf_payload = Vec::new();
        write_box(&mut dinf_payload, b"dinf", &dref);

        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&self.stsd);
        stbl_payload.extend_from_slice(&self.stts);
        if let Some(stss) = &self.stss {
            stbl_payload.extend_from_slice(stss);
        }
        // stsc: one sample per chunk
        let mut stsc_body = Vec::new();
        write_u32(&mut stsc_body, 1);
        write_u32(&mut stsc_body, 1);
        write_u32(&mut stsc_body, 1);
        write_u32(&mut stsc_body, 1);
        stbl_payload.extend_from_slice(&full_box(b"stsc", 0, 0, &stsc_body));
        stbl_payload.extend_from_slice(&self.stsz);

        let co64 = self.chunks.iter().any(|&c| c > u32::MAX as u64);
        let mut stco_body = Vec::new();
        write_u32(&mut stco_body, self.chunks.len() as u32);
        if co64 {
            for &c in &self.chunks {
                write_u64(&mut stco_body, c);
            }
            stbl_payload.extend_from_slice(&full_box(b"co64", 0, 0, &stco_body));
        } else {
            for &c in &self.chunks {
                write_u32(&mut stco_body, c as u32);
            }
            stbl_payload.extend_from_slice(&full_box(b"stco", 0, 0, &stco_body));
        }
        let stbl = {
            let mut out = Vec::new();
            write_box(&mut out, b"stbl", &stbl_payload);
            out
        };
        let mut minf_payload = Vec::new();
        minf_payload.extend_from_slice(&mhd);
        minf_payload.extend_from_slice(&dinf_payload);
        minf_payload.extend_from_slice(&stbl);
        let mut minf = Vec::new();
        write_box(&mut minf, b"minf", &minf_payload);

        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&mdhd);
        mdia_payload.extend_from_slice(&hdlr);
        mdia_payload.extend_from_slice(&minf);
        let mut mdia = Vec::new();
        write_box(&mut mdia, b"mdia", &mdia_payload);

        trak.extend_from_slice(&mdia);
        let mut out = Vec::new();
        write_box(&mut out, b"trak", &trak);
        out
    }
}

fn build_stts(durations: &[u32]) -> Vec<u8> {
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for &d in durations {
        if let Some(last) = entries.last_mut() {
            if last.1 == d {
                last.0 += 1;
                continue;
            }
        }
        entries.push((1, d));
    }
    let mut body = Vec::new();
    write_u32(&mut body, entries.len() as u32);
    for (count, delta) in entries {
        write_u32(&mut body, count);
        write_u32(&mut body, delta);
    }
    full_box(b"stts", 0, 0, &body)
}

fn build_stsz(sizes: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    write_u32(&mut body, 0); // variable sample size
    write_u32(&mut body, sizes.len() as u32);
    for &s in sizes {
        write_u32(&mut body, s);
    }
    full_box(b"stsz", 0, 0, &body)
}

fn build_video_track_info(track: &VideoTrackState) -> TrackInfo {
    let cfg = &track.config;
    let samples = &track.samples;
    let default_dur = 16_667u32;
    let mut durations = Vec::with_capacity(samples.len());
    let mut prev_dur = default_dur;
    for i in 0..samples.len() {
        if i + 1 < samples.len() {
            let delta = samples[i + 1].pts_us.saturating_sub(samples[i].pts_us);
            let d = if delta == 0 || delta > 1_000_000 {
                prev_dur
            } else {
                delta.min(u32::MAX as u64) as u32
            };
            durations.push(d);
            prev_dur = d;
        } else {
            durations.push(prev_dur);
        }
    }
    let duration: u64 = durations.iter().map(|&d| d as u64).sum();
    let sizes: Vec<u32> = samples.iter().map(|s| s.size).collect();
    let chunks: Vec<u64> = samples.iter().map(|s| s.offset).collect();

    let mut stsd_body = Vec::new();
    write_u32(&mut stsd_body, 1); // entry_count
    let (entry_type, config_box) = match cfg.codec {
        VideoCodec::H264 => (b"avc1", build_avcc(cfg)),
        VideoCodec::Hevc => (b"hvc1", build_hvcc(cfg)),
    };
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]);
    write_u16(&mut entry, 1); // data_reference_index
    entry.extend_from_slice(&[0u8; 16]); // pre_defined/reserved/pre_defined[3]
    write_u16(&mut entry, cfg.width as u16);
    write_u16(&mut entry, cfg.height as u16);
    write_u32(&mut entry, 0x0048_0000);
    write_u32(&mut entry, 0x0048_0000);
    write_u32(&mut entry, 0);
    write_u16(&mut entry, 1); // frame_count
    // compressorname: 32 bytes, first byte length
    let mut comp = [0u8; 32];
    comp[0] = 0;
    entry.extend_from_slice(&comp);
    write_u16(&mut entry, 0x0018);
    write_u16(&mut entry, 0xFFFF);
    entry.extend_from_slice(&config_box);
    let mut entry_box = Vec::new();
    write_box(&mut entry_box, entry_type, &entry);
    stsd_body.extend_from_slice(&entry_box);
    let stsd = full_box(b"stsd", 0, 0, &stsd_body);

    let stss = if samples.iter().any(|s| s.key) {
        let keys: Vec<u32> = samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.key)
            .map(|(i, _)| (i + 1) as u32)
            .collect();
        let mut body = Vec::new();
        write_u32(&mut body, keys.len() as u32);
        for k in keys {
            write_u32(&mut body, k);
        }
        Some(full_box(b"stss", 0, 0, &body))
    } else {
        None
    };

    let rotated = track.rotation_turns % 2 == 1;
    let (tkhd_w, tkhd_h) = if rotated {
        (cfg.height, cfg.width)
    } else {
        (cfg.width, cfg.height)
    };

    TrackInfo {
        timescale: 1_000_000,
        duration,
        tkhd_width: tkhd_w,
        tkhd_height: tkhd_h,
        tkhd_volume: 0,
        matrix: rotation_matrix(track.rotation_turns, cfg.height),
        handler: b"vide",
        handler_name: "VideoHandler",
        stsd,
        stts: build_stts(&durations),
        stss,
        stsz: build_stsz(&sizes),
        chunks,
    }
}

fn build_audio_track_info(track: &AudioTrackState) -> TrackInfo {
    let sample_count = track.samples.len() as u64;
    let duration = sample_count * 1024; // 1024 samples per AAC frame @ 48 kHz
    let sizes: Vec<u32> = track.samples.iter().map(|s| s.size).collect();
    let chunks: Vec<u64> = track.samples.iter().map(|s| s.offset).collect();
    let durations = vec![1024u32; track.samples.len()];

    let mut stsd_body = Vec::new();
    write_u32(&mut stsd_body, 1);
    let mut entry = Vec::new();
    entry.extend_from_slice(&[0u8; 6]);
    write_u16(&mut entry, 1);
    entry.extend_from_slice(&[0u8; 8]);
    write_u16(&mut entry, track.channels);
    write_u16(&mut entry, 16);
    write_u16(&mut entry, 0);
    write_u16(&mut entry, 0);
    write_u32(&mut entry, track.sample_rate << 16);
    entry.extend_from_slice(&build_esds(track.sample_rate, track.channels));
    let mut entry_box = Vec::new();
    write_box(&mut entry_box, b"mp4a", &entry);
    stsd_body.extend_from_slice(&entry_box);
    let stsd = full_box(b"stsd", 0, 0, &stsd_body);

    TrackInfo {
        timescale: track.sample_rate,
        duration,
        tkhd_width: 0,
        tkhd_height: 0,
        tkhd_volume: 0x0100,
        matrix: identity_matrix(),
        handler: b"soun",
        handler_name: "SoundHandler",
        stsd,
        stts: build_stts(&durations),
        stss: None,
        stsz: build_stsz(&sizes),
        chunks,
    }
}

fn build_avcc(cfg: &VideoTrackConfig) -> Vec<u8> {
    let sps = cfg.sps.first().map(|v| v.as_slice()).unwrap_or(&[]);
    let mut p = Vec::new();
    p.push(1); // configurationVersion
    p.push(*sps.get(1).unwrap_or(&0x42));
    p.push(*sps.get(2).unwrap_or(&0x00));
    p.push(*sps.get(3).unwrap_or(&0x1F));
    p.push(0xFF); // 6 bits reserved + lengthSizeMinusOne=3
    p.push(0xE0 | (cfg.sps.len().min(31) as u8));
    for s in &cfg.sps {
        write_u16(&mut p, s.len() as u16);
        p.extend_from_slice(s);
    }
    p.push(cfg.pps.len().min(255) as u8);
    for s in &cfg.pps {
        write_u16(&mut p, s.len() as u16);
        p.extend_from_slice(s);
    }
    let mut out = Vec::new();
    write_box(&mut out, b"avcC", &p);
    out
}

fn build_hvcc(cfg: &VideoTrackConfig) -> Vec<u8> {
    let sps = cfg.sps.first().map(|v| v.as_slice()).unwrap_or(&[]);
    // Best-effort profile_tier_level extraction from the first SPS NAL (2-byte NAL header).
    let (profile_space, tier_flag, profile_idc, compat, constraint, level_idc) =
        parse_hevc_ptl(sps).unwrap_or((0, 0, 1, 0, [0u8; 6], 93));
    let mut p = Vec::new();
    p.push(1);
    p.push((profile_space << 6) | (tier_flag << 5) | (profile_idc & 0x1F));
    p.extend_from_slice(&compat.to_le_bytes());
    p.extend_from_slice(&constraint);
    p.push(level_idc);
    write_u16(&mut p, 0xF000); // min_spatial_segmentation_idc
    p.push(0xFC); // parallelismType
    p.push(0xFC | 0); // chromaFormat = 1 (4:2:0)
    p.push(0xF8 | 0); // bitDepthLumaMinus8
    p.push(0xF8 | 0); // bitDepthChromaMinus8
    write_u16(&mut p, 0); // avgFrameRate
    p.push(0x0F); // constantFrameRate/numTemporalLayers/temporalIdNested/lengthSizeMinusOne=3
    let arrays: [(u8, &Vec<Vec<u8>>); 3] = [
        (32, &cfg.vps),
        (33, &cfg.sps),
        (34, &cfg.pps),
    ];
    let present = arrays.iter().filter(|(_, list)| !list.is_empty()).count() as u8;
    p.push(present);
    for (nal_type, list) in arrays {
        if list.is_empty() {
            continue;
        }
        p.push(0x80 | (nal_type & 0x3F));
        write_u16(&mut p, list.len() as u16);
        for n in list {
            write_u16(&mut p, n.len() as u16);
            p.extend_from_slice(n);
        }
    }
    let mut out = Vec::new();
    write_box(&mut out, b"hvcC", &p);
    out
}

/// Minimal bit reader used for HEVC profile_tier_level extraction.
struct BitReader {
    data: Vec<u8>,
    bit: usize,
}

impl BitReader {
    fn new(nal: &[u8]) -> Self {
        // Skip 2-byte NAL header and remove emulation prevention bytes.
        let mut rbsp = Vec::new();
        let mut zeros = 0usize;
        for &b in nal.iter().skip(2) {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            if b == 0 {
                zeros += 1;
            } else {
                zeros = 0;
            }
            rbsp.push(b);
        }
        Self { data: rbsp, bit: 0 }
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.data.get(self.bit / 8)?;
            let bit = (byte >> (7 - (self.bit % 8))) & 1;
            v = (v << 1) | bit as u32;
            self.bit += 1;
        }
        Some(v)
    }
}

fn parse_hevc_ptl(sps: &[u8]) -> Option<(u8, u8, u8, u32, [u8; 6], u8)> {
    if sps.len() < 6 {
        return None;
    }
    let mut r = BitReader::new(sps);
    let _vps_id = r.read_bits(4)?;
    let _max_sub_layers_minus1 = r.read_bits(3)?;
    let _temporal_id_nesting = r.read_bits(1)?;
    let profile_space = r.read_bits(2)? as u8;
    let tier = r.read_bits(1)? as u8;
    let profile_idc = r.read_bits(5)? as u8;
    let compat = r.read_bits(32)?;
    let mut constraint = [0u8; 6];
    for c in &mut constraint {
        *c = r.read_bits(8)? as u8;
    }
    let level = r.read_bits(8)? as u8;
    Some((profile_space, tier, profile_idc, compat, constraint, level))
}

fn build_esds(sample_rate: u32, channels: u16) -> Vec<u8> {
    // AudioSpecificConfig for AAC-LC.
    let freq_idx: u8 = match sample_rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        _ => 3,
    };
    let ch = channels.min(7);
    let asc_bits: u16 = (2u16 << 11) | ((freq_idx as u16) << 7) | ((ch as u16) << 3);
    let asc = [(asc_bits >> 8) as u8, (asc_bits & 0xFF) as u8];

    let mut dsi = vec![0x05, asc.len() as u8];
    dsi.extend_from_slice(&asc);

    let sl = vec![0x06, 1, 0x02];

    let mut dec = Vec::new();
    dec.push(0x04);
    // length filled below
    dec.push(0); // placeholder
    dec.push(0x40); // objectTypeIndication: MPEG-4 Audio
    dec.push(0x15); // streamType=5 (audio), upStream=0, reserved=1
    dec.extend_from_slice(&[0, 0, 0]); // bufferSizeDB
    write_u32(&mut dec, 192_000); // maxBitrate
    write_u32(&mut dec, 128_000); // avgBitrate
    dec.extend_from_slice(&dsi);
    let dec_len = (dec.len() - 2) as u8;
    dec[1] = dec_len;

    let mut es = Vec::new();
    es.push(0x03);
    es.push(0); // placeholder
    write_u16(&mut es, 0); // ES_ID
    es.push(0); // flags
    es.extend_from_slice(&dec);
    es.extend_from_slice(&sl);
    let es_len = (es.len() - 2) as u8;
    es[1] = es_len;

    let mut body = es;
    let mut out = Vec::new();
    write_box(&mut out, b"esds", &{
        let mut p = Vec::with_capacity(4 + body.len());
        p.push(0);
        p.extend_from_slice(&[0, 0, 0]);
        p.append(&mut body);
        p
    });
    out
}

// ============================================================================
// Media Foundation AAC encoder (AAC-LC, 48 kHz stereo, raw payload)
// ============================================================================

#[cfg(windows)]
struct AacEncoder {
    inner: aac_mf::MfAacEncoder,
}

#[cfg(windows)]
impl AacEncoder {
    fn new(sample_rate: u32, channels: u16) -> std::result::Result<Self, String> {
        Ok(Self {
            inner: aac_mf::MfAacEncoder::new(sample_rate, channels)?,
        })
    }

    fn encode_frame(&mut self, pcm: &[u8]) -> Vec<Vec<u8>> {
        self.inner.encode_frame(pcm)
    }

    fn finish(&mut self) -> Vec<Vec<u8>> {
        self.inner.finish()
    }
}

#[cfg(not(windows))]
struct AacEncoder;

#[cfg(not(windows))]
impl AacEncoder {
    fn new(_sample_rate: u32, _channels: u16) -> std::result::Result<Self, String> {
        Err(crate::t!("AAC 编码仅支持 Windows Media Foundation"))
    }
    fn encode_frame(&mut self, _pcm: &[u8]) -> Vec<Vec<u8>> {
        Vec::new()
    }
    fn finish(&mut self) -> Vec<Vec<u8>> {
        Vec::new()
    }
}

#[cfg(windows)]
mod aac_mf {
    use std::mem::ManuallyDrop;
    use std::sync::Once;

    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform, MFAudioFormat_AAC,
        MFAudioFormat_PCM, MFMediaType_Audio, MFT_CATEGORY_AUDIO_ENCODER,
        MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
        MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO,
        MFTEnumEx, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AAC_PAYLOAD_TYPE,
        MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
        MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFSTARTUP_NOSOCKET,
        MFStartup,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};

    static MF_INIT: Once = Once::new();

    fn ensure_mf_started() -> Result<(), String> {
        let mut err = None;
        MF_INIT.call_once(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                err = Some(crate::t!("MFStartup 失败: {}", e));
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        Ok(())
    }

    pub struct MfAacEncoder {
        mft: IMFTransform,
        sample_rate: u32,
        channels: u16,
        frame_index: u64,
        provides_samples: bool,
        output_buf_size: u32,
    }

    unsafe impl Send for MfAacEncoder {}

    impl MfAacEncoder {
        pub fn new(sample_rate: u32, channels: u16) -> Result<Self, String> {
            ensure_mf_started()?;
            if sample_rate != 48_000 {
                return Err(crate::t!("AAC 编码器仅支持 48 kHz（收到 {}）", sample_rate));
            }
            unsafe {
                let input_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Audio,
                    guidSubtype: MFAudioFormat_PCM,
                };
                let output_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Audio,
                    guidSubtype: MFAudioFormat_AAC,
                };
                let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count = 0u32;
                MFTEnumEx(
                    MFT_CATEGORY_AUDIO_ENCODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&input_info),
                    Some(&output_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .map_err(|e| crate::t!("枚举 AAC 编码器 MFT 失败: {}", e))?;
                let mut chosen: Option<IMFTransform> = None;
                if !activates_ptr.is_null() {
                    let activates = std::slice::from_raw_parts(activates_ptr, count as usize);
                    for act in activates.iter().flatten() {
                        if let Ok(t) = act.ActivateObject::<IMFTransform>() {
                            chosen = Some(t);
                            break;
                        }
                    }
                    for i in 0..count as usize {
                        std::ptr::drop_in_place(activates_ptr.add(i));
                    }
                    CoTaskMemFree(Some(activates_ptr as *const _));
                }
                let mft = chosen.ok_or_else(|| crate::t!("系统未找到 AAC 音频编码器 MFT"))?;

                let in_type: IMFMediaType =
                    MFCreateMediaType().map_err(|e| crate::t!("创建 AAC 输入类型失败: {}", e))?;
                in_type
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                    .map_err(|e| e.to_string())?;
                in_type
                    .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                    .map_err(|e| e.to_string())?;
                in_type
                    .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels as u32)
                    .map_err(|e| e.to_string())?;
                in_type
                    .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)
                    .map_err(|e| e.to_string())?;
                in_type
                    .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                    .map_err(|e| e.to_string())?;
                in_type
                    .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels as u32 * 2)
                    .map_err(|e| e.to_string())?;
                in_type
                    .SetUINT32(
                        &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                        sample_rate * channels as u32 * 2,
                    )
                    .map_err(|e| e.to_string())?;

                // Configure output type (AAC, raw payload type 0).
                let mut out_types: Vec<IMFMediaType> = Vec::new();
                let mut idx = 0u32;
                while let Ok(mt) = mft.GetOutputAvailableType(0, idx) {
                    out_types.push(mt);
                    idx += 1;
                }
                if out_types.is_empty() {
                    return Err(crate::t!("AAC 编码器未提供任何输出类型"));
                }
                let aac_type = out_types
                    .iter()
                    .find(|mt| {
                        mt.GetGUID(&MF_MT_SUBTYPE)
                            .map(|g| g == MFAudioFormat_AAC)
                            .unwrap_or(false)
                            && mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok() == Some(channels as u32)
                            && mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok() == Some(sample_rate)
                    })
                    .ok_or_else(|| crate::t!("AAC 编码器未提供 AAC 输出类型"))?
                    .clone();
                let _ = aac_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0);
                mft.SetOutputType(0, &aac_type, 0)
                    .map_err(|e| crate::t!("设置 AAC 输出类型失败: {}", e))?;
                mft.SetInputType(0, &in_type, 0)
                    .map_err(|e| crate::t!("设置 AAC 输入类型失败: {}", e))?;

                let info = mft
                    .GetOutputStreamInfo(0)
                    .map_err(|e| crate::t!("获取 AAC 输出流信息失败: {}", e))?;
                let provides_samples = (info.dwFlags & 0x300) != 0;
                let output_buf_size = info.cbSize.max(64 * 1024);

                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

                Ok(Self {
                    mft,
                    sample_rate,
                    channels,
                    frame_index: 0,
                    provides_samples,
                    output_buf_size,
                })
            }
        }

        pub fn encode_frame(&mut self, pcm: &[u8]) -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            let expected = 1024 * self.channels as usize * 2;
            if pcm.len() < expected {
                return out;
            }
            unsafe {
                let sample = match MFCreateSample() {
                    Ok(s) => s,
                    Err(_) => return out,
                };
                let buffer = match MFCreateMemoryBuffer(expected as u32) {
                    Ok(b) => b,
                    Err(_) => return out,
                };
                let mut ptr: *mut u8 = std::ptr::null_mut();
                if buffer.Lock(&mut ptr, None, None).is_err() || ptr.is_null() {
                    return out;
                }
                std::ptr::copy_nonoverlapping(pcm.as_ptr(), ptr, expected);
                let _ = buffer.Unlock();
                let _ = buffer.SetCurrentLength(expected as u32);
                let _ = sample.AddBuffer(&buffer);
                let frame_ns = (1024u64 * 10_000_000) / self.sample_rate as u64;
                let _ = sample.SetSampleTime((self.frame_index * frame_ns) as i64);
                let _ = sample.SetSampleDuration(frame_ns as i64);

                let mut accepted = self.mft.ProcessInput(0, &sample, 0).is_ok();
                if !accepted {
                    // Drain pending outputs and retry once.
                    out.extend(self.drain_outputs());
                    accepted = self.mft.ProcessInput(0, &sample, 0).is_ok();
                }
                if accepted {
                    self.frame_index += 1;
                    out.extend(self.drain_outputs());
                }
            }
            out
        }

        pub fn finish(&mut self) -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
                out.extend(self.drain_outputs_until_eos());
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            }
            out
        }

        unsafe fn alloc_output_sample(&self) -> Option<IMFSample> {
            let sample = unsafe { MFCreateSample().ok()? };
            let buf = unsafe { MFCreateMemoryBuffer(self.output_buf_size).ok()? };
            unsafe {
                let _ = sample.AddBuffer(&buf);
            }
            Some(sample)
        }

        fn drain_outputs(&mut self) -> Vec<Vec<u8>> {
            self.drain_outputs_inner(16)
        }

        fn drain_outputs_until_eos(&mut self) -> Vec<Vec<u8>> {
            self.drain_outputs_inner(64)
        }

        fn drain_outputs_inner(&mut self, max_loops: usize) -> Vec<Vec<u8>> {
            let mut frames = Vec::new();
            for _ in 0..max_loops {
                let sample_opt = if self.provides_samples {
                    None
                } else {
                    match unsafe { self.alloc_output_sample() } {
                        Some(s) => Some(s),
                        None => break,
                    }
                };
                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample_opt),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = unsafe { self.mft.ProcessOutput(0, &mut out_buf, &mut status) };
                let returned = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
                let _events = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };
                match res {
                    Ok(()) => {
                        if let Some(sample) = returned {
                            if let Some(data) = unsafe { extract_sample_bytes(&sample) } {
                                if !data.is_empty() {
                                    frames.push(data);
                                }
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => continue,
                    Err(_) => break,
                }
            }
            frames
        }
    }

    unsafe fn extract_sample_bytes(sample: &IMFSample) -> Option<Vec<u8>> {
        let buf: IMFMediaBuffer = unsafe { sample.ConvertToContiguousBuffer().ok()? };
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        unsafe {
            buf.Lock(&mut ptr, None, Some(&mut len)).ok()?;
        }
        let out = if !ptr.is_null() && len > 0 {
            unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec()
        } else {
            Vec::new()
        };
        unsafe {
            let _ = buf.Unlock();
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn avcc_conversion_strips_parameter_sets() {
        let annexb = [
            &[0, 0, 0, 1][..],
            &[0x67, 0x64, 0x00, 0x1F][..], // SPS
            &[0, 0, 0, 1][..],
            &[0x68, 0xEE, 0x3C, 0x80][..], // PPS
            &[0, 0, 0, 1][..],
            &[0x65, 0x88, 0x84, 0x21][..], // IDR slice
        ]
        .concat();
        let out = annexb_to_avcc(&annexb, VideoCodec::H264).unwrap();
        assert_eq!(u32::from_be_bytes([out[0], out[1], out[2], out[3]]) as usize, 4);
        assert_eq!(out[4], 0x65);
    }


    #[test]
    fn rotation_matrix_boxes_are_well_formed() {
        assert_eq!(rotation_matrix(0, 1080)[0], 0x0001_0000);
        assert_ne!(rotation_matrix(1, 1080)[0], 0x0001_0000);
    }

    #[test]
    fn recorder_writes_playable_mp4_with_aac_and_h264() {
        let Some((aus, sps, pps)) = generate_h264_aus() else {
            eprintln!("{}", crate::t!("跳过 MP4 录制测试（ffmpeg 不可用）"));
            return;
        };
        let tmp = std::env::temp_dir().join(format!(
            "iscrcpy_rec_test_{}_{}.mp4",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis()
        ));
        let _ = std::fs::remove_file(&tmp);
        let rec = Recorder::new();
        if let Err(e) = AacEncoder::new(48_000, 2) {
            panic!("{}", crate::t!("AAC 编码器初始化失败: {}", e));
        }
        rec.start(&tmp).expect("start recording");
        let cfg = VideoTrackConfig {
            codec: VideoCodec::H264,
            width: 320,
            height: 240,
            vps: Vec::new(),
            sps: vec![sps],
            pps: vec![pps],
        };
        for (i, au) in aus.iter().enumerate() {
            let pts = (i as u64) * 33_333;
            let key = au.iter().any(|&b| (b & 0x1F) == 5);
            rec.push_video(&cfg, au, pts, key, 0);
            // Push 21.333 ms of 48k stereo 16-bit PCM per 30fps frame (1024 samples).
            let mut pcm = Vec::with_capacity(4096);
            for n in 0..1024u32 {
                let t = (i as f32 * 1024.0 + n as f32) / 48_000.0;
                let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 6000.0) as i16;
                pcm.extend_from_slice(&s.to_le_bytes());
                pcm.extend_from_slice(&s.to_le_bytes());
            }
            rec.push_pcm(&pcm);
        }
        std::thread::sleep(Duration::from_millis(50));
        let path = rec.stop().expect("stop recording").expect("path");
        let bytes = std::fs::read(&path).expect("read mp4");
        assert!(bytes.len() > 2000);
        assert_eq!(&bytes[4..8], b"ftyp");
        assert!(bytes.windows(4).any(|w| w == b"moov"));
        assert!(bytes.windows(4).any(|w| w == b"avcC"));
        assert!(bytes.windows(4).any(|w| w == b"mp4a"));
        assert!(bytes.windows(4).any(|w| w == b"esds"));

        if let Ok(out) = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name,codec_type,width,height,sample_rate,channels",
                "-of",
                "json",
            ])
            .arg(&path)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                text.contains("\"h264\""),
                "{}",
                crate::t!("ffprobe 应识别 h264 视频轨: {}", text)
            );
            assert!(
                text.contains("\"aac\""),
                "{}",
                crate::t!("ffprobe 应识别 aac 音频轨: {}", text)
            );
            assert!(
                text.contains("48000"),
                "{}",
                crate::t!("ffprobe 应识别 48kHz 采样率: {}", text)
            );
        }
        let _ = std::fs::remove_file(&tmp);
    }

    fn generate_h264_aus() -> Option<(Vec<Vec<u8>>, Vec<u8>, Vec<u8>)> {
        let out = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=0.4:size=320x240:rate=30",
                "-c:v",
                "libx264",
                "-profile:v",
                "baseline",
                "-tune",
                "zerolatency",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "h264",
                "pipe:1",
            ])
            .output()
            .ok()?;
        if !out.status.success() || out.stdout.is_empty() {
            return None;
        }
        let stream = out.stdout;
        let mut starts = Vec::new();
        for i in 0..stream.len().saturating_sub(4) {
            if stream[i..i + 4] == [0, 0, 0, 1] {
                starts.push(i);
            }
        }
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        let mut aus = Vec::new();
        for (idx, &s) in starts.iter().enumerate() {
            let end = starts.get(idx + 1).copied().unwrap_or(stream.len());
            let nal = &stream[s..end];
            if nal.len() < 5 {
                continue;
            }
            match nal[4] & 0x1F {
                7 => sps = nal.to_vec(),
                8 => pps = nal.to_vec(),
                1 | 5 => {
                    let mut au = Vec::with_capacity(nal.len());
                    au.extend_from_slice(nal);
                    aus.push(au);
                }
                _ => {}
            }
        }
        if sps.is_empty() || pps.is_empty() || aus.is_empty() {
            return None;
        }
        Some((aus, sps, pps))
    }
}
