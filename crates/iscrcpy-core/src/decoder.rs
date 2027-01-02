//! Low-latency hardware-accelerated H.264 / HEVC video decoder using native Windows Media Foundation
//! (`MFT_CATEGORY_VIDEO_DECODER` + `CODECAPI_AVLowLatencyMode = TRUE`), producing NV12 frames
//! with zero external DLL dependencies.

use crate::error::{IscrcpyError, Result};
use crate::video::{DecodedFrame, PixelFormat, VideoCodec};

#[cfg(windows)]
mod win_mf {
    use std::mem::ManuallyDrop;
    use std::sync::Once;

    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFMediaBuffer, IMFMediaType, IMFSample,
        IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
        MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
        MF_MT_GEOMETRIC_APERTURE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
        MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
        MFSTARTUP_NOSOCKET, MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_LOCALMFT,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFVideoFormat_NV12,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
    use windows::Win32::System::Variant::VARIANT;
    use windows::core::Interface;

    use super::*;

    static MF_INIT: Once = Once::new();

    fn ensure_mf_started() -> Result<()> {
        let mut init_err: Option<String> = None;
        MF_INIT.call_once(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
                init_err = Some(crate::t!("MFStartup 失败: {}", e));
            }
        });
        if let Some(e) = init_err {
            return Err(IscrcpyError::Decode(e));
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        Ok(())
    }

    pub struct MfVideoDecoder {
        mft: IMFTransform,
        codec: VideoCodec,
        coded_width: u32,
        coded_height: u32,
        crop_x: u32,
        crop_y: u32,
        crop_width: u32,
        crop_height: u32,
        hint_size: Option<(u32, u32)>,
        stride: u32,
        output_buf_size: u32,
        mft_provides_samples: bool,
    }

    // COM MTA object used strictly behind caller's exclusive &mut or Mutex
    unsafe impl Send for MfVideoDecoder {}

    /// Parse a 16-byte Win32 `MFVideoArea` blob (`OffsetX`, `OffsetY`, `SIZE { cx, cy }`).
    unsafe fn read_video_area(
        mt: &IMFMediaType,
        key: &windows::core::GUID,
    ) -> Option<(u32, u32, u32, u32)> {
        let mut buf = [0u8; 16];
        let mut len = 0u32;
        if unsafe { mt.GetBlob(key, &mut buf, Some(&mut len)) }.is_err() || len < 16 {
            return None;
        }
        // MFOffset = { WORD fract; short value; } -> integer pixel offset is at bytes 2..4 / 6..8
        let ox = i16::from_le_bytes([buf[2], buf[3]]).max(0) as u32;
        let oy = i16::from_le_bytes([buf[6], buf[7]]).max(0) as u32;
        let cx = i32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]).max(0) as u32;
        let cy = i32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]).max(0) as u32;
        if cx > 0 && cy > 0 {
            Some((ox, oy, cx, cy))
        } else {
            None
        }
    }

    impl MfVideoDecoder {
        pub fn new(codec: VideoCodec, hint_size: Option<(u32, u32)>) -> Result<Self> {
            ensure_mf_started()?;
            unsafe {
                let in_subtype = match codec {
                    VideoCodec::H264 => MFVideoFormat_H264,
                    VideoCodec::Hevc => MFVideoFormat_HEVC,
                };
                let input_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: in_subtype,
                };
                let output_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: MFVideoFormat_NV12,
                };

                let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_DECODER,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    Some(&input_info),
                    Some(&output_info),
                    &mut activates_ptr,
                    &mut count,
                )
                .map_err(|e| {
                    IscrcpyError::Decode(crate::t!(
                        "枚举 {} 解码器 MFT 失败: {}",
                        format!("{codec:?}"),
                        e
                    ))
                })?;

                if count == 0 || activates_ptr.is_null() {
                    return Err(IscrcpyError::Decode(crate::t!(
                        "系统未找到可用的 {} Media Foundation 解码器",
                        format!("{codec:?}")
                    )));
                }

                let activates = std::slice::from_raw_parts(activates_ptr, count as usize);
                let mut chosen: Option<IMFTransform> = None;
                for act_opt in activates {
                    if let Some(act) = act_opt {
                        if let Ok(t) = act.ActivateObject::<IMFTransform>() {
                            chosen = Some(t);
                            break;
                        }
                    }
                }
                // Release activation objects & array memory
                for i in 0..count as usize {
                    std::ptr::drop_in_place(activates_ptr.add(i));
                }
                CoTaskMemFree(Some(activates_ptr as *const _));

                let mft = chosen.ok_or_else(|| {
                    IscrcpyError::Decode(crate::t!("激活 {} 解码器 MFT 失败", format!("{codec:?}")))
                })?;

                // Enable zero-buffer low-latency mode on BOTH MFT Attributes (required by CMSH264DecoderMFT)
                // and ICodecAPI BEFORE SetInputType!
                if let Ok(attrs) = mft.GetAttributes() {
                    let _ = attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
                    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                }
                if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
                    let v = VARIANT::from(true);
                    let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &v);
                }

                // Configure input media type
                let in_type: IMFMediaType = MFCreateMediaType()
                    .map_err(|e| IscrcpyError::Decode(crate::t!("创建输入 MediaType 失败: {}", e)))?;
                in_type
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
                in_type
                    .SetGUID(&MF_MT_SUBTYPE, &in_subtype)
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
                // Use the actual source geometry as initial input hint (fallback 1920x1080);
                // the MFT still dynamically signals STREAM_CHANGE on SPS/VPS updates.
                let (init_w, init_h) = hint_size
                    .filter(|&(w, h)| w >= 16 && h >= 16)
                    .unwrap_or((1920, 1080));
                let packed_size: u64 = ((init_w as u64) << 32) | init_h as u64;
                let _ = in_type.SetUINT64(&MF_MT_FRAME_SIZE, packed_size);

                mft.SetInputType(0, &in_type, 0).map_err(|e| {
                    IscrcpyError::Decode(crate::t!(
                        "SetInputType({}) 失败: {}",
                        format!("{codec:?}"),
                        e
                    ))
                })?;

                let mut dec = Self {
                    mft,
                    codec,
                    coded_width: init_w,
                    coded_height: init_h,
                    crop_x: 0,
                    crop_y: 0,
                    crop_width: init_w,
                    crop_height: init_h,
                    hint_size,
                    stride: init_w,
                    output_buf_size: init_w.saturating_mul(init_h).saturating_mul(3) / 2,
                    mft_provides_samples: false,
                };
                dec.negotiate_output_type()?;

                let _ = dec
                    .mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = dec
                    .mft
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

                Ok(dec)
            }
        }

        unsafe fn negotiate_output_type(&mut self) -> Result<()> {
            let mut idx = 0u32;
            let mut selected: Option<IMFMediaType> = None;
            while let Ok(mt) = unsafe { self.mft.GetOutputAvailableType(0, idx) } {
                if let Ok(sub) = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) } {
                    if sub == MFVideoFormat_NV12 {
                        selected = Some(mt);
                        break;
                    }
                }
                idx += 1;
            }
            let out_type = selected
                .ok_or_else(|| IscrcpyError::Decode(crate::t!("解码器未提供 NV12 输出格式")))?;

            unsafe {
                self.mft
                    .SetOutputType(0, &out_type, 0)
                    .map_err(|e| IscrcpyError::Decode(crate::t!("SetOutputType(NV12) 失败: {}", e)))?;
            }

            if let Ok(packed) = unsafe { out_type.GetUINT64(&MF_MT_FRAME_SIZE) } {
                let w = (packed >> 32) as u32;
                let h = (packed & 0xFFFF_FFFF) as u32;
                if w > 0 && h > 0 {
                    self.coded_width = w;
                    self.coded_height = h;
                }
            }

            // Read real visible display aperture (strips 16x16 H.264/HEVC macroblock green padding!)
            let aperture = unsafe { read_video_area(&out_type, &MF_MT_MINIMUM_DISPLAY_APERTURE) }
                .or_else(|| unsafe { read_video_area(&out_type, &MF_MT_GEOMETRIC_APERTURE) });

            if let Some((ox, oy, cx, cy)) = aperture {
                if ox + cx <= self.coded_width && oy + cy <= self.coded_height {
                    self.crop_x = ox;
                    self.crop_y = oy;
                    self.crop_width = cx;
                    self.crop_height = cy;
                } else {
                    self.crop_x = 0;
                    self.crop_y = 0;
                    self.crop_width = self.coded_width;
                    self.crop_height = self.coded_height;
                }
            } else {
                self.crop_x = 0;
                self.crop_y = 0;
                self.crop_width = self.coded_width;
                self.crop_height = self.coded_height;
            }

            // Fallback to caller-provided display hint (e.g. AirPlay 710x1080 inside 720x1088)
            // if the MFT did not expose a cropped aperture.
            if self.crop_width == self.coded_width && self.crop_height == self.coded_height {
                if let Some((hw, hh)) = self.hint_size {
                    let fits_direct = hw <= self.coded_width
                        && hh <= self.coded_height
                        && (self.coded_width - hw) < 32
                        && (self.coded_height - hh) < 32;
                    let fits_rotated = hh <= self.coded_width
                        && hw <= self.coded_height
                        && (self.coded_width - hh) < 32
                        && (self.coded_height - hw) < 32;
                    if fits_direct {
                        self.crop_width = hw;
                        self.crop_height = hh;
                    } else if fits_rotated {
                        self.crop_width = hh;
                        self.crop_height = hw;
                    }
                }
            }

            let stride = unsafe { out_type.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
                .ok()
                .map(|v| (v as i32).unsigned_abs())
                .filter(|&s| s >= self.coded_width)
                .unwrap_or(self.coded_width);
            self.stride = stride;

            let stream_info = unsafe { self.mft.GetOutputStreamInfo(0) }
                .map_err(|e| IscrcpyError::Decode(crate::t!("GetOutputStreamInfo 失败: {}", e)))?;
            // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES = 0x100, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES = 0x200
            self.mft_provides_samples = (stream_info.dwFlags & 0x300) != 0;
            let min_nv12 = self.stride * self.coded_height * 3 / 2;
            self.output_buf_size = stream_info.cbSize.max(min_nv12);

            log::info!(
                "{}",
                crate::t!(
                    "MediaFoundation {} 输出协商完成: coded={}x{}, display={}x{} (+{},{}), stride={}, buf={}",
                    format!("{:?}", self.codec),
                    self.coded_width,
                    self.coded_height,
                    self.crop_width,
                    self.crop_height,
                    self.crop_x,
                    self.crop_y,
                    self.stride,
                    self.output_buf_size
                )
            );
            Ok(())
        }

        pub fn flush(&mut self) -> Result<()> {
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
            Ok(())
        }

        pub fn decode(&mut self, annexb: &[u8], pts_us: u64) -> Result<Vec<DecodedFrame>> {
            if annexb.is_empty() {
                return Ok(Vec::new());
            }
            let mut frames = Vec::new();
            unsafe {
                let sample = Self::make_input_sample(annexb, pts_us)?;
                match self.mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        log::info!(
                            "{}",
                            crate::t!(
                                "MediaFoundation ProcessInput 返回 STREAM_CHANGE，重新协商输出格式"
                            )
                        );
                        self.negotiate_output_type()?;
                        match self.mft.ProcessInput(0, &sample, 0) {
                            Ok(()) => {}
                            Err(e2) if e2.code() == MF_E_NOTACCEPTING => {
                                self.drain_outputs(&mut frames, pts_us)?;
                                self.mft.ProcessInput(0, &sample, 0).map_err(|e3| {
                                    IscrcpyError::Decode(crate::t!("ProcessInput 重试失败: {}", e3))
                                })?;
                            }
                            Err(e2) => {
                                return Err(IscrcpyError::Decode(crate::t!(
                                    "STREAM_CHANGE 后 ProcessInput 失败: {}",
                                    e2
                                )));
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        self.drain_outputs(&mut frames, pts_us)?;
                        self.mft.ProcessInput(0, &sample, 0).map_err(|e2| {
                            IscrcpyError::Decode(crate::t!("ProcessInput 重试失败: {}", e2))
                        })?;
                    }
                    Err(e) => {
                        return Err(IscrcpyError::Decode(crate::t!("ProcessInput 失败: {}", e)));
                    }
                }
                self.drain_outputs(&mut frames, pts_us)?;
            }
            Ok(frames)
        }

        unsafe fn make_input_sample(data: &[u8], pts_us: u64) -> Result<IMFSample> {
            let sample = unsafe { MFCreateSample() }
                .map_err(|e| IscrcpyError::Decode(crate::t!("MFCreateSample 失败: {}", e)))?;
            let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(data.len() as u32) }
                .map_err(|e| IscrcpyError::Decode(crate::t!("MFCreateMemoryBuffer 失败: {}", e)))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buffer
                    .Lock(&mut ptr, None, None)
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
                buffer
                    .Unlock()
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
                buffer
                    .SetCurrentLength(data.len() as u32)
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
                sample
                    .AddBuffer(&buffer)
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
                let _ = sample.SetSampleTime((pts_us * 10) as i64); // 100ns units
            }
            Ok(sample)
        }

        unsafe fn alloc_output_sample(&self) -> Result<IMFSample> {
            let sample = unsafe { MFCreateSample() }
                .map_err(|e| IscrcpyError::Decode(crate::t!("创建输出 Sample 失败: {}", e)))?;
            let buf = unsafe { MFCreateMemoryBuffer(self.output_buf_size) }
                .map_err(|e| IscrcpyError::Decode(crate::t!("创建输出 Buffer 失败: {}", e)))?;
            unsafe {
                sample
                    .AddBuffer(&buf)
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
            }
            Ok(sample)
        }

        unsafe fn drain_outputs(
            &mut self,
            out_frames: &mut Vec<DecodedFrame>,
            fallback_pts_us: u64,
        ) -> Result<()> {
            for _ in 0..8 {
                let sample_opt = if self.mft_provides_samples {
                    None
                } else {
                    Some(unsafe { self.alloc_output_sample()? })
                };
                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample_opt),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status: u32 = 0;
                let res = unsafe { self.mft.ProcessOutput(0, &mut out_buf, &mut status) };

                // Always reclaim COM pointers from ManuallyDrop to prevent leaks
                let returned_sample = unsafe { ManuallyDrop::take(&mut out_buf[0].pSample) };
                let _returned_events = unsafe { ManuallyDrop::take(&mut out_buf[0].pEvents) };

                match res {
                    Ok(()) => {
                        if let Some(sample) = returned_sample {
                            if let Some(frame) =
                                unsafe { self.extract_nv12(&sample, fallback_pts_us)? }
                            {
                                out_frames.push(frame);
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        log::info!(
                            "{}",
                            crate::t!(
                                "MediaFoundation ProcessOutput 返回 STREAM_CHANGE，重新协商输出格式"
                            )
                        );
                        unsafe { self.negotiate_output_type()? };
                        continue;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        break;
                    }
                    Err(e) => {
                        return Err(IscrcpyError::Decode(crate::t!("ProcessOutput 失败: {}", e)));
                    }
                }
            }
            Ok(())
        }

        unsafe fn extract_nv12(
            &self,
            sample: &IMFSample,
            fallback_pts_us: u64,
        ) -> Result<Option<DecodedFrame>> {
            let buf = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| {
                IscrcpyError::Decode(crate::t!("ConvertToContiguousBuffer 失败: {}", e))
            })?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len: u32 = 0;
            unsafe {
                buf.Lock(&mut ptr, None, Some(&mut cur_len))
                    .map_err(|e| IscrcpyError::Decode(e.to_string()))?;
            }
            let raw = if !ptr.is_null() && cur_len > 0 {
                unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec()
            } else {
                Vec::new()
            };
            unsafe {
                let _ = buf.Unlock();
            }
            if raw.is_empty() {
                return Ok(None);
            }

            let pts_us = unsafe { sample.GetSampleTime() }
                .map(|t| (t.max(0) / 10) as u64)
                .unwrap_or(fallback_pts_us);

            // Derive actual stride if buffer size implies aligned stride (e.g. 16-byte / 32-byte alignment)
            let coded_w = self.coded_width as usize;
            let coded_h = self.coded_height as usize;
            let stride = if coded_h > 0 && raw.len() >= (self.stride as usize) * coded_h * 3 / 2 {
                self.stride as usize
            } else if coded_h > 0 && raw.len() >= coded_w * coded_h * 3 / 2 {
                coded_w
            } else {
                self.stride as usize
            };

            // Even-aligned display crop to strip macroblock padding (eliminates green right/bottom edges)
            let ox = (self.crop_x & !1) as usize;
            let oy = (self.crop_y & !1) as usize;
            let disp_w = ((self.crop_width & !1) as usize)
                .min(coded_w.saturating_sub(ox))
                .max(2);
            let disp_h = ((self.crop_height & !1) as usize)
                .min(coded_h.saturating_sub(oy))
                .max(2);

            if ox == 0 && oy == 0 && disp_w == coded_w && disp_h == coded_h {
                return Ok(Some(DecodedFrame {
                    width: disp_w as u32,
                    height: disp_h as u32,
                    stride: stride as u32,
                    format: PixelFormat::Nv12,
                    data: raw,
                    pts_us,
                    seq: 0,
                }));
            }

            // Repack visible crop into tight NV12 (UV plane starts at stride * coded_h in source!)
            let src_uv_base = stride * coded_h;
            let dst_uv_base = disp_w * disp_h;
            let mut cropped = vec![0u8; dst_uv_base + disp_w * (disp_h / 2)];
            for y in 0..disp_h {
                let s = (oy + y) * stride + ox;
                let d = y * disp_w;
                if s + disp_w <= raw.len() {
                    cropped[d..d + disp_w].copy_from_slice(&raw[s..s + disp_w]);
                }
            }
            for y in 0..(disp_h / 2) {
                let s = src_uv_base + ((oy / 2) + y) * stride + ox;
                let d = dst_uv_base + y * disp_w;
                if s + disp_w <= raw.len() {
                    cropped[d..d + disp_w].copy_from_slice(&raw[s..s + disp_w]);
                }
            }

            Ok(Some(DecodedFrame {
                width: disp_w as u32,
                height: disp_h as u32,
                stride: disp_w as u32,
                format: PixelFormat::Nv12,
                data: cropped,
                pts_us,
                seq: 0,
            }))
        }
    }
}

/// Platform video decoder wrapper (Windows Media Foundation hardware-accelerated H.264/HEVC).
pub struct VideoDecoder {
    #[cfg(windows)]
    inner: win_mf::MfVideoDecoder,
}

impl VideoDecoder {
    pub fn new(codec: VideoCodec) -> Result<Self> {
        Self::new_with_hint(codec, None)
    }

    pub fn new_with_hint(codec: VideoCodec, hint_size: Option<(u32, u32)>) -> Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: win_mf::MfVideoDecoder::new(codec, hint_size)?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (codec, hint_size);
            Err(IscrcpyError::Unsupported(
                crate::t!("当前平台尚未配置内置硬解后端"),
            ))
        }
    }

    pub fn decode(&mut self, annexb: &[u8], pts_us: u64) -> Result<Vec<DecodedFrame>> {
        #[cfg(windows)]
        {
            self.inner.decode(annexb, pts_us)
        }
        #[cfg(not(windows))]
        {
            let _ = (annexb, pts_us);
            Ok(Vec::new())
        }
    }

    pub fn flush(&mut self) -> Result<()> {
        #[cfg(windows)]
        {
            self.inner.flush()
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn generate_aus(size: &str) -> Option<Vec<Vec<u8>>> {
        let out = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc=duration=0.25:size={size}:rate=30"),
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
        starts.push(stream.len());
        let mut aus = Vec::new();
        let mut cur = Vec::new();
        for w in starts.windows(2) {
            let nal = &stream[w[0]..w[1]];
            let nal_type = nal[4] & 0x1F;
            cur.extend_from_slice(nal);
            if nal_type == 1 || nal_type == 5 {
                aus.push(std::mem::take(&mut cur));
            }
        }
        Some(aus)
    }

    #[test]
    fn mf_decoder_switches_resolution_with_new_decoder() {
        let Some(portrait) = generate_aus("320x480") else {
            let _ = VideoDecoder::new_with_hint(VideoCodec::H264, Some((320, 480)));
            return;
        };
        let Some(landscape) = generate_aus("480x320") else {
            return;
        };
        for (aus, hint, expected) in [
            (&portrait, (320u32, 480u32), (320u32, 480u32)),
            (&landscape, (480u32, 320u32), (480u32, 320u32)),
            (&portrait, (320u32, 480u32), (320u32, 480u32)),
        ] {
            let mut dec =
                VideoDecoder::new_with_hint(VideoCodec::H264, Some(hint)).expect("create decoder");
            let mut last = None;
            for (idx, au) in aus.iter().enumerate() {
                for frame in dec.decode(au, idx as u64 * 33_333).expect("decode") {
                    last = Some((frame.width, frame.height));
                }
            }
            assert!(
                last.is_some(),
                "expected decoded frames after decoder re-init for {expected:?}"
            );
            // H.264 display crop strips macroblock padding to the requested AVC dimensions.
            assert_eq!(last, Some(expected));
        }
    }

    #[test]
    fn mf_decoders_initialize_and_decode_annexb_h264() {
        // Generate a tiny 10-frame 640x480 Annex-B H.264 stream with ffmpeg if present on PATH
        let out = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=0.5:size=640x480:rate=60",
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
            .output();
        let Ok(out) = out else {
            // Still verify decoder MFT instantiates cleanly
            let _ = VideoDecoder::new(VideoCodec::H264).expect("H.264 MFT init");
            return;
        };
        assert!(out.status.success(), "ffmpeg failed");
        let stream = out.stdout;
        assert!(!stream.is_empty());

        let mut dec = VideoDecoder::new(VideoCodec::H264).expect("H.264 MFT init");
        // Split Annex-B stream into per-frame Access Units (AUD/SPS/IDR/slice boundaries)
        // Find all 0x00 0x00 0x00 0x01 start codes
        let mut nal_starts = Vec::new();
        for i in 0..stream.len().saturating_sub(4) {
            if stream[i..i + 4] == [0, 0, 0, 1] {
                nal_starts.push(i);
            }
        }
        nal_starts.push(stream.len());
        let mut aus: Vec<Vec<u8>> = Vec::new();
        let mut cur_au = Vec::new();
        for w in nal_starts.windows(2) {
            let nal = &stream[w[0]..w[1]];
            let nal_type = nal[4] & 0x1F;
            cur_au.extend_from_slice(nal);
            // VCL NAL (1 = non-IDR slice, 5 = IDR slice) ends the access unit for baseline single-slice frames
            if nal_type == 1 || nal_type == 5 {
                aus.push(std::mem::take(&mut cur_au));
            }
        }
        eprintln!(
            "Generated {} bytes, {} H.264 access units",
            stream.len(),
            aus.len()
        );

        let mut decoded_count = 0usize;
        let mut last_w = 0u32;
        let mut last_h = 0u32;
        let t0 = std::time::Instant::now();
        for (idx, au) in aus.iter().enumerate() {
            let frames = dec.decode(au, (idx as u64) * 16_666).expect("decode AU");
            for f in frames {
                decoded_count += 1;
                last_w = f.width;
                last_h = f.height;
                assert_eq!(f.format, PixelFormat::Nv12);
                let bgra = f.to_bgra();
                assert_eq!(bgra.len(), (f.width * f.height * 4) as usize);
            }
        }
        eprintln!(
            "MF H.264 test: decoded {decoded_count}/{} frames ({last_w}x{last_h}) in {:.1}ms ({:.0} FPS)",
            aus.len(),
            t0.elapsed().as_secs_f64() * 1000.0,
            decoded_count as f64 / t0.elapsed().as_secs_f64().max(0.0001)
        );
        assert!(
            decoded_count >= 15,
            "expected >=15 decoded frames, got {decoded_count}"
        );
        assert_eq!((last_w, last_h), (640, 480));

        // Also verify HEVC MFT instantiation (for iOS 27+ CoreDevice DisplayStream)
        let _hevc = VideoDecoder::new(VideoCodec::Hevc).expect("HEVC MFT init");
    }
}
