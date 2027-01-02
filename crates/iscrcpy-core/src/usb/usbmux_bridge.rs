//! Pure-Rust in-process USB-side `usbmux` (Interface `0xFF/0xFE`) + loopback `usbmuxd` plist server.
//!
//! When an iOS device enters the hidden QuickTime USB configuration (e.g. Config 5), Apple's
//! Windows `Apple Mobile Device Service` (`127.0.0.1:27015`) typically loses the device's `MI_01`
//! interface until normal Config 3 is restored.
//!
//! This bridge claims the device's `0xFF/0xFE` bulk interface via a second `libusb0` handle,
//! implements Apple's USB-TCP multiplexing protocol (v2 `0xFEEDFACE`/`0xFACEFACE` + TCP framing),
//! and exposes a standard `usbmuxd` plist TCP server on `127.0.0.1:<ephemeral_port>` so `idevice`
//! (`CoreDeviceProxy` -> `jktcp` -> `RSD` -> `UniversalHid` / `Pasteboard` / `Orientation`) keeps
//! working 100% over USB simultaneously with 60 FPS QuickTime video!

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use plist::Value as PlistValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::error::{IscrcpyError, Result};
use crate::usb::libusb0::{LibUsb0InterfaceHandle, normalize_serial, serials_equal};

const PROTO_VERSION: u32 = 0;
const PROTO_CONTROL: u32 = 1;
const PROTO_SETUP: u32 = 2;
const PROTO_TCP: u32 = 6;

const MUX_MAGIC_HOST: u32 = 0xFEED_FACE;
const MUX_MAGIC_DEV: u32 = 0xFACE_FACE;

const TH_FIN: u8 = 0x01;
const TH_SYN: u8 = 0x02;
const TH_RST: u8 = 0x04;
const TH_ACK: u8 = 0x10;

const USB_MTU: usize = 3 * 16384;
const USB_MRU: usize = 16384;
const DEV_MRU: usize = 65536;
const TCP_HDR_LEN: usize = 20;
const TX_WINDOW: u32 = 131_072;

const USBMUXD_VERSION_PLIST: u32 = 1;
const USBMUXD_MSG_PLIST: u32 = 8;
const RESULT_OK: i64 = 0;
const RESULT_BADCOMMAND: i64 = 1;
const RESULT_BADDEV: i64 = 2;
const RESULT_CONNREFUSED: i64 = 3;

// ============================================================================
// Wire packet builders / parsers (all big-endian per libimobiledevice/usbmuxd)
// ============================================================================

fn build_mux_packet(version: u32, proto: u32, payload: &[u8], tx_seq: u16, rx_seq: u16) -> Vec<u8> {
    if version >= 2 {
        let total = (16 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&proto.to_be_bytes());
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(&MUX_MAGIC_HOST.to_be_bytes());
        out.extend_from_slice(&tx_seq.to_be_bytes());
        out.extend_from_slice(&rx_seq.to_be_bytes());
        out.extend_from_slice(payload);
        out
    } else {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&proto.to_be_bytes());
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }
}

fn build_version_payload(major: u32, minor: u32) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0..4].copy_from_slice(&major.to_be_bytes());
    b[4..8].copy_from_slice(&minor.to_be_bytes());
    b
}

fn build_tcp(
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    win: u32,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(TCP_HDR_LEN + data.len());
    out.extend_from_slice(&sport.to_be_bytes());
    out.extend_from_slice(&dport.to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&ack.to_be_bytes());
    out.push(((TCP_HDR_LEN / 4) as u8) << 4);
    out.push(flags);
    out.extend_from_slice(&((win >> 8) as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // checksum
    out.extend_from_slice(&0u16.to_be_bytes()); // urgent ptr
    out.extend_from_slice(data);
    out
}

#[derive(Debug, Clone)]
struct TcpSegment {
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    win: u32,
    payload: Vec<u8>,
}

fn parse_tcp(data: &[u8]) -> Option<TcpSegment> {
    if data.len() < TCP_HDR_LEN {
        return None;
    }
    let sport = u16::from_be_bytes([data[0], data[1]]);
    let dport = u16::from_be_bytes([data[2], data[3]]);
    let seq = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let ack = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    let hdr_len = ((data[12] >> 4) as usize) * 4;
    let flags = data[13];
    let win = (u16::from_be_bytes([data[14], data[15]]) as u32) << 8;
    if hdr_len < TCP_HDR_LEN || hdr_len > data.len() {
        return None;
    }
    Some(TcpSegment {
        sport,
        dport,
        seq,
        ack,
        flags,
        win,
        payload: data[hdr_len..].to_vec(),
    })
}

// ============================================================================
// Stream packet reassembler with v2 `0xFACEFACE` resynchronization
// ============================================================================

struct PacketAssembler {
    buf: Vec<u8>,
    version: u32,
}

impl PacketAssembler {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(USB_MRU * 2),
            version: 0,
        }
    }

    fn header_valid(&self, off: usize) -> bool {
        let hdr_len = if self.version >= 2 { 16 } else { 8 };
        if self.buf.len().saturating_sub(off) < hdr_len {
            return false;
        }
        let proto = u32::from_be_bytes([
            self.buf[off],
            self.buf[off + 1],
            self.buf[off + 2],
            self.buf[off + 3],
        ]);
        let length = u32::from_be_bytes([
            self.buf[off + 4],
            self.buf[off + 5],
            self.buf[off + 6],
            self.buf[off + 7],
        ]) as usize;
        let min_len = hdr_len
            + match proto {
                PROTO_TCP => TCP_HDR_LEN,
                PROTO_VERSION => 12,
                _ => 0,
            };
        let proto_ok = matches!(
            proto,
            PROTO_VERSION | PROTO_CONTROL | PROTO_SETUP | PROTO_TCP
        );
        if !proto_ok || length < min_len || length > DEV_MRU {
            return false;
        }
        if self.version >= 2 {
            let magic = u32::from_be_bytes([
                self.buf[off + 8],
                self.buf[off + 9],
                self.buf[off + 10],
                self.buf[off + 11],
            ]);
            if magic != MUX_MAGIC_DEV && magic != MUX_MAGIC_HOST {
                return false;
            }
        }
        true
    }

    fn push_and_drain<F: FnMut(Vec<u8>)>(
        &mut self,
        chunk: &[u8],
        version_getter: &impl Fn() -> u32,
        mut on_pkt: F,
    ) {
        self.buf.extend_from_slice(chunk);
        loop {
            self.version = version_getter();
            let hdr_len = if self.version >= 2 { 16 } else { 8 };
            if self.buf.len() < hdr_len {
                break;
            }
            if !self.header_valid(0) {
                if self.version >= 2 {
                    let dev_m = MUX_MAGIC_DEV.to_be_bytes();
                    let host_m = MUX_MAGIC_HOST.to_be_bytes();
                    let mut found_cand = None;
                    for i in 9..=self.buf.len().saturating_sub(4) {
                        if self.buf[i..i + 4] == dev_m || self.buf[i..i + 4] == host_m {
                            let cand = i - 8;
                            if self.buf.len() - cand >= 16 && self.header_valid(cand) {
                                found_cand = Some(cand);
                                break;
                            }
                        }
                    }
                    if let Some(cand) = found_cand {
                        self.buf.drain(..cand);
                        continue;
                    } else {
                        let keep = self.buf.len().min(15);
                        let drop_n = self.buf.len() - keep;
                        self.buf.drain(..drop_n);
                        break;
                    }
                } else {
                    self.buf.clear();
                    break;
                }
            }
            let length =
                u32::from_be_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]) as usize;
            if self.buf.len() < length {
                break;
            }
            let pkt: Vec<u8> = self.buf.drain(..length).collect();
            on_pkt(pkt);
        }
    }
}

// ============================================================================
// TCP-over-USB connection state machine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Connecting,
    Connected,
    Dead,
}

struct ConnInner {
    state: ConnState,
    tx_seq: u32,
    tx_ack: u32,
    rx_ack: u32,
    rx_win: u32,
    tx_win: u32,
    inbox: VecDeque<u8>,
    pending_ooo: BTreeMap<u32, TcpSegment>,
    closed: bool,
    refused: bool,
}

struct MuxConnection {
    mux: Arc<MuxDevice>,
    sport: u16,
    dport: u16,
    inner: Mutex<ConnInner>,
    cv: Condvar,
}

impl MuxConnection {
    fn new(mux: Arc<MuxDevice>, sport: u16, dport: u16) -> Arc<Self> {
        Arc::new(Self {
            mux,
            sport,
            dport,
            inner: Mutex::new(ConnInner {
                state: ConnState::Connecting,
                tx_seq: 0,
                tx_ack: 0,
                rx_ack: 0,
                rx_win: 0,
                tx_win: TX_WINDOW,
                inbox: VecDeque::new(),
                pending_ooo: BTreeMap::new(),
                closed: false,
                refused: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn on_segment(self: &Arc<Self>, seg: TcpSegment) {
        let mut to_send: Vec<(u8, u32, u32, u32)> = Vec::new();
        let mut forget = false;
        let mut replay = Vec::new();

        {
            let mut st = self.inner.lock().unwrap();
            st.rx_ack = seg.ack;
            st.rx_win = seg.win;

            match st.state {
                ConnState::Connecting => {
                    if seg.flags == (TH_SYN | TH_ACK) {
                        st.tx_seq = st.tx_seq.wrapping_add(1);
                        st.tx_ack = seg.seq.wrapping_add(1);
                        st.state = ConnState::Connected;
                        to_send.push((TH_ACK, st.tx_seq, st.tx_ack, st.tx_win));
                    } else {
                        st.refused = (seg.flags & TH_RST) != 0;
                        st.state = ConnState::Dead;
                        st.closed = true;
                        forget = true;
                    }
                    self.cv.notify_all();
                }
                ConnState::Connected => {
                    let mut payload = seg.payload;
                    let fin_seq = seg.seq.wrapping_add(payload.len() as u32);

                    if (seg.flags & TH_RST) == 0
                        && (!payload.is_empty() || (seg.flags & TH_FIN) != 0)
                    {
                        let dist = seg.seq.wrapping_sub(st.tx_ack);
                        if dist > 0 && dist < 0x8000_0000 {
                            if dist <= TX_WINDOW && st.pending_ooo.len() < 64 {
                                st.pending_ooo
                                    .insert(seg.seq, TcpSegment { payload, ..seg });
                                to_send.push((TH_ACK, st.tx_seq, st.tx_ack, st.tx_win));
                                drop(st);
                                for (f, sq, ak, w) in to_send {
                                    let _ = self.mux.send_tcp_raw(
                                        self.sport,
                                        self.dport,
                                        sq,
                                        ak,
                                        f,
                                        w,
                                        &[],
                                    );
                                }
                                return;
                            } else {
                                st.state = ConnState::Dead;
                                st.closed = true;
                                st.inbox.clear();
                                st.pending_ooo.clear();
                                forget = true;
                                self.cv.notify_all();
                            }
                        } else if dist != 0 {
                            let overlap = st.tx_ack.wrapping_sub(seg.seq) as usize;
                            if overlap >= payload.len() {
                                payload.clear();
                            } else {
                                payload.drain(..overlap);
                            }
                        }
                    }

                    if !forget && !payload.is_empty() && (seg.flags & TH_RST) == 0 {
                        st.inbox.extend(&payload);
                        st.tx_ack = st.tx_ack.wrapping_add(payload.len() as u32);
                    }

                    if !forget && (seg.flags & TH_FIN) != 0 && fin_seq != st.tx_ack {
                        to_send.push((TH_ACK, st.tx_seq, st.tx_ack, st.tx_win));
                    } else if !forget && (seg.flags & (TH_RST | TH_FIN)) != 0 {
                        if (seg.flags & TH_FIN) != 0 {
                            st.tx_ack = st.tx_ack.wrapping_add(1);
                            to_send.push((TH_ACK, st.tx_seq, st.tx_ack, st.tx_win));
                        }
                        st.state = ConnState::Dead;
                        st.closed = true;
                        forget = true;
                        self.cv.notify_all();
                    } else if !forget {
                        if !payload.is_empty() {
                            to_send.push((TH_ACK, st.tx_seq, st.tx_ack, st.tx_win));
                        }
                        self.cv.notify_all();
                    }

                    if !forget && st.state == ConnState::Connected && !st.pending_ooo.is_empty() {
                        let ready_keys: Vec<u32> = st
                            .pending_ooo
                            .keys()
                            .copied()
                            .filter(|&sq| {
                                let d = sq.wrapping_sub(st.tx_ack);
                                d == 0 || d >= 0x8000_0000
                            })
                            .collect();
                        for k in ready_keys {
                            if let Some(p) = st.pending_ooo.remove(&k) {
                                replay.push(p);
                            }
                        }
                    }
                }
                ConnState::Dead => {}
            }
        }

        for (flags, sq, ak, win) in to_send {
            let _ = self
                .mux
                .send_tcp_raw(self.sport, self.dport, sq, ak, flags, win, &[]);
        }
        if forget {
            self.mux.forget(self.sport);
        }
        for p in replay {
            self.on_segment(p);
        }
    }

    fn wait_connected(&self, timeout: Duration) -> std::result::Result<(), bool> {
        let deadline = Instant::now() + timeout;
        let mut st = self.inner.lock().unwrap();
        while st.state == ConnState::Connecting {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(false);
            }
            let (s, _) = self.cv.wait_timeout(st, rem).unwrap();
            st = s;
        }
        if st.state == ConnState::Connected {
            Ok(())
        } else {
            Err(st.refused)
        }
    }

    fn send(&self, data: &[u8]) -> Result<()> {
        let max_payload = USB_MTU - 16 - TCP_HDR_LEN;
        let mut off = 0usize;
        while off < data.len() {
            let (chunk, sq, ak, win) = {
                let mut st = self.inner.lock().unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if st.closed {
                        return Err(IscrcpyError::Device(crate::t!("usbmux 连接已关闭")));
                    }
                    let inflight = st.tx_seq.wrapping_sub(st.rx_ack);
                    let avail = st.rx_win.saturating_sub(inflight) as usize;
                    if avail > 0 {
                        let n = avail.min(max_payload).min(data.len() - off);
                        let sq = st.tx_seq;
                        let ak = st.tx_ack;
                        let win = st.tx_win;
                        st.tx_seq = st.tx_seq.wrapping_add(n as u32);
                        break (data[off..off + n].to_vec(), sq, ak, win);
                    }
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return Err(IscrcpyError::Device(crate::t!("usbmux 发送窗口超时")));
                    }
                    let (s, _) = self.cv.wait_timeout(st, rem).unwrap();
                    st = s;
                }
            };
            self.mux
                .send_tcp_raw(self.sport, self.dport, sq, ak, TH_ACK, win, &chunk)?;
            off += chunk.len();
        }
        Ok(())
    }

    fn recv(&self, max_bytes: usize, timeout: Duration) -> (Vec<u8>, bool) {
        let mut st = self.inner.lock().unwrap();
        if st.inbox.is_empty() && !st.closed {
            let (s, _) = self.cv.wait_timeout(st, timeout).unwrap();
            st = s;
        }
        if st.inbox.is_empty() {
            return (Vec::new(), st.closed);
        }
        let n = st.inbox.len().min(max_bytes);
        let out: Vec<u8> = st.inbox.drain(..n).collect();
        (out, false)
    }

    fn close(&self) {
        let send_rst = {
            let mut st = self.inner.lock().unwrap();
            if st.closed {
                None
            } else {
                st.closed = true;
                let was_conn = st.state == ConnState::Connected;
                st.state = ConnState::Dead;
                st.pending_ooo.clear();
                self.cv.notify_all();
                if was_conn {
                    Some((st.tx_seq, st.tx_ack, st.tx_win))
                } else {
                    None
                }
            }
        };
        if let Some((sq, ak, win)) = send_rst {
            let _ = self
                .mux
                .send_tcp_raw(self.sport, self.dport, sq, ak, TH_RST, win, &[]);
        }
        self.mux.forget(self.sport);
    }

    fn abort(&self) {
        {
            let mut st = self.inner.lock().unwrap();
            st.closed = true;
            st.state = ConnState::Dead;
            st.inbox.clear();
            st.pending_ooo.clear();
            self.cv.notify_all();
        }
        self.mux.forget(self.sport);
    }
}

// ============================================================================
// Device-level USB USBMux state machine
// ============================================================================

struct MuxTxState {
    version: u32,
    tx_seq: u16,
    rx_seq: u16,
    next_sport: u16,
    failed: Option<String>,
}

struct MuxDevice {
    usb: Arc<LibUsb0InterfaceHandle>,
    wmax_out: usize,
    write_lock: Mutex<()>,
    tx: Mutex<MuxTxState>,
    conns: Mutex<HashMap<u16, Arc<MuxConnection>>>,
    ready: Mutex<bool>,
    ready_cv: Condvar,
}

impl MuxDevice {
    fn new(usb: Arc<LibUsb0InterfaceHandle>) -> Arc<Self> {
        let wmax = usb.endpoints.bulk_out_packet_size.max(512) as usize;
        Arc::new(Self {
            usb,
            wmax_out: wmax,
            write_lock: Mutex::new(()),
            tx: Mutex::new(MuxTxState {
                version: 0,
                tx_seq: 0,
                rx_seq: 0,
                next_sport: 1,
                failed: None,
            }),
            conns: Mutex::new(HashMap::new()),
            ready: Mutex::new(false),
            ready_cv: Condvar::new(),
        })
    }

    fn version(&self) -> u32 {
        self.tx.lock().unwrap().version
    }

    fn send_packet(&self, proto: u32, payload: &[u8]) -> Result<()> {
        // Serialize complete USB mux frames: concurrent bulk writes on the same 0xFE handle
        // (several TCP connections / RSD services) would otherwise corrupt the mux stream.
        let _write_guard = self.write_lock.lock().unwrap();
        let pkt = {
            let mut tx = self.tx.lock().unwrap();
            if let Some(reason) = &tx.failed {
                return Err(IscrcpyError::Device(crate::t!("usbmux 通道已失效: {}", reason)));
            }
            if tx.version >= 2 {
                if proto == PROTO_SETUP {
                    tx.tx_seq = 0;
                    tx.rx_seq = 0xFFFF;
                }
                let p = build_mux_packet(2, proto, payload, tx.tx_seq, tx.rx_seq);
                tx.tx_seq = tx.tx_seq.wrapping_add(1);
                p
            } else {
                build_mux_packet(1, proto, payload, 0, 0)
            }
        };
        if pkt.len() > USB_MTU {
            return Err(IscrcpyError::Device(crate::t!("usbmux 包超过 USB_MTU")));
        }
        self.usb.bulk_write(&pkt, 2000)?;
        if pkt.len() % self.wmax_out == 0 {
            let _ = self.usb.bulk_write(&[], 1000); // ZLP
        }
        Ok(())
    }

    fn send_tcp_raw(
        &self,
        sport: u16,
        dport: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        win: u32,
        data: &[u8],
    ) -> Result<()> {
        let tcp = build_tcp(sport, dport, seq, ack, flags, win, data);
        self.send_packet(PROTO_TCP, &tcp)
    }

    fn start_handshake(&self) -> Result<()> {
        let payload = build_version_payload(2, 0);
        self.send_packet(PROTO_VERSION, &payload)
    }

    fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut r = self.ready.lock().unwrap();
        while !*r {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(IscrcpyError::Device(crate::t!("USB USBMux VERSION 握手超时")));
            }
            let (g, _) = self.ready_cv.wait_timeout(r, rem).unwrap();
            r = g;
        }
        if let Some(reason) = self.tx.lock().unwrap().failed.clone() {
            return Err(IscrcpyError::Device(reason));
        }
        Ok(())
    }

    fn handle_packet(&self, pkt: &[u8]) {
        if pkt.len() < 8 {
            return;
        }
        let proto = u32::from_be_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]);
        let ver = self.version();
        let body = if ver >= 2 {
            if pkt.len() < 16 {
                return;
            }
            let rx = u16::from_be_bytes([pkt[14], pkt[15]]);
            self.tx.lock().unwrap().rx_seq = rx;
            &pkt[16..]
        } else {
            &pkt[8..]
        };

        match proto {
            PROTO_VERSION => {
                if body.len() < 12 {
                    return;
                }
                let major = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                let minor = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                if major != 1 && major != 2 {
                    self.abort_all(crate::t!("不支持的 usbmux 协议版本 {}.{}", major, minor));
                    return;
                }
                log::info!(
                    "{}",
                    crate::t!("USB USBMux 设备握手成功: v{}.{}", major, minor)
                );
                self.tx.lock().unwrap().version = major;
                if major >= 2 {
                    let _ = self.send_packet(PROTO_SETUP, &[0x07]);
                }
                *self.ready.lock().unwrap() = true;
                self.ready_cv.notify_all();
            }
            PROTO_CONTROL => {}
            PROTO_TCP => {
                let Some(seg) = parse_tcp(body) else {
                    return;
                };
                let conn = self.conns.lock().unwrap().get(&seg.dport).cloned();
                match conn {
                    Some(c) if c.sport == seg.dport && c.dport == seg.sport => {
                        c.on_segment(seg);
                    }
                    _ => {
                        if (seg.flags & TH_RST) == 0 {
                            let _ =
                                self.send_tcp_raw(seg.dport, seg.sport, 0, seg.seq, TH_RST, 0, &[]);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn connect(
        self: &Arc<Self>,
        dport: u16,
        timeout: Duration,
    ) -> std::result::Result<Arc<MuxConnection>, i64> {
        let sport = {
            let mut tx = self.tx.lock().unwrap();
            if tx.failed.is_some() {
                return Err(RESULT_BADDEV);
            }
            let conns = self.conns.lock().unwrap();
            let mut cand = tx.next_sport;
            for _ in 0..65535 {
                if cand != 0 && !conns.contains_key(&cand) {
                    break;
                }
                cand = cand.wrapping_add(1);
            }
            tx.next_sport = cand.wrapping_add(1);
            cand
        };
        let conn = MuxConnection::new(Arc::clone(self), sport, dport);
        self.conns.lock().unwrap().insert(sport, Arc::clone(&conn));

        if self
            .send_tcp_raw(sport, dport, 0, 0, TH_SYN, TX_WINDOW, &[])
            .is_err()
        {
            conn.close();
            return Err(RESULT_BADDEV);
        }
        match conn.wait_connected(timeout) {
            Ok(()) => Ok(conn),
            Err(refused) => {
                conn.close();
                Err(if refused {
                    RESULT_CONNREFUSED
                } else {
                    RESULT_BADDEV
                })
            }
        }
    }

    fn forget(&self, sport: u16) {
        self.conns.lock().unwrap().remove(&sport);
    }

    fn close_all(&self) {
        let list: Vec<Arc<MuxConnection>> = self.conns.lock().unwrap().values().cloned().collect();
        for c in list {
            c.close();
        }
    }

    fn abort_all(&self, reason: String) {
        self.tx.lock().unwrap().failed = Some(reason);
        *self.ready.lock().unwrap() = true;
        self.ready_cv.notify_all();
        let list: Vec<Arc<MuxConnection>> = self.conns.lock().unwrap().values().cloned().collect();
        for c in list {
            c.abort();
        }
    }
}

// ============================================================================
// Loopback `usbmuxd` plist server (for `idevice::UsbmuxdAddr::TcpSocket`)
// ============================================================================

fn pair_record_dir() -> PathBuf {
    let base = std::env::var("ALLUSERSPROFILE").unwrap_or_else(|_| r"C:\ProgramData".into());
    Path::new(&base).join("Apple").join("Lockdown")
}

fn read_system_buid() -> String {
    let p = pair_record_dir().join("SystemConfiguration.plist");
    if let Ok(val) = PlistValue::from_file(&p) {
        if let Some(buid) = val
            .as_dictionary()
            .and_then(|d| d.get("SystemBUID"))
            .and_then(|v| v.as_string())
        {
            return buid.to_string();
        }
    }
    "30142955-444094379208051516".into()
}

fn format_dashed_udid(serial: &str) -> String {
    let norm = normalize_serial(serial).to_ascii_uppercase();
    if norm.len() == 24 {
        format!("{}-{}", &norm[..8], &norm[8..])
    } else {
        norm
    }
}

fn load_pair_record_bytes(serial: &str, requested_id: &str) -> Option<Vec<u8>> {
    if !serials_equal(serial, requested_id) {
        return None;
    }
    let dir = pair_record_dir();
    let compact = normalize_serial(requested_id);
    let compact_up = compact.to_ascii_uppercase();
    let dashed = format_dashed_udid(requested_id);
    let candidates = [
        requested_id.to_string(),
        serial.to_string(),
        dashed.clone(),
        dashed.to_ascii_lowercase(),
        compact_up,
        compact,
    ];
    for name in candidates {
        let p = dir.join(format!("{name}.plist"));
        if p.is_file() {
            if let Ok(bytes) = std::fs::read(&p) {
                return Some(bytes);
            }
        }
    }
    None
}

async fn read_usbmuxd_msg(stream: &mut TcpStream) -> std::io::Result<(u32, plist::Dictionary)> {
    let mut hdr = [0u8; 16];
    stream.read_exact(&mut hdr).await?;
    let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
    let msg = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let tag = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    if len < 16 || len > 1024 * 1024 || msg != USBMUXD_MSG_PLIST {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid usbmuxd plist frame",
        ));
    }
    let mut body = vec![0u8; len - 16];
    stream.read_exact(&mut body).await?;
    let val = PlistValue::from_reader_xml(body.as_slice())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let dict = val
        .into_dictionary()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not plist dict"))?;
    Ok((tag, dict))
}

fn encode_usbmuxd_frame(tag: u32, dict: plist::Dictionary) -> Vec<u8> {
    let mut body = Vec::new();
    let _ = PlistValue::Dictionary(dict).to_writer_xml(&mut body);
    let total = (16 + body.len()) as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&USBMUXD_VERSION_PLIST.to_le_bytes());
    out.extend_from_slice(&USBMUXD_MSG_PLIST.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn device_entry_dict(device_id: i64, product_id: i64, udid: &str) -> plist::Dictionary {
    let mut props = plist::Dictionary::new();
    props.insert(
        "ConnectionSpeed".into(),
        PlistValue::Integer(480_000_000.into()),
    );
    props.insert("ConnectionType".into(), PlistValue::String("USB".into()));
    props.insert("DeviceID".into(), PlistValue::Integer(device_id.into()));
    props.insert("LocationID".into(), PlistValue::Integer(0.into()));
    props.insert("ProductID".into(), PlistValue::Integer(product_id.into()));
    props.insert("SerialNumber".into(), PlistValue::String(udid.into()));
    props.insert(
        "USBSerialNumber".into(),
        PlistValue::String(udid.replace('-', "")),
    );

    let mut entry = plist::Dictionary::new();
    entry.insert("DeviceID".into(), PlistValue::Integer(device_id.into()));
    entry.insert("MessageType".into(), PlistValue::String("Attached".into()));
    entry.insert("Properties".into(), PlistValue::Dictionary(props));
    entry
}

fn result_dict(code: i64) -> plist::Dictionary {
    let mut d = plist::Dictionary::new();
    d.insert("MessageType".into(), PlistValue::String("Result".into()));
    d.insert("Number".into(), PlistValue::Integer(code.into()));
    d
}

/// Active in-process USB USBMux bridge + loopback `usbmuxd` server.
/// Dropping or calling [`LocalUsbMuxBridge::stop`] cleanly terminates the USB reader thread and
/// releases the `0xFE` interface BEFORE QuickTime restores the normal USB configuration.
pub struct LocalUsbMuxBridge {
    pub addr: SocketAddr,
    mux: Arc<MuxDevice>,
    stop_flag: Arc<AtomicBool>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
    server_stop_tx: watch::Sender<bool>,
    server_task: Option<tokio::task::JoinHandle<()>>,
}

impl LocalUsbMuxBridge {
    /// Open the coexistent USBMux (`0xFF/0xFE`) interface on an already-activated QuickTime USB
    /// device, complete the USB USBMux v2 handshake, and bind a local loopback `usbmuxd` server.
    pub async fn start(udid: &str, active_qt_cfg: u8, product_id: u16) -> Result<Self> {
        let target = udid.to_string();
        let usb_handle = tokio::task::spawn_blocking(move || {
            LibUsb0InterfaceHandle::open_usbmux_coexistent(&target, active_qt_cfg)
        })
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("打开 USBMux 共存线程失败: {}", e)))??;

        let usb = Arc::new(usb_handle);
        let mux = MuxDevice::new(Arc::clone(&usb));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let mux_r = Arc::clone(&mux);
        let usb_r = Arc::clone(&usb);
        let stop_r = Arc::clone(&stop_flag);
        let reader_thread = std::thread::Builder::new()
            .name("iscrcpy-usbmux-usb".into())
            .spawn(move || {
                let mut asm = PacketAssembler::new();
                let mut buf = vec![0u8; USB_MRU];
                while !stop_r.load(Ordering::Relaxed) {
                    match usb_r.bulk_read(&mut buf, 1000) {
                        Ok(0) => continue,
                        Ok(n) => {
                            let ver_fn = || mux_r.version();
                            asm.push_and_drain(&buf[..n], &ver_fn, |pkt| {
                                mux_r.handle_packet(&pkt);
                            });
                        }
                        Err(e) => {
                            if !stop_r.load(Ordering::Relaxed) {
                                log::warn!("{}", crate::t!("USB USBMux 读线程退出: {}", e));
                                mux_r.abort_all(e.to_string());
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| IscrcpyError::Device(crate::t!("创建 USBMux 读线程失败: {}", e)))?;

        // Kick off VERSION(2, 0) handshake and wait up to 5s
        let mux_hs = Arc::clone(&mux);
        let hs_res = tokio::task::spawn_blocking(move || {
            mux_hs.start_handshake()?;
            mux_hs.wait_ready(Duration::from_secs(5))
        })
        .await
        .map_err(|e| IscrcpyError::Device(crate::t!("USBMux 握手任务异常: {}", e)))?;

        if let Err(e) = hs_res {
            stop_flag.store(true, Ordering::SeqCst);
            mux.close_all();
            let _ = reader_thread.join();
            return Err(e);
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| IscrcpyError::Device(crate::t!("绑定本地 usbmuxd 端口失败: {}", e)))?;
        let addr = listener.local_addr()?;
        let (server_stop_tx, mut server_stop_rx) = watch::channel(false);

        let canonical_udid = format_dashed_udid(udid);
        let buid = read_system_buid();
        let mux_srv = Arc::clone(&mux);
        let pid_i64 = product_id as i64;

        let server_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = server_stop_rx.changed() => break,
                    accept = listener.accept() => {
                        let Ok((stream, _peer)) = accept else { break };
                        let _ = stream.set_nodelay(true);
                        let mux_c = Arc::clone(&mux_srv);
                        let udid_c = canonical_udid.clone();
                        let buid_c = buid.clone();
                        let stop_c = server_stop_rx.clone();
                        tokio::spawn(async move {
                            handle_usbmuxd_client(stream, mux_c, udid_c, buid_c, pid_i64, stop_c).await;
                        });
                    }
                }
            }
        });

        log::info!(
            "{}",
            crate::t!(
                "纯 Rust 本地 USBMux 共存服务已启动于 {} (UDID={})",
                addr,
                format_dashed_udid(udid)
            )
        );

        Ok(Self {
            addr,
            mux,
            stop_flag,
            reader_thread: Some(reader_thread),
            server_stop_tx,
            server_task: Some(server_task),
        })
    }

    pub async fn stop(mut self) {
        let _ = self.server_stop_tx.send(true);
        if let Some(t) = self.server_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), t).await;
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        self.mux.close_all();
        if let Some(th) = self.reader_thread.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = th.join();
            })
            .await;
        }
        // Dropping `self.mux` drops `Arc<LibUsb0InterfaceHandle>` and closes the 0xFE handle cleanly.
    }
}

impl Drop for LocalUsbMuxBridge {
    fn drop(&mut self) {
        let _ = self.server_stop_tx.send(true);
        self.stop_flag.store(true, Ordering::SeqCst);
        self.mux.close_all();
        if let Some(th) = self.reader_thread.take() {
            let _ = th.join();
        }
    }
}

async fn handle_usbmuxd_client(
    mut stream: TcpStream,
    mux: Arc<MuxDevice>,
    udid: String,
    buid: String,
    product_id: i64,
    mut stop_rx: watch::Receiver<bool>,
) {
    const DEV_ID: i64 = 1;
    loop {
        let msg = tokio::select! {
            _ = stop_rx.changed() => return,
            res = read_usbmuxd_msg(&mut stream) => match res {
                Ok(m) => m,
                Err(_) => return,
            }
        };
        let (tag, req) = msg;
        let mt = req
            .get("MessageType")
            .and_then(|v| v.as_string())
            .unwrap_or("");

        match mt {
            "ReadBUID" => {
                let mut d = plist::Dictionary::new();
                d.insert("BUID".into(), PlistValue::String(buid.clone()));
                if stream
                    .write_all(&encode_usbmuxd_frame(tag, d))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            "ListDevices" => {
                let mut d = plist::Dictionary::new();
                d.insert(
                    "DeviceList".into(),
                    PlistValue::Array(vec![PlistValue::Dictionary(device_entry_dict(
                        DEV_ID, product_id, &udid,
                    ))]),
                );
                if stream
                    .write_all(&encode_usbmuxd_frame(tag, d))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            "Listen" => {
                if stream
                    .write_all(&encode_usbmuxd_frame(tag, result_dict(RESULT_OK)))
                    .await
                    .is_err()
                {
                    return;
                }
                if stream
                    .write_all(&encode_usbmuxd_frame(
                        0,
                        device_entry_dict(DEV_ID, product_id, &udid),
                    ))
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = stop_rx.changed().await;
                return;
            }
            "ReadPairRecord" => {
                let req_id = req
                    .get("PairRecordID")
                    .and_then(|v| v.as_string())
                    .unwrap_or("");
                let frame = match load_pair_record_bytes(&udid, req_id) {
                    Some(bytes) => {
                        let mut d = plist::Dictionary::new();
                        d.insert("PairRecordData".into(), PlistValue::Data(bytes));
                        encode_usbmuxd_frame(tag, d)
                    }
                    None => encode_usbmuxd_frame(tag, result_dict(RESULT_BADDEV)),
                };
                if stream.write_all(&frame).await.is_err() {
                    return;
                }
            }
            "SavePairRecord" | "DeletePairRecord" => {
                let _ = stream
                    .write_all(&encode_usbmuxd_frame(tag, result_dict(RESULT_OK)))
                    .await;
            }
            "Connect" => {
                let dev_id = req
                    .get("DeviceID")
                    .and_then(|v| v.as_signed_integer())
                    .unwrap_or(-1);
                let port_raw = req
                    .get("PortNumber")
                    .and_then(|v| v.as_unsigned_integer())
                    .unwrap_or(0) as u16;
                // usbmuxd clients send PortNumber in network byte order (htons)
                let dport = port_raw.swap_bytes();
                if dev_id != DEV_ID {
                    let _ = stream
                        .write_all(&encode_usbmuxd_frame(tag, result_dict(RESULT_BADDEV)))
                        .await;
                    return;
                }
                let mux_c = Arc::clone(&mux);
                let conn_res = tokio::task::spawn_blocking(move || {
                    mux_c.connect(dport, Duration::from_secs(10))
                })
                .await;

                let conn = match conn_res {
                    Ok(Ok(c)) => c,
                    Ok(Err(code)) => {
                        let _ = stream
                            .write_all(&encode_usbmuxd_frame(tag, result_dict(code)))
                            .await;
                        return;
                    }
                    Err(_) => {
                        let _ = stream
                            .write_all(&encode_usbmuxd_frame(tag, result_dict(RESULT_BADDEV)))
                            .await;
                        return;
                    }
                };

                if stream
                    .write_all(&encode_usbmuxd_frame(tag, result_dict(RESULT_OK)))
                    .await
                    .is_err()
                {
                    conn.close();
                    return;
                }

                bridge_socket_and_mux(stream, conn, stop_rx).await;
                return;
            }
            _ => {
                let _ = stream
                    .write_all(&encode_usbmuxd_frame(tag, result_dict(RESULT_BADCOMMAND)))
                    .await;
            }
        }
    }
}

async fn bridge_socket_and_mux(
    stream: TcpStream,
    conn: Arc<MuxConnection>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let (mut rd, mut wr) = stream.into_split();
    let closed = Arc::new(AtomicBool::new(false));

    let conn_tx = Arc::clone(&conn);
    let closed_tx = Arc::clone(&closed);
    let t_sock_to_usb = tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let data = buf[..n].to_vec();
                    let c = Arc::clone(&conn_tx);
                    let res = tokio::task::spawn_blocking(move || c.send(&data)).await;
                    if !matches!(res, Ok(Ok(()))) {
                        break;
                    }
                }
            }
        }
        closed_tx.store(true, Ordering::SeqCst);
        conn_tx.close();
    });

    let conn_rx = Arc::clone(&conn);
    let closed_rx = Arc::clone(&closed);
    let t_usb_to_sock = tokio::spawn(async move {
        while !closed_rx.load(Ordering::Relaxed) {
            let c = Arc::clone(&conn_rx);
            let res =
                tokio::task::spawn_blocking(move || c.recv(65536, Duration::from_millis(250)))
                    .await;
            let Ok((data, is_closed)) = res else { break };
            if !data.is_empty() {
                if wr.write_all(&data).await.is_err() {
                    break;
                }
            } else if is_closed {
                break;
            }
        }
        closed_rx.store(true, Ordering::SeqCst);
        let _ = wr.shutdown().await;
    });

    tokio::select! {
        _ = stop_rx.changed() => {
            closed.store(true, Ordering::SeqCst);
            conn.close();
        }
        _ = t_sock_to_usb => {}
        _ = t_usb_to_sock => {}
    }
    closed.store(true, Ordering::SeqCst);
    conn.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_assembler_handles_fragmented_v2_and_resync() {
        let mut asm = PacketAssembler::new();
        let ver_pkt = build_mux_packet(1, PROTO_VERSION, &build_version_payload(2, 0), 0, 0);
        let mut got = Vec::new();
        // Feed byte-by-byte
        for b in &ver_pkt {
            asm.push_and_drain(&[*b], &|| 0, |p| got.push(p));
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], ver_pkt);

        // Now v2 with garbage prefix + valid TCP SYN packet
        let tcp = build_tcp(1, 62078, 0, 0, TH_SYN, TX_WINDOW, b"");
        let mut pkt2 = build_mux_packet(2, PROTO_TCP, &tcp, 0, 0xFFFF);
        // Device->Host uses 0xFACEFACE
        pkt2[8..12].copy_from_slice(&MUX_MAGIC_DEV.to_be_bytes());

        let mut noisy = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22];
        noisy.extend_from_slice(&pkt2);

        got.clear();
        asm.push_and_drain(&noisy, &|| 2, |p| got.push(p));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], pkt2);
    }
}
