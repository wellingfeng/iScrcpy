//! Pure-Rust Apple QuickTime USB (`0xFF/0x2A` CMIO) 60 FPS video ingestion backend.
//!
//! # Why QuickTime USB Demo Mode (`Valeria = true`)?
//! - **100% Pure USB, ZERO AirPlay, ZERO Wi-Fi**: Captures the live iOS display over USB bulk
//!   endpoints (`Class=0xFF, SubClass=0x2A`) without creating an AirPlay external playback screen.
//! - **100% Screen Parity on Video Apps (Bilibili, YouTube, etc.)**: Because `Valeria = true`
//!   does not advertise an AirPlay external playback destination, video apps play directly inside
//!   the iOS UI instead of hijacking playback with "此视频正在 AirPlay 设备上播放" or tearing
//!   down the stream on exit.
//! - **Hardware-decoded 60 FPS H.264 4:2:0**: Decoded directly by Windows Media Foundation
//!   low-latency MFT (`VideoDecoder`) into NV12 frames uploaded to Direct3D 11.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::decoder::VideoDecoder;
use crate::error::{IscrcpyError, Result};
use crate::usb::libusb0::{
    LibUsb0InterfaceHandle, is_filter_ready, probe_apple_device, run_isolated_config_switch,
};
use crate::recorder::VideoTrackConfig;
use crate::video::{FrameMailbox, StreamSink, VideoCodec};

/// Build a little-endian Apple FourCC integer matching QuickTime USB wire byte order.
/// Example: `fourcc(b"ping")` == `0x70696E67`, written little-endian as `67 6E 69 70`.
#[inline]
pub const fn fourcc(bytes: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*bytes)
}

const MAGIC_PING: u32 = fourcc(b"ping");
const MAGIC_SYNC: u32 = fourcc(b"sync");
const MAGIC_ASYN: u32 = fourcc(b"asyn");
const MAGIC_RPLY: u32 = fourcc(b"rply");

const SUB_CWPA: u32 = fourcc(b"cwpa");
const SUB_AFMT: u32 = fourcc(b"afmt");
const SUB_CVRP: u32 = fourcc(b"cvrp");
const SUB_CLOK: u32 = fourcc(b"clok");
const SUB_TIME: u32 = fourcc(b"time");
const SUB_SKEW: u32 = fourcc(b"skew");
const SUB_GO: u32 = fourcc(b"go! ");
const SUB_STOP: u32 = fourcc(b"stop");

const SUB_HPD1: u32 = fourcc(b"hpd1");
const SUB_HPD0: u32 = fourcc(b"hpd0");
const SUB_HPA1: u32 = fourcc(b"hpa1");
const SUB_HPA0: u32 = fourcc(b"hpa0");
const SUB_NEED: u32 = fourcc(b"need");
const SUB_FEED: u32 = fourcc(b"feed");
const SUB_EAT: u32 = fourcc(b"eat!");
const SUB_RELS: u32 = fourcc(b"rels");

const MAGIC_SBUF: u32 = fourcc(b"sbuf");
const MAGIC_OPTS: u32 = fourcc(b"opts");
const MAGIC_STIA: u32 = fourcc(b"stia");
const MAGIC_SDAT: u32 = fourcc(b"sdat");
const MAGIC_NSMP: u32 = fourcc(b"nsmp");
const MAGIC_SSIZ: u32 = fourcc(b"ssiz");
const MAGIC_FDSC: u32 = fourcc(b"fdsc");
const MAGIC_SATT: u32 = fourcc(b"satt");
const MAGIC_SARY: u32 = fourcc(b"sary");

const MAGIC_MDIA: u32 = fourcc(b"mdia");
const MAGIC_VIDE: u32 = fourcc(b"vide");
const MAGIC_SOUN: u32 = fourcc(b"soun");
const MAGIC_VDIM: u32 = fourcc(b"vdim");
const MAGIC_CODC: u32 = fourcc(b"codc");
const MAGIC_EXTN: u32 = fourcc(b"extn");
const MAGIC_AVC1: u32 = fourcc(b"avc1");
const MAGIC_AVC3: u32 = fourcc(b"avc3");
const MAGIC_HVC1: u32 = fourcc(b"hvc1");
const MAGIC_HEV1: u32 = fourcc(b"hev1");

const MAGIC_DICT: u32 = fourcc(b"dict");
const MAGIC_KEYV: u32 = fourcc(b"keyv");
const MAGIC_IDXK: u32 = fourcc(b"idxk");
const MAGIC_STRK: u32 = fourcc(b"strk");
const MAGIC_STRV: u32 = fourcc(b"strv");
const MAGIC_BULV: u32 = fourcc(b"bulv");
const MAGIC_NMBV: u32 = fourcc(b"nmbv");
const MAGIC_DATV: u32 = fourcc(b"datv");
const MAGIC_LPCM: u32 = fourcc(b"lpcm");
const MAGIC_ASBD: u32 = fourcc(b"asbd");

const EMPTY_CLOCK_REF: u64 = 1;
const MAX_PACKET_BYTES: usize = 32 * 1024 * 1024;

// ============================================================================
// Wire framing & serialization helpers
// ============================================================================

#[inline]
fn u32_le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
fn u64_le(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn wrap_chunk(magic: u32, payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn val_bool(v: bool) -> Vec<u8> {
    wrap_chunk(MAGIC_BULV, &[if v { 1 } else { 0 }])
}

fn val_u32(v: u32) -> Vec<u8> {
    let mut p = Vec::with_capacity(5);
    p.push(3);
    p.extend_from_slice(&v.to_le_bytes());
    wrap_chunk(MAGIC_NMBV, &p)
}

fn val_f64(v: f64) -> Vec<u8> {
    let mut p = Vec::with_capacity(9);
    p.push(6);
    p.extend_from_slice(&v.to_bits().to_le_bytes());
    wrap_chunk(MAGIC_NMBV, &p)
}

fn val_str(s: &str) -> Vec<u8> {
    wrap_chunk(MAGIC_STRV, s.as_bytes())
}

fn val_data(b: &[u8]) -> Vec<u8> {
    wrap_chunk(MAGIC_DATV, b)
}

fn make_dict(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut payload = Vec::new();
    for (k, v) in entries {
        let kb = wrap_chunk(MAGIC_STRK, k.as_bytes());
        let mut pair = Vec::with_capacity(kb.len() + v.len());
        pair.extend_from_slice(&kb);
        pair.extend_from_slice(v);
        payload.extend_from_slice(&wrap_chunk(MAGIC_KEYV, &pair));
    }
    wrap_chunk(MAGIC_DICT, &payload)
}

fn make_async_dict(subtype: u32, clock: u64, dict: Vec<u8>) -> Vec<u8> {
    let total = (20 + dict.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&MAGIC_ASYN.to_le_bytes());
    out.extend_from_slice(&clock.to_le_bytes());
    out.extend_from_slice(&subtype.to_le_bytes());
    out.extend_from_slice(&dict);
    out
}

pub fn make_ping() -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_PING.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out
}

pub fn make_need(device_video_clock: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(&20u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_ASYN.to_le_bytes());
    out.extend_from_slice(&device_video_clock.to_le_bytes());
    out.extend_from_slice(&SUB_NEED.to_le_bytes());
    out
}

fn make_async_control(subtype: u32, clock: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(&20u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_ASYN.to_le_bytes());
    out.extend_from_slice(&clock.to_le_bytes());
    out.extend_from_slice(&subtype.to_le_bytes());
    out
}

fn make_hpd1_demo(width: u32, height: u32) -> Vec<u8> {
    let display_size = make_dict(&[
        ("Width", val_f64(width as f64)),
        ("Height", val_f64(height as f64)),
    ]);
    // Valeria = true => QuickTime screen recording / demo capture mode:
    // - Pure USB direct framebuffer mirror (NO AirPlay external playback!)
    // - iOS keeps video apps playing in-place on iPad with 100% parity
    // - iOS rotates portrait/landscape automatically and encodes standard 4:2:0 H.264
    let dict = make_dict(&[
        ("Valeria", val_bool(true)),
        ("HEVCDecoderSupports444", val_bool(false)),
        ("DisplaySize", display_size),
    ]);
    make_async_dict(SUB_HPD1, EMPTY_CLOCK_REF, dict)
}

fn make_hpa1(device_audio_clock: u64) -> Vec<u8> {
    let mut asbd = Vec::with_capacity(56);
    asbd.extend_from_slice(&48000.0f64.to_bits().to_le_bytes());
    asbd.extend_from_slice(&MAGIC_LPCM.to_le_bytes());
    asbd.extend_from_slice(&12u32.to_le_bytes());
    asbd.extend_from_slice(&4u32.to_le_bytes());
    asbd.extend_from_slice(&1u32.to_le_bytes());
    asbd.extend_from_slice(&4u32.to_le_bytes());
    asbd.extend_from_slice(&2u32.to_le_bytes());
    asbd.extend_from_slice(&16u32.to_le_bytes());
    asbd.extend_from_slice(&0u32.to_le_bytes());
    asbd.extend_from_slice(&48000.0f64.to_bits().to_le_bytes());
    asbd.extend_from_slice(&48000.0f64.to_bits().to_le_bytes());

    let dict = make_dict(&[
        ("BufferAheadInterval", val_f64(0.073_000_000_000_000_01)),
        ("deviceUID", val_str("Valeria")),
        ("ScreenLatency", val_f64(0.04)),
        ("formats", val_data(&asbd)),
        ("EDIDAC3Support", val_u32(0)),
        ("deviceName", val_str("Valeria")),
    ]);
    make_async_dict(SUB_HPA1, device_audio_clock, dict)
}

fn make_clock_reply(correlation: u64, clock: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(&28u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_RPLY.to_le_bytes());
    out.extend_from_slice(&correlation.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&clock.to_le_bytes());
    out
}

fn make_zero_reply(correlation: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(&24u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_RPLY.to_le_bytes());
    out.extend_from_slice(&correlation.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());
    out
}

fn make_afmt_reply(correlation: u64) -> Vec<u8> {
    let dict = make_dict(&[("Error", val_u32(0))]);
    let total = (20 + dict.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&MAGIC_RPLY.to_le_bytes());
    out.extend_from_slice(&correlation.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&dict);
    out
}

fn make_time_reply(correlation: u64, nanos: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(&44u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_RPLY.to_le_bytes());
    out.extend_from_slice(&correlation.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(nanos as u64).to_le_bytes()); // CMTime.value
    out.extend_from_slice(&1_000_000_000u32.to_le_bytes()); // CMTime.timescale
    out.extend_from_slice(&1u32.to_le_bytes()); // CMTime.flags = Valid
    out.extend_from_slice(&0u64.to_le_bytes()); // CMTime.epoch
    out
}

fn make_skew_reply(correlation: u64, skew: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(&28u32.to_le_bytes());
    out.extend_from_slice(&MAGIC_RPLY.to_le_bytes());
    out.extend_from_slice(&correlation.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&skew.to_bits().to_le_bytes());
    out
}

// ============================================================================
// Packet framer (handles arbitrary USB bulk chunk boundaries)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    Ping,
    Sync,
    Async,
    Reply,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct QtPacket {
    pub kind: PacketKind,
    pub clock_ref: u64,
    pub subtype: u32,
    pub payload: Vec<u8>,
}

pub struct StreamFramer {
    buf: Vec<u8>,
}

impl StreamFramer {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(128 * 1024),
        }
    }

    pub fn reset(&mut self) {
        self.buf.clear();
    }

    pub fn push(&mut self, mut bytes: &[u8]) -> Result<Vec<QtPacket>> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            if self.buf.is_empty() && bytes.len() >= 4 {
                let len = u32_le(bytes) as usize;
                if len < 8 || len > MAX_PACKET_BYTES {
                    self.reset();
                    return Err(IscrcpyError::Video(crate::t!(
                        "非法 QuickTime USB 包长度: {}",
                        len
                    )));
                }
                if bytes.len() >= len {
                    out.push(Self::parse_payload(&bytes[4..len])?);
                    bytes = &bytes[len..];
                    continue;
                }
            }
            if self.buf.len() < 4 {
                let take = (4 - self.buf.len()).min(bytes.len());
                self.buf.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                if self.buf.len() < 4 {
                    break;
                }
            }
            let len = u32_le(&self.buf) as usize;
            if len < 8 || len > MAX_PACKET_BYTES {
                self.reset();
                return Err(IscrcpyError::Video(crate::t!(
                    "非法 QuickTime USB 包长度: {}",
                    len
                )));
            }
            let take = (len - self.buf.len()).min(bytes.len());
            self.buf.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buf.len() < len {
                break;
            }
            let pkt = Self::parse_payload(&self.buf[4..len])?;
            self.buf.clear();
            out.push(pkt);
        }
        Ok(out)
    }

    fn parse_payload(payload: &[u8]) -> Result<QtPacket> {
        if payload.len() < 4 {
            return Err(IscrcpyError::Video(crate::t!("QuickTime 包过短")));
        }
        let magic = u32_le(payload);
        let kind = match magic {
            MAGIC_PING => PacketKind::Ping,
            MAGIC_SYNC => PacketKind::Sync,
            MAGIC_ASYN => PacketKind::Async,
            MAGIC_RPLY => PacketKind::Reply,
            _ => PacketKind::Unknown,
        };
        let (clock_ref, subtype) =
            if matches!(kind, PacketKind::Sync | PacketKind::Async) && payload.len() >= 16 {
                (u64_le(&payload[4..12]), u32_le(&payload[12..16]))
            } else if kind == PacketKind::Reply && payload.len() >= 12 {
                (u64_le(&payload[4..12]), 0)
            } else {
                (0, 0)
            };
        Ok(QtPacket {
            kind,
            clock_ref,
            subtype,
            payload: payload.to_vec(),
        })
    }
}

// ============================================================================
// CoreMedia `sbuf` / `fdsc` / AVCC / HVCC parser -> Annex-B bitstream
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFormatDesc {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub nalu_length_size: u8,
    pub vps: Vec<Vec<u8>>,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
}

impl VideoFormatDesc {
    pub fn parameter_sets_annexb(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for n in self
            .vps
            .iter()
            .chain(self.sps.iter())
            .chain(self.pps.iter())
        {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct ParsedVideoSample {
    pub format: Option<VideoFormatDesc>,
    pub sample_data: Vec<u8>,
    pub sample_sizes: Vec<u32>,
    pub pts_us: u64,
    /// QuickTime sample attachment index 29 (`satt`): display orientation wire value.
    pub display_rotation: Option<u32>,
}

/// Audio format reported by QuickTime `EAT!` fdsc (`AudioStreamBasicDescription`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormatDesc {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
}

impl Default for AudioFormatDesc {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            bits: 16,
        }
    }
}

/// Decoded audio sample extracted from a QuickTime `ASYN/EAT!` packet.
#[derive(Debug, Clone)]
pub struct ParsedAudioSample {
    pub format: AudioFormatDesc,
    pub sample_data: Vec<u8>,
    pub pts_us: u64,
}

fn read_cm_chunk<'a>(bytes: &'a [u8], off: &mut usize) -> Result<(u32, &'a [u8])> {
    if bytes.len().saturating_sub(*off) < 8 {
        return Err(IscrcpyError::Video(crate::t!("CoreMedia chunk 头截断")));
    }
    let len = u32_le(&bytes[*off..*off + 4]) as usize;
    if len < 8 || len > bytes.len() - *off {
        return Err(IscrcpyError::Video(crate::t!("非法 CoreMedia chunk 长度: {}", len)));
    }
    let magic = u32_le(&bytes[*off + 4..*off + 8]);
    let payload = &bytes[*off + 8..*off + len];
    *off += len;
    Ok((magic, payload))
}

fn parse_avcc_from_extn(extn: &[u8]) -> Option<(u8, Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    for idx in 0..=extn.len().saturating_sub(4) {
        if u32_le(&extn[idx..idx + 4]) != MAGIC_DATV {
            continue;
        }
        let cfg = &extn[idx + 4..];
        if cfg.len() < 7 || cfg[0] != 1 {
            continue;
        }
        let nalu_len_size = (cfg[4] & 0x03) + 1;
        let sps_count = (cfg[5] & 0x1F) as usize;
        let mut off = 6usize;
        let mut sps = Vec::with_capacity(sps_count);
        let mut valid = true;
        for _ in 0..sps_count {
            if cfg.len().saturating_sub(off) < 2 {
                valid = false;
                break;
            }
            let len = u16::from_be_bytes([cfg[off], cfg[off + 1]]) as usize;
            off += 2;
            if len == 0 || len > cfg.len().saturating_sub(off) {
                valid = false;
                break;
            }
            sps.push(cfg[off..off + len].to_vec());
            off += len;
        }
        if !valid || off >= cfg.len() {
            continue;
        }
        let pps_count = cfg[off] as usize;
        off += 1;
        let mut pps = Vec::with_capacity(pps_count);
        for _ in 0..pps_count {
            if cfg.len().saturating_sub(off) < 2 {
                valid = false;
                break;
            }
            let len = u16::from_be_bytes([cfg[off], cfg[off + 1]]) as usize;
            off += 2;
            if len == 0 || len > cfg.len().saturating_sub(off) {
                valid = false;
                break;
            }
            pps.push(cfg[off..off + len].to_vec());
            off += len;
        }
        if valid && !sps.is_empty() && !pps.is_empty() {
            return Some((nalu_len_size, sps, pps));
        }
    }
    None
}

fn parse_hvcc_from_extn(extn: &[u8]) -> Option<(u8, Vec<Vec<u8>>, Vec<Vec<u8>>, Vec<Vec<u8>>)> {
    for idx in 0..=extn.len().saturating_sub(4) {
        if u32_le(&extn[idx..idx + 4]) != MAGIC_DATV {
            continue;
        }
        let cfg = &extn[idx + 4..];
        if cfg.len() < 23 || cfg[0] != 1 {
            continue;
        }
        let nalu_len_size = (cfg[21] & 0x03) + 1;
        let num_arrays = cfg[22] as usize;
        let mut off = 23usize;
        let mut vps = Vec::new();
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        let mut valid = true;
        for _ in 0..num_arrays {
            if cfg.len().saturating_sub(off) < 3 {
                valid = false;
                break;
            }
            let nalu_type = cfg[off] & 0x3F;
            let count = u16::from_be_bytes([cfg[off + 1], cfg[off + 2]]) as usize;
            off += 3;
            for _ in 0..count {
                if cfg.len().saturating_sub(off) < 2 {
                    valid = false;
                    break;
                }
                let len = u16::from_be_bytes([cfg[off], cfg[off + 1]]) as usize;
                off += 2;
                if len == 0 || len > cfg.len().saturating_sub(off) {
                    valid = false;
                    break;
                }
                let n = cfg[off..off + len].to_vec();
                match nalu_type {
                    32 => vps.push(n),
                    33 => sps.push(n),
                    34 => pps.push(n),
                    _ => {}
                }
                off += len;
            }
            if !valid {
                break;
            }
        }
        if valid && !sps.is_empty() && !pps.is_empty() {
            return Some((nalu_len_size, vps, sps, pps));
        }
    }
    None
}

fn parse_video_fdsc(bytes: &[u8]) -> Result<Option<VideoFormatDesc>> {
    let mut off = 0usize;
    let (m_magic, m_pay) = read_cm_chunk(bytes, &mut off)?;
    if m_magic != MAGIC_MDIA || m_pay.len() != 4 {
        return Err(IscrcpyError::Video(crate::t!("fdsc 缺少 mdia")));
    }
    let media_type = u32_le(m_pay);
    if media_type == MAGIC_SOUN {
        return Ok(None);
    }
    if media_type != MAGIC_VIDE {
        return Ok(None);
    }

    let (d_magic, d_pay) = read_cm_chunk(bytes, &mut off)?;
    if d_magic != MAGIC_VDIM || d_pay.len() < 8 {
        return Err(IscrcpyError::Video(crate::t!("fdsc 缺少 vdim")));
    }
    let width = u32_le(&d_pay[0..4]);
    let height = u32_le(&d_pay[4..8]);

    let (c_magic, c_pay) = read_cm_chunk(bytes, &mut off)?;
    if c_magic != MAGIC_CODC || c_pay.len() != 4 {
        return Err(IscrcpyError::Video(crate::t!("fdsc 缺少 codc")));
    }
    let codc = u32_le(c_pay);
    let codec = match codc {
        MAGIC_AVC1 | MAGIC_AVC3 => VideoCodec::H264,
        MAGIC_HVC1 | MAGIC_HEV1 => VideoCodec::Hevc,
        _ => {
            return Err(IscrcpyError::Video(crate::t!(
                "不支持的视频编码 FourCC: 0x{}",
                format!("{codc:08X}")
            )));
        }
    };

    let (e_magic, e_pay) = read_cm_chunk(bytes, &mut off)?;
    if e_magic != MAGIC_EXTN {
        return Err(IscrcpyError::Video(crate::t!("fdsc 缺少 extn")));
    }

    let (nalu_length_size, vps, sps, pps) = match codec {
        VideoCodec::H264 => {
            let (nls, s, p) = parse_avcc_from_extn(e_pay).ok_or_else(|| {
                IscrcpyError::Video(crate::t!("fdsc 无法解析 AVCDecoderConfigurationRecord"))
            })?;
            (nls, Vec::new(), s, p)
        }
        VideoCodec::Hevc => {
            let (nls, v, s, p) = parse_hvcc_from_extn(e_pay).ok_or_else(|| {
                IscrcpyError::Video(crate::t!("fdsc 无法解析 HEVCDecoderConfigurationRecord"))
            })?;
            (nls, v, s, p)
        }
    };

    Ok(Some(VideoFormatDesc {
        codec,
        width,
        height,
        nalu_length_size,
        vps,
        sps,
        pps,
    }))
}

/// Parse an audio `fdsc` chunk (`mdia/soun` + `asbd` AudioStreamBasicDescription).
fn parse_audio_fdsc(bytes: &[u8]) -> Result<Option<AudioFormatDesc>> {
    let mut off = 0usize;
    let (m_magic, m_pay) = read_cm_chunk(bytes, &mut off)?;
    if m_magic != MAGIC_MDIA || m_pay.len() != 4 {
        return Ok(None);
    }
    if u32_le(m_pay) != MAGIC_SOUN {
        return Ok(None);
    }
    let mut fmt = AudioFormatDesc::default();
    while off + 8 <= bytes.len() {
        let (magic, pay) = read_cm_chunk(bytes, &mut off)?;
        if magic == MAGIC_ASBD && pay.len() >= 36 {
            let rate = f64::from_bits(u64_le(&pay[0..8]));
            if rate.is_finite() && rate >= 8_000.0 && rate <= 192_000.0 {
                fmt.sample_rate = rate.round() as u32;
            }
            let format_id = u32_le(&pay[8..12]);
            if format_id != MAGIC_LPCM {
                log::warn!(
                    "{}",
                    crate::t!(
                        "QuickTime 音频 fdsc 非 LPCM formatID=0x{}",
                        format!("{format_id:08X}")
                    )
                );
            }
            let channels = u32_le(&pay[28..32]);
            if (1..=8).contains(&channels) {
                fmt.channels = channels as u16;
            }
            let bits = u32_le(&pay[32..36]);
            if matches!(bits, 8 | 16 | 24 | 32) {
                fmt.bits = bits as u16;
            }
        }
    }
    Ok(Some(fmt))
}

/// Parse an `ASYN/EAT!` packet payload (without outer 4-byte length field) into audio PCM.
pub fn parse_audio_sample_packet(payload: &[u8]) -> Result<ParsedAudioSample> {
    if payload.len() < 24 {
        return Err(IscrcpyError::Video(crate::t!("EAT 包过短")));
    }
    let sample_len = u32_le(&payload[16..20]) as usize;
    if sample_len < 8 || 16 + sample_len > payload.len() {
        return Err(IscrcpyError::Video(crate::t!("非法 EAT sbuf 长度: {}", sample_len)));
    }
    let sbuf = &payload[20..16 + sample_len];
    if sbuf.len() < 4 || u32_le(&sbuf[0..4]) != MAGIC_SBUF {
        return Err(IscrcpyError::Video(crate::t!("EAT 缺少 sbuf 魔数")));
    }

    let mut off = 4usize;
    let mut format = AudioFormatDesc::default();
    let mut sample_data = Vec::new();
    let mut pts_us = 0u64;
    while off < sbuf.len() {
        let (magic, chunk) = read_cm_chunk(sbuf, &mut off)?;
        match magic {
            MAGIC_OPTS => {
                if chunk.len() >= 16 {
                    let val = u64_le(&chunk[0..8]) as i64;
                    let scale = u32_le(&chunk[8..12]) as i32;
                    let flags = u32_le(&chunk[12..16]);
                    if scale > 0 && (flags & 1) != 0 && val >= 0 {
                        pts_us = ((val as u128) * 1_000_000 / (scale as u128)) as u64;
                    }
                }
            }
            MAGIC_SDAT => {
                sample_data = chunk.to_vec();
            }
            MAGIC_FDSC => {
                if let Ok(Some(f)) = parse_audio_fdsc(chunk) {
                    format = f;
                }
            }
            MAGIC_STIA | MAGIC_NSMP | MAGIC_SSIZ | MAGIC_SARY | MAGIC_SATT => {}
            _ => {}
        }
    }
    Ok(ParsedAudioSample {
        format,
        sample_data,
        pts_us,
    })
}

/// Parse QuickTime `satt` sample attachments for index 29 (`display_rotation` wire value).
fn parse_satt_display_rotation(bytes: &[u8]) -> Option<u32> {
    let mut off = 0usize;
    let mut result = None;
    while off < bytes.len() {
        let Ok((magic, pair)) = read_cm_chunk(bytes, &mut off) else {
            break;
        };
        if magic != MAGIC_KEYV {
            continue;
        }
        let mut pos = 0usize;
        let Ok((key_magic, key_payload)) = read_cm_chunk(pair, &mut pos) else {
            continue;
        };
        let Ok((val_magic, val_payload)) = read_cm_chunk(pair, &mut pos) else {
            continue;
        };
        if key_magic == MAGIC_IDXK
            && key_payload.len() == 2
            && u16::from_le_bytes([key_payload[0], key_payload[1]]) == 29
            && val_magic == MAGIC_NMBV
            && val_payload.len() >= 5
            && val_payload[0] == 3
        {
            result = Some(u32_le(&val_payload[1..5]));
        }
    }
    result
}

/// Parse an `ASYN/FEED` packet payload (without the outer 4-byte length field) into a `ParsedVideoSample`.
pub fn parse_feed_packet(payload: &[u8]) -> Result<ParsedVideoSample> {
    if payload.len() < 24 {
        return Err(IscrcpyError::Video(crate::t!("FEED 包过短")));
    }
    let sample_len = u32_le(&payload[16..20]) as usize;
    if sample_len < 8 || 16 + sample_len > payload.len() {
        return Err(IscrcpyError::Video(crate::t!("非法 FEED sbuf 长度: {}", sample_len)));
    }
    let sbuf = &payload[20..16 + sample_len];
    if sbuf.len() < 4 || u32_le(&sbuf[0..4]) != MAGIC_SBUF {
        return Err(IscrcpyError::Video(crate::t!("FEED 缺少 sbuf 魔数")));
    }

    let mut off = 4usize;
    let mut format = None;
    let mut sample_data = Vec::new();
    let mut sample_sizes = Vec::new();
    let mut pts_us = 0u64;
    let mut display_rotation = None;

    while off < sbuf.len() {
        let (magic, chunk) = read_cm_chunk(sbuf, &mut off)?;
        match magic {
            MAGIC_OPTS => {
                if chunk.len() >= 16 {
                    let val = u64_le(&chunk[0..8]) as i64;
                    let scale = u32_le(&chunk[8..12]) as i32;
                    let flags = u32_le(&chunk[12..16]);
                    if scale > 0 && (flags & 1) != 0 && val >= 0 {
                        pts_us = ((val as u128) * 1_000_000 / (scale as u128)) as u64;
                    }
                }
            }
            MAGIC_SDAT => {
                sample_data = chunk.to_vec();
            }
            MAGIC_SSIZ => {
                for c in chunk.chunks_exact(4) {
                    sample_sizes.push(u32_le(c));
                }
            }
            MAGIC_FDSC => {
                format = parse_video_fdsc(chunk)?;
            }
            MAGIC_SATT => {
                display_rotation = parse_satt_display_rotation(chunk);
            }
            MAGIC_STIA | MAGIC_NSMP | MAGIC_SARY => {}
            _ => {}
        }
    }

    Ok(ParsedVideoSample {
        format,
        sample_data,
        sample_sizes,
        pts_us,
        display_rotation,
    })
}

/// Convert length-prefixed AVCC/HVCC sample data to Annex-B (`00 00 00 01`) and report whether it
/// contains a random-access keyframe (H.264 IDR or HEVC IRAP).
pub fn length_prefixed_to_annexb(
    sample: &[u8],
    codec: VideoCodec,
    nalu_len_size: u8,
) -> (Vec<u8>, bool) {
    let width = (nalu_len_size as usize).clamp(1, 4);
    let mut out = Vec::with_capacity(sample.len() + 32);
    let mut is_keyframe = false;
    let mut off = 0usize;
    while off + width <= sample.len() {
        let mut nlen = 0usize;
        for i in 0..width {
            nlen = (nlen << 8) | (sample[off + i] as usize);
        }
        off += width;
        if nlen == 0 || off + nlen > sample.len() {
            break;
        }
        let nalu = &sample[off..off + nlen];
        match codec {
            VideoCodec::H264 => {
                if (nalu[0] & 0x1F) == 5 {
                    is_keyframe = true;
                }
            }
            VideoCodec::Hevc => {
                let t = (nalu[0] >> 1) & 0x3F;
                if (16..=21).contains(&t) {
                    is_keyframe = true;
                }
            }
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);
        off += nlen;
    }
    (out, is_keyframe)
}

// ============================================================================
// QuickTime session state machine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QtState {
    WaitingForPing,
    WaitingForAudioClock,
    Negotiating,
    Streaming,
    Stopping,
    Stopped,
}

pub struct QtSessionProtocol {
    pub state: QtState,
    pub request_width: u32,
    pub request_height: u32,
    pub request_audio: bool,
    epoch: Instant,
    device_audio_clock: u64,
    local_audio_clock: u64,
    device_video_clock: u64,
    local_video_clock: u64,
    local_host_clock: u64,
    pub video_frames: u64,
    pub audio_packets: u64,
    pub current_format: Option<VideoFormatDesc>,
}

pub struct QtProtocolStep {
    pub outbound: Vec<Vec<u8>>,
    pub video_sample: Option<ParsedVideoSample>,
    pub audio_sample: Option<ParsedAudioSample>,
    pub got_rels: bool,
}

impl QtSessionProtocol {
    pub fn new(request_width: u32, request_height: u32, request_audio: bool) -> Self {
        Self {
            state: QtState::WaitingForPing,
            request_width,
            request_height,
            request_audio,
            epoch: Instant::now(),
            device_audio_clock: 0,
            local_audio_clock: 0,
            device_video_clock: 0,
            local_video_clock: 0,
            local_host_clock: 0,
            video_frames: 0,
            audio_packets: 0,
            current_format: None,
        }
    }

    pub fn process(&mut self, pkt: &QtPacket) -> Result<QtProtocolStep> {
        let mut step = QtProtocolStep {
            outbound: Vec::new(),
            video_sample: None,
            audio_sample: None,
            got_rels: false,
        };

        match pkt.kind {
            PacketKind::Ping => {
                log::info!("{}", crate::t!("QuickTime USB: 收到 PING，回发 PING 握手"));
                step.outbound.push(make_ping());
                self.state = QtState::WaitingForAudioClock;
            }
            PacketKind::Sync => {
                if pkt.payload.len() < 24 {
                    return Ok(step);
                }
                let corr = u64_le(&pkt.payload[16..24]);
                match pkt.subtype {
                    SUB_CWPA => {
                        if pkt.payload.len() < 32 {
                            return Err(IscrcpyError::Video(crate::t!("CWPA 缺少设备音频时钟")));
                        }
                        self.device_audio_clock = u64_le(&pkt.payload[24..32]);
                        self.local_audio_clock = self.device_audio_clock.wrapping_add(0x1000);
                        log::info!(
                            "{}",
                            crate::t!(
                                "QuickTime USB: 收到 CWPA，发送 Valeria=true HPD1 ({}x{})",
                                self.request_width,
                                self.request_height
                            )
                        );
                        step.outbound
                            .push(make_hpd1_demo(self.request_width, self.request_height));
                        step.outbound
                            .push(make_clock_reply(corr, self.local_audio_clock));
                        if self.request_audio
                            && !matches!(self.state, QtState::Stopping | QtState::Stopped)
                        {
                            step.outbound.push(make_hpa1(self.device_audio_clock));
                        }
                        self.state = QtState::Negotiating;
                    }
                    SUB_AFMT => {
                        step.outbound.push(make_afmt_reply(corr));
                    }
                    SUB_CVRP => {
                        if pkt.payload.len() < 32 {
                            return Err(IscrcpyError::Video(crate::t!("CVRP 缺少设备视频时钟")));
                        }
                        self.device_video_clock = u64_le(&pkt.payload[24..32]);
                        self.local_video_clock = self.device_video_clock.wrapping_add(0x1000AF);
                        log::info!(
                            "{}",
                            crate::t!("QuickTime USB: 收到 CVRP，发送 NEED 启动实时视频流")
                        );
                        step.outbound.push(make_need(self.device_video_clock));
                        step.outbound
                            .push(make_clock_reply(corr, self.local_video_clock));
                    }
                    SUB_CLOK => {
                        self.local_host_clock = pkt.clock_ref.wrapping_add(0x10000);
                        step.outbound
                            .push(make_clock_reply(corr, self.local_host_clock));
                    }
                    SUB_TIME => {
                        let nanos = self.epoch.elapsed().as_nanos().min(i64::MAX as u128) as i64;
                        step.outbound.push(make_time_reply(corr, nanos));
                    }
                    SUB_SKEW => {
                        step.outbound.push(make_skew_reply(corr, 48000.0));
                    }
                    SUB_GO => {
                        step.outbound.push(make_zero_reply(corr));
                    }
                    SUB_STOP => {
                        step.outbound.push(make_zero_reply(corr));
                        if self.state == QtState::Stopping {
                            self.state = QtState::Stopped;
                        }
                    }
                    _ => {}
                }
            }
            PacketKind::Async => match pkt.subtype {
                SUB_FEED => {
                    let tearing_down = matches!(self.state, QtState::Stopping | QtState::Stopped);
                    match parse_feed_packet(&pkt.payload) {
                        Ok(sample) => {
                            if let Some(ref f) = sample.format {
                                self.current_format = Some(f.clone());
                            }
                            self.video_frames += 1;
                            if !tearing_down {
                                self.state = QtState::Streaming;
                                step.video_sample = Some(sample);
                            }
                        }
                        Err(e) => {
                            log::warn!("{}", crate::t!("QuickTime FEED 解析失败: {}", e));
                        }
                    }
                    if !tearing_down && self.device_video_clock != 0 {
                        step.outbound.push(make_need(self.device_video_clock));
                    }
                }
                SUB_EAT => {
                    self.audio_packets += 1;
                    if self.request_audio {
                        match parse_audio_sample_packet(&pkt.payload) {
                            Ok(sample) => {
                                if !sample.sample_data.is_empty() {
                                    step.audio_sample = Some(sample);
                                }
                            }
                            Err(e) => log::warn!(
                                "{}",
                                crate::t!("QuickTime EAT 解析失败: {}", e)
                            ),
                        }
                    }
                }
                SUB_RELS => {
                    step.got_rels = true;
                }
                _ => {}
            },
            PacketKind::Reply | PacketKind::Unknown => {}
        }

        Ok(step)
    }

    pub fn stop_messages(&mut self) -> Vec<Vec<u8>> {
        self.state = QtState::Stopping;
        let mut msgs = Vec::new();
        if self.request_audio {
            let clk = if self.device_audio_clock != 0 {
                self.device_audio_clock
            } else {
                EMPTY_CLOCK_REF
            };
            msgs.push(make_async_control(SUB_HPA0, clk));
        }
        msgs.push(make_async_control(SUB_HPD0, EMPTY_CLOCK_REF));
        msgs
    }

    pub fn final_stop_message(&mut self) -> Vec<u8> {
        self.state = QtState::Stopped;
        make_async_control(SUB_HPD0, EMPTY_CLOCK_REF)
    }

    pub fn device_video_clock(&self) -> u64 {
        self.device_video_clock
    }
}

// ============================================================================
// High-level Pure-USB QuickTime runner (activation + streaming + safe teardown)
// ============================================================================

/// Options for QuickTime pure-USB mirroring.
#[derive(Debug, Clone)]
pub struct QuickTimeOptions {
    pub serial: String,
    pub native_width: u32,
    pub native_height: u32,
    /// When `false` (default), iPad keeps playing audio through its own speakers/headphones
    /// instead of silencing them when Windows doesn't play PCM audio.
    pub request_audio: bool,
}

/// Result of activating QuickTime hidden USB configuration before launching video + USBMux bridge.
pub struct ActivatedQuickTimeUsb {
    pub serial: String,
    pub product_id: u16,
    pub quicktime_config: u8,
    pub newly_activated: bool,
    pub qt_handle: LibUsb0InterfaceHandle,
}

/// Ensure `libusb-win32` filter driver is installed, activate QuickTime hidden USB configuration
/// via the BSOD-safe isolated child process (`iscrcpy usb-switch activate`), and open the `0x2A`
/// bulk interface.
pub fn activate_and_open_quicktime(serial: &str) -> Result<ActivatedQuickTimeUsb> {
    if !is_filter_ready(Some(serial)) {
        return Err(IscrcpyError::Video(crate::t!(
            "尚未为当前 iOS 设备安装 libusb-win32 逐设备 USB 滤镜驱动（QuickTime 纯 USB 投屏前置条件）。\n请在管理员 PowerShell 中一次性运行：\niscrcpy driver install（或 powershell -ExecutionPolicy Bypass -File scripts\\install-usb-filter.ps1）"
        )));
    }

    let before = probe_apple_device(serial)?;
    let expected_qt_cfg = before.expected_quicktime_configuration;

    if before.quicktime_active() {
        // A stale QuickTime config left behind by a killed process won't send PING until reset.
        // Restore cleanly first so we get a fresh PING handshake!
        log::info!(
            "{}",
            crate::t!(
                "检测到设备 {} 已处于遗留 QuickTime 配置 {}，先隔离恢复再重新激活以获取全新会话...",
                before.serial,
                before.active_configuration
            )
        );
        let _ = run_isolated_config_switch(false, &before.serial, before.active_configuration);
        std::thread::sleep(Duration::from_millis(500));
        let refreshed = probe_apple_device(serial)?;
        run_isolated_config_switch(
            true,
            &refreshed.serial,
            refreshed.expected_quicktime_configuration,
        )?;
    } else {
        run_isolated_config_switch(true, &before.serial, expected_qt_cfg)?;
    }
    let newly_activated = true;

    let qt_handle =
        LibUsb0InterfaceHandle::open_quicktime(serial, expected_qt_cfg, newly_activated)?;
    let qt_cfg = qt_handle.endpoints.configuration;
    let pid = qt_handle.identity.product_id;
    let real_serial = qt_handle.identity.serial.clone();

    Ok(ActivatedQuickTimeUsb {
        serial: real_serial,
        product_id: pid,
        quicktime_config: qt_cfg,
        newly_activated,
        qt_handle,
    })
}

/// Restore normal Apple USB configuration via the isolated child process AFTER all `libusb0`
/// handles (`0x2A` QuickTime AND `0xFE` USBMux) have been dropped!
pub fn restore_normal_usb_config(serial: &str, quicktime_config: u8) {
    if let Err(e) = run_isolated_config_switch(false, serial, quicktime_config) {
        log::warn!(
            "{}",
            crate::t!("恢复普通 Apple USB 配置时出现提示（设备若已在普通配置可忽略）: {}", e)
        );
    }
}

#[derive(Debug)]
struct DecodeJob {
    format: VideoFormatDesc,
    sample_data: Vec<u8>,
    sample_sizes: Vec<u32>,
    pts_us: u64,
    display_rotation_turns: u8,
    is_keyframe: bool,
    reset_decoder: bool,
}

#[derive(Default)]
struct DecodeQueueState {
    jobs: VecDeque<DecodeJob>,
    bytes: usize,
    recovering: bool,
    closed: bool,
}

const DECODE_QUEUE_MAX_JOBS: usize = 24;
const DECODE_QUEUE_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Bounded non-blocking sample queue. The USB reader thread must never wait on the decoder
/// (delayed NEED replies can terminate the iOS QuickTime stream). On overflow we drop everything
/// and wait for the next random-access frame, which then rebuilds the decoder cleanly instead of
/// feeding a broken reference chain and freezing on inter frames.
struct DecodeQueue {
    state: Mutex<DecodeQueueState>,
    cv: Condvar,
}

impl DecodeQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(DecodeQueueState::default()),
            cv: Condvar::new(),
        }
    }

    fn push(&self, mut job: DecodeJob) {
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if st.closed {
            return;
        }
        let size = job.sample_data.len();
        if st.recovering {
            if !job.is_keyframe {
                return;
            }
            st.jobs.clear();
            st.bytes = 0;
            job.reset_decoder = true;
            st.recovering = false;
            st.bytes = size;
            st.jobs.push_back(job);
            self.cv.notify_one();
            return;
        }
        if st.jobs.len() >= DECODE_QUEUE_MAX_JOBS
            || st.bytes.saturating_add(size) > DECODE_QUEUE_MAX_BYTES
        {
            let dropped = st.jobs.len();
            let dropped_bytes = st.bytes;
            st.jobs.clear();
            st.bytes = 0;
            if job.is_keyframe {
                job.reset_decoder = true;
                st.bytes = size;
                st.jobs.push_back(job);
            } else {
                st.recovering = true;
            }
            log::warn!(
                "{}",
                crate::t!(
                    "QuickTime 解码队列过载，丢弃 {} 帧/{} 字节并等待下一个关键帧重建解码器",
                    dropped,
                    dropped_bytes
                )
            );
            self.cv.notify_one();
            return;
        }
        st.bytes += size;
        st.jobs.push_back(job);
        self.cv.notify_one();
    }

    fn pop(&self) -> Option<DecodeJob> {
        let mut st = self.state.lock().ok()?;
        loop {
            if let Some(job) = st.jobs.pop_front() {
                st.bytes = st.bytes.saturating_sub(job.sample_data.len());
                return Some(job);
            }
            if st.closed {
                return None;
            }
            st = self.cv.wait(st).ok()?;
        }
    }

    fn close(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.closed = true;
            self.cv.notify_all();
        }
    }
}

fn split_sample_slices<'a>(data: &'a [u8], sizes: &[u32]) -> Vec<&'a [u8]> {
    if sizes.len() > 1 {
        let mut list = Vec::with_capacity(sizes.len());
        let mut off = 0usize;
        for &sz in sizes {
            let s = sz as usize;
            if s > 0 && off + s <= data.len() {
                list.push(&data[off..off + s]);
                off += s;
            }
        }
        list
    } else {
        vec![data]
    }
}

fn length_prefixed_contains_keyframe(sample: &[u8], codec: VideoCodec, nalu_len_size: u8) -> bool {
    let width = (nalu_len_size as usize).clamp(1, 4);
    let mut off = 0usize;
    while off + width <= sample.len() {
        let mut nlen = 0usize;
        for i in 0..width {
            nlen = (nlen << 8) | (sample[off + i] as usize);
        }
        off += width;
        if nlen == 0 || off + nlen > sample.len() {
            break;
        }
        let nalu = &sample[off..off + nlen];
        match codec {
            VideoCodec::H264 => {
                if (nalu[0] & 0x1F) == 5 {
                    return true;
                }
            }
            VideoCodec::Hevc => {
                let t = (nalu[0] >> 1) & 0x3F;
                if (16..=21).contains(&t) {
                    return true;
                }
            }
        }
        off += nlen;
    }
    false
}

fn job_contains_keyframe(data: &[u8], sizes: &[u32], codec: VideoCodec, nalu_len_size: u8) -> bool {
    if sizes.len() > 1 {
        split_sample_slices(data, sizes)
            .into_iter()
            .any(|sample| length_prefixed_contains_keyframe(sample, codec, nalu_len_size))
    } else {
        length_prefixed_contains_keyframe(data, codec, nalu_len_size)
    }
}

/// Run the QuickTime USB bulk read loop + decoupled Media Foundation H.264/HEVC decode worker
/// until `stop_rx` signals shutdown. Returns the closed state cleanly so the caller can drop any
/// coexistent USBMux handle and then call [`restore_normal_usb_config`].
pub async fn run_quicktime_stream(
    activated: ActivatedQuickTimeUsb,
    opts: QuickTimeOptions,
    mailbox: Arc<FrameMailbox>,
    mut stop_rx: watch::Receiver<bool>,
    sink: StreamSink,
) -> Result<()> {
    mailbox.set_backend_name("QuickTime USB (等待设备 PING...)");

    // Decoupled Media Foundation decode thread so USB NEED replies are NEVER blocked!
    let decode_queue = Arc::new(DecodeQueue::new());
    let queue_worker = Arc::clone(&decode_queue);
    let mb_dec = Arc::clone(&mailbox);
    let sink_dec = sink.clone();
    let dec_thread = std::thread::Builder::new()
        .name("iscrcpy-qt-decoder".into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut decoder: Option<VideoDecoder> = None;
                let mut active_fmt: Option<VideoFormatDesc> = None;
                let mut awaiting_idr = false;
                let mut last_init_failure: Option<Instant> = None;
                let mut last_logged_rotation: Option<u8> = None;

                while let Some(job) = queue_worker.pop() {
                    if job.reset_decoder {
                        decoder = None;
                        active_fmt = None;
                        awaiting_idr = true;
                    }
                    if active_fmt.as_ref() != Some(&job.format) {
                        if let Some(prev) = active_fmt.as_ref() {
                            log::info!(
                                "{}",
                                crate::t!(
                                    "QuickTime 视频格式变化: {} {}x{} -> {} {}x{}",
                                    format!("{:?}", prev.codec),
                                    prev.width,
                                    prev.height,
                                    format!("{:?}", job.format.codec),
                                    job.format.width,
                                    job.format.height
                                )
                            );
                        }
                        decoder = None;
                        active_fmt = None;
                        awaiting_idr = true;
                    }
                    if last_logged_rotation != Some(job.display_rotation_turns) {
                        last_logged_rotation = Some(job.display_rotation_turns);
                        if job.display_rotation_turns != 0 {
                            log::info!(
                                "{}",
                                crate::t!(
                                    "QuickTime 画面方向附件: 顺时针旋转 {} × 90°",
                                    job.display_rotation_turns
                                )
                            );
                        }
                    }

                    let slices = split_sample_slices(&job.sample_data, &job.sample_sizes);
                    for raw_sample in slices {
                        if raw_sample.is_empty() {
                            continue;
                        }
                        let is_key = length_prefixed_contains_keyframe(
                            raw_sample,
                            job.format.codec,
                            job.format.nalu_length_size,
                        );
                        if decoder.is_none() || awaiting_idr {
                            if !is_key {
                                continue;
                            }
                            if decoder.is_none() {
                                if let Some(failed_at) = last_init_failure {
                                    if failed_at.elapsed() < Duration::from_millis(500) {
                                        continue;
                                    }
                                }
                                let hint = if job.format.width > 0 && job.format.height > 0 {
                                    Some((job.format.width, job.format.height))
                                } else {
                                    None
                                };
                                match VideoDecoder::new_with_hint(job.format.codec, hint) {
                                    Ok(d) => {
                                        log::info!(
                                            "{}",
                                            crate::t!(
                                                "QuickTime USB 解码器就绪: {} {}x{}",
                                                format!("{:?}", job.format.codec),
                                                job.format.width,
                                                job.format.height
                                            )
                                        );
                                        decoder = Some(d);
                                        active_fmt = Some(job.format.clone());
                                        awaiting_idr = false;
                                        last_init_failure = None;
                                        mb_dec.set_backend_name(format!(
                                            "QuickTime USB ({:?})",
                                            job.format.codec
                                        ));
                                    }
                                    Err(e) => {
                                        log::error!(
                                            "{}",
                                            crate::t!("初始化 Media Foundation 解码器失败: {}", e)
                                        );
                                        last_init_failure = Some(Instant::now());
                                        continue;
                                    }
                                }
                            } else {
                                awaiting_idr = false;
                            }
                        }
                        let Some(dec) = decoder.as_mut() else {
                            continue;
                        };

                        let (nal_annexb, key_in_sample) = length_prefixed_to_annexb(
                            raw_sample,
                            job.format.codec,
                            job.format.nalu_length_size,
                        );
                        if nal_annexb.is_empty() {
                            continue;
                        }
                        let is_key = is_key || key_in_sample;
                        let mut au = Vec::with_capacity(nal_annexb.len() + 128);
                        if is_key {
                            au.extend_from_slice(&job.format.parameter_sets_annexb());
                        }
                        au.extend_from_slice(&nal_annexb);

                        mb_dec.record_encoded(&au);
                        if let Some(rec) = &sink_dec.recorder {
                            let video_cfg = VideoTrackConfig {
                                codec: job.format.codec,
                                width: job.format.width,
                                height: job.format.height,
                                vps: job.format.vps.clone(),
                                sps: job.format.sps.clone(),
                                pps: job.format.pps.clone(),
                            };
                            rec.push_video(
                                &video_cfg,
                                &au,
                                job.pts_us,
                                is_key,
                                job.display_rotation_turns,
                            );
                        }
                        match dec.decode(&au, job.pts_us) {
                            Ok(frames) => {
                                if !frames.is_empty() {
                                    mb_dec.set_display_rotation_turns(job.display_rotation_turns);
                                }
                                for mut frame in frames {
                                    if job.display_rotation_turns != 0
                                        && !crate::video::rotate_nv12_frame_clockwise(
                                            &mut frame,
                                            job.display_rotation_turns as u32,
                                        )
                                    {
                                        log::warn!(
                                            "{}",
                                            crate::t!(
                                                "无法旋转 NV12 帧 ({}x{}, stride={})，保持原始朝向",
                                                frame.width,
                                                frame.height,
                                                frame.stride
                                            )
                                        );
                                    }
                                    mb_dec.publish(frame);
                                }
                            }
                            Err(e) => {
                                log::warn!(
                                    "{}",
                                    crate::t!(
                                        "QuickTime 帧解码错误，丢弃旧解码器并等待下个关键帧恢复: {}",
                                        e
                                    )
                                );
                                decoder = None;
                                active_fmt = None;
                                awaiting_idr = true;
                                last_init_failure = None;
                                break;
                            }
                        }
                    }
                }
            }));
            if result.is_err() {
                log::error!("{}", crate::t!("QuickTime 解码线程异常退出"));
                mb_dec.set_backend_name("QuickTime USB 解码异常");
            }
        })
        .map_err(|e| IscrcpyError::Video(crate::t!("创建 QuickTime 解码线程失败: {}", e)))?;

    // Run blocking USB read/handshake loop on a dedicated OS thread
    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag_w = Arc::clone(&stop_flag);
    let stop_watcher = tokio::spawn(async move {
        let _ = stop_rx.changed().await;
        stop_flag_w.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let usb_result = tokio::task::spawn_blocking(move || -> Result<()> {
        let usb = activated.qt_handle;
        let mut framer = StreamFramer::new();
        let mut proto =
            QtSessionProtocol::new(opts.native_width, opts.native_height, opts.request_audio);
        let mut read_buf = vec![0u8; 512 * 1024];

        let ping_recovery_at = Instant::now() + Duration::from_secs(1);
        let ping_deadline = Instant::now() + Duration::from_secs(10);
        let mut ping_recovery_sent = false;
        let mut audio_fallback_sent = false;
        let mut cwpa_received_at: Option<Instant> = None;
        let mut last_rx = Instant::now();
        let mut last_need_at = Instant::now();
        let mut last_stall_warn: Option<Instant> = None;
        let mut write_failures = 0u32;
        let mut current_display_rotation: Option<u32> = None;

        while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
            let n = usb.bulk_read(&mut read_buf, 250)?;
            if n == 0 {
                if proto.state == QtState::WaitingForPing {
                    let now = Instant::now();
                    if !ping_recovery_sent && now >= ping_recovery_at {
                        ping_recovery_sent = true;
                        if activated.newly_activated {
                            if let Err(e) = usb.recover_quicktime_handshake() {
                                log::debug!("QuickTime 0x40/0x40 握手唤醒提示: {e}");
                            }
                        }
                        if let Err(e) = usb.bulk_write(&make_ping(), 1000) {
                            log::debug!("QuickTime 主动 PING 发送提示: {e}");
                        }
                    } else if now >= ping_deadline {
                        return Err(IscrcpyError::Video(crate::t!(
                            "QuickTime USB 端点已打开但设备 10 秒内未返回 PING（请确认 iPad/iPhone 已解锁亮屏）"
                        )));
                    }
                } else if proto.state == QtState::Negotiating
                    && !proto.request_audio
                    && !audio_fallback_sent
                {
                    // Fallback: if an iOS version requires HPA1 before sending CVRP, send HPA1 after 2s
                    if let Some(t_cwpa) = cwpa_received_at {
                        if t_cwpa.elapsed() >= Duration::from_secs(2) && proto.device_audio_clock != 0
                        {
                            audio_fallback_sent = true;
                            proto.request_audio = true;
                            log::info!(
                                "{}",
                                crate::t!("QuickTime USB: 2s 未收到 CVRP，补发 HPA1 音频协商...")
                            );
                            let _ = usb.bulk_write(&make_hpa1(proto.device_audio_clock), 1000);
                        }
                    }
                } else if proto.state == QtState::Streaming && proto.device_video_clock() != 0 {
                    // Keep the capture stream alive and surface stalls if the device pauses
                    // FEED packets after a rotation or while the screen is blanked.
                    if last_rx.elapsed() >= Duration::from_secs(2)
                        && last_need_at.elapsed() >= Duration::from_millis(600)
                    {
                        let need = make_need(proto.device_video_clock());
                        let _ = usb.bulk_write(&need, 500);
                        last_need_at = Instant::now();
                        if last_stall_warn
                            .map(|t| t.elapsed() >= Duration::from_secs(3))
                            .unwrap_or(true)
                        {
                            log::warn!(
                                "{}",
                                crate::t!(
                                    "QuickTime USB 已 {} 秒未收到设备视频数据，正在重发 NEED 等待恢复",
                                    format!("{:.1}", last_rx.elapsed().as_secs_f32())
                                )
                            );
                            last_stall_warn = Some(Instant::now());
                        }
                    }
                }
                continue;
            }
            last_rx = Instant::now();

            let packets = framer.push(&read_buf[..n])?;
            for pkt in packets {
                if pkt.kind == PacketKind::Sync && pkt.subtype == SUB_CWPA {
                    cwpa_received_at = Some(Instant::now());
                }
                let step = proto.process(&pkt)?;
                for out in step.outbound {
                    match usb.bulk_write(&out, 1000) {
                        Ok(()) => write_failures = 0,
                        Err(e) => {
                            write_failures += 1;
                            log::warn!(
                                "{}",
                                crate::t!(
                                    "QuickTime 协议回复写入失败 ({}/10)，将继续读取后重试: {}",
                                    write_failures,
                                    e
                                )
                            );
                            if write_failures >= 10 {
                                return Err(e);
                            }
                        }
                    }
                }
                if let Some(sample) = step.video_sample {
                    if sample.display_rotation.is_some() {
                        current_display_rotation = sample.display_rotation;
                    }
                    if !sample.sample_data.is_empty() {
                        if let Some(fmt) = sample
                            .format
                            .clone()
                            .or_else(|| proto.current_format.clone())
                        {
                            let is_keyframe = job_contains_keyframe(
                                &sample.sample_data,
                                &sample.sample_sizes,
                                fmt.codec,
                                fmt.nalu_length_size,
                            );
                            let rotation_turns = crate::video::quicktime_display_rotation_turns(
                                current_display_rotation,
                            )
                            .unwrap_or(0);
                            let job = DecodeJob {
                                format: fmt,
                                sample_data: sample.sample_data,
                                sample_sizes: sample.sample_sizes,
                                pts_us: sample.pts_us,
                                display_rotation_turns: rotation_turns,
                                is_keyframe,
                                reset_decoder: false,
                            };
                            // Never block the USB read/NEED thread!
                            decode_queue.push(job);
                        }
                    }
                }
                if let Some(audio_sample) = step.audio_sample {
                    let fmt_ok = audio_sample.format.sample_rate == 48_000
                        && audio_sample.format.channels == 2
                        && audio_sample.format.bits == 16;
                    if fmt_ok && audio_sample.sample_data.len() % 4 == 0 {
                        if let Some(ctrl) = &sink.audio {
                            ctrl.push_pcm(&audio_sample.sample_data);
                        }
                        if let Some(rec) = &sink.recorder {
                            rec.push_pcm(&audio_sample.sample_data);
                        }
                    } else {
                        log::debug!(
                            "跳过非 48k/16bit/立体声 PCM 音频包: rate={} ch={} bits={}",
                            audio_sample.format.sample_rate,
                            audio_sample.format.channels,
                            audio_sample.format.bits
                        );
                    }
                }
            }
        }

        // Clean QuickTime protocol teardown BEFORE dropping `usb` handle!
        log::info!("{}", crate::t!("正在优雅关闭 QuickTime USB 会话 (HPA0/HPD0)..."));
        let expected_rels = if proto.request_audio { 2 } else { 1 };
        for msg in proto.stop_messages() {
            let _ = usb.bulk_write(&msg, 500);
        }
        let drain_deadline = Instant::now() + Duration::from_secs(3);
        let mut rels_count = 0usize;
        while rels_count < expected_rels && Instant::now() < drain_deadline {
            match usb.bulk_read(&mut read_buf, 200) {
                Ok(0) => continue,
                Ok(n) => {
                    if let Ok(pkts) = framer.push(&read_buf[..n]) {
                        for pkt in pkts {
                            if let Ok(step) = proto.process(&pkt) {
                                for out in step.outbound {
                                    let _ = usb.bulk_write(&out, 400);
                                }
                                if step.got_rels {
                                    rels_count += 1;
                                }
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
        let _ = usb.bulk_write(&proto.final_stop_message(), 400);
        decode_queue.close();
        drop(usb); // Closes 0x2A handle cleanly BEFORE caller runs isolated usb-switch restore!
        Ok(())
    })
    .await;

    stop_watcher.abort();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = dec_thread.join();
    })
    .await;

    match usb_result {
        Ok(res) => res,
        Err(e) => Err(IscrcpyError::Video(crate::t!("QuickTime USB 线程异常: {}", e))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quicktime_wire_encoding_matches_protocol_spec() {
        let ping = make_ping();
        assert_eq!(
            ping,
            vec![
                0x10, 0x00, 0x00, 0x00, 0x67, 0x6E, 0x69, 0x70, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00,
                0x00, 0x00
            ]
        );

        let need = make_need(0x0000_0001_1353_8DA0);
        assert_eq!(need.len(), 20);
        assert_eq!(&need[0..8], &[0x14, 0, 0, 0, 0x6E, 0x79, 0x73, 0x61]);
        assert_eq!(&need[16..20], &[0x64, 0x65, 0x65, 0x6E]); // "need" little-endian
    }

    fn cm_chunk(magic: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_le_bytes());
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn satt_display_rotation_parses_index_29_attachment() {
        for wire in [0u32, 3, 4, 7] {
            let key = cm_chunk(MAGIC_IDXK, &29u16.to_le_bytes());
            let mut nmbv = vec![3u8];
            nmbv.extend_from_slice(&wire.to_le_bytes());
            let value = cm_chunk(MAGIC_NMBV, &nmbv);
            let mut pair = key.clone();
            pair.extend_from_slice(&value);
            // Unrelated attachments before the rotation entry must be skipped safely.
            let other_key = cm_chunk(MAGIC_IDXK, &1u16.to_le_bytes());
            let mut other_pair = other_key;
            other_pair.extend_from_slice(&value);
            let mut combined = cm_chunk(MAGIC_KEYV, &other_pair);
            combined.extend_from_slice(&cm_chunk(MAGIC_KEYV, &pair));
            assert_eq!(parse_satt_display_rotation(&combined), Some(wire));
        }
        assert_eq!(parse_satt_display_rotation(&[]), None);
    }

    #[test]
    fn decode_queue_overflow_drops_until_next_keyframe() {
        fn job(key: bool, size: usize) -> DecodeJob {
            DecodeJob {
                format: VideoFormatDesc {
                    codec: VideoCodec::H264,
                    width: 32,
                    height: 32,
                    nalu_length_size: 4,
                    vps: Vec::new(),
                    sps: Vec::new(),
                    pps: Vec::new(),
                },
                sample_data: vec![0u8; size],
                sample_sizes: Vec::new(),
                pts_us: 0,
                display_rotation_turns: 0,
                is_keyframe: key,
                reset_decoder: false,
            }
        }
        let queue = DecodeQueue::new();
        for _ in 0..DECODE_QUEUE_MAX_JOBS {
            queue.push(job(false, 8));
        }
        // Overflow on an inter frame discards queued frames and enters recovery.
        queue.push(job(false, 8));
        {
            let st = queue.state.lock().unwrap();
            assert_eq!(st.jobs.len(), 0);
            assert!(st.recovering);
        }
        // More inter frames are ignored while recovering.
        queue.push(job(false, 8));
        {
            let st = queue.state.lock().unwrap();
            assert_eq!(st.jobs.len(), 0);
            assert!(st.recovering);
        }
        // The next keyframe is admitted and flagged to rebuild the decoder.
        queue.push(job(true, 16));
        {
            let st = queue.state.lock().unwrap();
            assert_eq!(st.jobs.len(), 1);
            assert!(!st.recovering);
            assert!(st.jobs[0].reset_decoder);
            assert!(st.jobs[0].is_keyframe);
        }
        let popped = queue.pop().expect("keyframe job");
        assert!(popped.reset_decoder);
        queue.close();
        assert!(queue.pop().is_none());
    }

    #[test]
    fn framer_and_protocol_pass_real_apple_fixtures_if_present() {
        let fixture_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.ultragamestudio/docs/reading/quicktime_video_hack/screencapture/packet/fixtures");
        if !fixture_dir.is_dir() {
            return;
        }
        let mut proto = QtSessionProtocol::new(1488, 2266, true);
        let mut framer = StreamFramer::new();

        // 1. PING
        let pkts = framer.push(&make_ping()).unwrap();
        let step = proto.process(&pkts[0]).unwrap();
        assert_eq!(step.outbound.len(), 1);
        assert_eq!(proto.state, QtState::WaitingForAudioClock);

        // 2. Real CWPA fixture
        if let Ok(raw) = std::fs::read(fixture_dir.join("cwpa-request1")) {
            let pkts = framer.push(&raw).unwrap();
            assert_eq!(pkts.len(), 1);
            let step = proto.process(&pkts[0]).unwrap();
            assert_eq!(step.outbound.len(), 3); // HPD1 + RPLY + HPA1
            assert_eq!(proto.state, QtState::Negotiating);
        }

        // 3. Real AFMT fixture
        if let Ok(raw) = std::fs::read(fixture_dir.join("afmt-request")) {
            let pkts = framer.push(&raw).unwrap();
            let step = proto.process(&pkts[0]).unwrap();
            assert_eq!(step.outbound.len(), 1);
        }

        // 4. Real CVRP fixture
        if let Ok(raw) = std::fs::read(fixture_dir.join("cvrp-request")) {
            let pkts = framer.push(&raw).unwrap();
            let step = proto.process(&pkts[0]).unwrap();
            assert_eq!(step.outbound.len(), 2); // NEED + RPLY
        }

        // 5. Real FEED fixture (contains real AVCC fdsc + H.264 sample!)
        if let Ok(raw) = std::fs::read(fixture_dir.join("asyn-feed")) {
            // Test arbitrary chunking (split into 77-byte USB fragments!)
            let mut all = Vec::new();
            for chunk in raw.chunks(77) {
                all.extend(framer.push(chunk).unwrap());
            }
            assert_eq!(all.len(), 1);
            let step = proto.process(&all[0]).unwrap();
            assert_eq!(proto.state, QtState::Streaming);
            let sample = step.video_sample.expect("parsed FEED video sample");
            let fmt = sample.format.expect("parsed AVCC fdsc");
            assert_eq!(fmt.codec, VideoCodec::H264);
            assert!(fmt.width > 0 && fmt.height > 0);
            assert!(!fmt.sps.is_empty() && !fmt.pps.is_empty());
            assert!(!sample.sample_data.is_empty());
            let (annexb, _is_key) =
                length_prefixed_to_annexb(&sample.sample_data, fmt.codec, fmt.nalu_length_size);
            assert!(annexb.starts_with(&[0, 0, 0, 1]));
        }
    }

    #[test]
    fn eat_packet_parses_real_audio_pcm() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../../.ultragamestudio/docs/reading/quicktime_video_hack/screencapture/packet/fixtures/asyn-eat",
        );
        let raw = if let Ok(b) = std::fs::read(&fixture) {
            b
        } else {
            // Synthetic EAT packet: asyn + clock + eat! + length + sbuf{fdsc(soun/asbd), opts, sdat}
            let mut asbd = Vec::new();
            asbd.extend_from_slice(&48000.0f64.to_bits().to_le_bytes());
            asbd.extend_from_slice(&MAGIC_LPCM.to_le_bytes());
            asbd.extend_from_slice(&12u32.to_le_bytes());
            asbd.extend_from_slice(&4u32.to_le_bytes());
            asbd.extend_from_slice(&1u32.to_le_bytes());
            asbd.extend_from_slice(&4u32.to_le_bytes());
            asbd.extend_from_slice(&2u32.to_le_bytes());
            asbd.extend_from_slice(&16u32.to_le_bytes());
            asbd.extend_from_slice(&0u32.to_le_bytes());
            let fdsc = wrap_chunk(
                MAGIC_FDSC,
                &[
                    wrap_chunk(MAGIC_MDIA, &MAGIC_SOUN.to_le_bytes()),
                    wrap_chunk(MAGIC_ASBD, &asbd),
                ]
                .concat(),
            );
            let mut opts = Vec::new();
            opts.extend_from_slice(&1u64.to_le_bytes());
            opts.extend_from_slice(&1000u32.to_le_bytes());
            opts.extend_from_slice(&1u32.to_le_bytes());
            opts.extend_from_slice(&0u64.to_le_bytes());
            let opts_chunk = wrap_chunk(MAGIC_OPTS, &opts);
            let pcm_chunk = wrap_chunk(MAGIC_SDAT, &vec![0x22u8; 64]);
            let sbuf_payload = [fdsc, opts_chunk, pcm_chunk].concat();
            let mut sbuf = MAGIC_SBUF.to_le_bytes().to_vec();
            sbuf.extend_from_slice(&sbuf_payload);
            let sample_len = (sbuf.len() + 4) as u32;
            let mut payload = Vec::new();
            payload.extend_from_slice(&MAGIC_ASYN.to_le_bytes());
            payload.extend_from_slice(&0x1234u64.to_le_bytes());
            payload.extend_from_slice(&SUB_EAT.to_le_bytes());
            payload.extend_from_slice(&sample_len.to_le_bytes());
            payload.extend_from_slice(&sbuf);
            payload
        };
        // Real fixture lacks outer 4-byte length; synthetic payload starts directly at ASYN.
        let payload = if raw.len() >= 4 && u32_le(&raw[0..4]) == 0x0000_0001 || raw.get(0..4) == Some(b"\x00\x00\x00\x01") {
            &raw[4..]
        } else {
            &raw[..]
        };
        let sample = parse_audio_sample_packet(payload).expect("parse EAT");
        assert!(!sample.sample_data.is_empty(), "EAT must carry PCM bytes");
        assert_eq!(sample.format.sample_rate, 48_000);
        assert_eq!(sample.format.channels, 2);
        assert_eq!(sample.format.bits, 16);
        // PCM is 16-bit stereo: even byte count.
        assert_eq!(sample.sample_data.len() % 4, 0);
    }
}
