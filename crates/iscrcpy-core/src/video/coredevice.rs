//! Native iOS 27.0+ CoreDevice `DisplayService` backend: pure-USB HEVC hardware stream over
//! the userspace IPv6 UDP tunnel (zero iOS app, zero Wi-Fi, zero driver changes).

use std::sync::Arc;
use std::time::{Duration, Instant};

use idevice::services::core_device::display_stream::{
    CallInfoBlob, DisplayServiceClient, HevcDepacketizer, RtpPacket, build_frame_ack,
    build_keyframe_request, build_liveness, build_rctl, build_screen_audio_offer,
    build_screen_video_offer, build_start_audio_parameters, build_start_video_parameters, is_rtcp,
};
use idevice::RsdService;
use tokio::sync::watch;

use crate::decoder::VideoDecoder;
use crate::device::UsbRsdTunnel;
use crate::error::{IscrcpyError, Result};
use crate::video::{FrameMailbox, VideoCodec};

/// Probe whether this device's CoreDevice `displayservice` supports remote media streaming
/// (available natively on iOS 27.0+; iOS 26.x returns `supportedFeatures = 0`).
pub async fn probe_supported(tunnel: &mut UsbRsdTunnel) -> bool {
    if !tunnel.has_service("com.apple.coredevice.displayservice") {
        return false;
    }
    let Ok(mut client) =
        DisplayServiceClient::connect_rsd(&mut tunnel.adapter, &mut tunnel.handshake).await
    else {
        return false;
    };
    let Ok(info) = client.get_media_support_info().await else {
        return false;
    };
    info.as_dictionary()
        .and_then(|d| d.get("supportedFeatures"))
        .and_then(|v| v.as_unsigned_integer())
        .unwrap_or(0)
        > 0
}

/// Start the pure-USB CoreDevice HEVC display stream on iOS 27.0+ and decode frames into `mailbox`.
pub async fn run_coredevice_display_stream(
    mut tunnel: UsbRsdTunnel,
    mailbox: Arc<FrameMailbox>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<()> {
    let svc_port = tunnel
        .handshake
        .services
        .get("com.apple.coredevice.displayservice")
        .ok_or_else(|| IscrcpyError::Video(crate::t!("设备未暴露 displayservice")))?
        .port;
    let stream = tunnel
        .adapter
        .connect(svc_port)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("连接 displayservice 端口失败: {}", e)))?;
    let core_client = idevice::services::core_device::CoreDeviceServiceClient::new(stream).await?;
    let mut display = DisplayServiceClient::new(core_client);

    let audio_udp = tunnel
        .adapter
        .bind_udp(0)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("绑定用户态音频 UDP 端口失败: {}", e)))?;
    let video_udp = tunnel
        .adapter
        .bind_udp(0)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("绑定用户态视频 UDP 端口失败: {}", e)))?;

    let client_ip = tunnel.tunnel_info.client_address.clone();
    let server_ip = tunnel.tunnel_info.server_address.clone();
    let audio_port = audio_udp.local_port();
    let video_port = video_udp.local_port();

    let session_uuid = uuid::Uuid::new_v4();
    let call_info = CallInfoBlob {
        call_id: 1,
        client_version: 2,
        device_type: "Mac".into(),
        framework_version: "27.0".into(),
        os_version: "27.0".into(),
        device_name: Some("iScrcpy".into()),
        audio_device_uid: None,
    };

    let our_ssrc: u32 = 0x5343_5250;
    let audio_offer = build_screen_audio_offer(
        &uuid::Uuid::new_v4().to_string().to_uppercase(),
        &call_info,
    )?;
    let audio_params = build_start_audio_parameters(
        &client_ip,
        audio_port,
        &server_ip,
        0,
        audio_offer,
        0,
        session_uuid,
    );
    display
        .start_media_stream(audio_params)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("启动 CoreDevice 音频协商失败: {}", e)))?;

    let video_offer = build_screen_video_offer(
        &uuid::Uuid::new_v4().to_string().to_uppercase(),
        &call_info,
        our_ssrc,
    )?;
    let video_params = build_start_video_parameters(
        &client_ip,
        video_port,
        &server_ip,
        0,
        video_offer,
        0,
        1,
        session_uuid,
    );
    let resp = display
        .start_media_stream(video_params)
        .await
        .map_err(|e| IscrcpyError::Video(crate::t!("启动 CoreDevice HEVC 视频流失败: {}", e)))?;

    let mut remote_port = resp
        .as_dictionary()
        .and_then(|d| {
            d.iter()
                .find(|(k, _)| k.to_lowercase().contains("port"))
                .and_then(|(_, v)| v.as_unsigned_integer())
        })
        .map(|p| p as u16);

    mailbox.set_backend_name("CoreDevice DisplayStream (USB HEVC)");
    log::info!(
        "{}",
        crate::t!(
            "CoreDevice DisplayStream 已就绪 (UDP local={}, remote={})",
            video_port,
            format!("{remote_port:?}")
        )
    );

    let mut decoder = VideoDecoder::new(VideoCodec::Hevc)?;
    let mut depack = HevcDepacketizer::new();
    let start = Instant::now();
    let mut last_ts: Option<u32> = None;
    let mut frame_count: u64 = 0;
    let mut remote_ssrc: u32 = 0;
    let mut base_seq: Option<u16> = None;
    let mut highest_seq: u16 = 0;
    let mut fir_seq: u8 = 1;
    let mut last_rctl = Instant::now();
    let mut last_live = Instant::now();

    loop {
        if *stop_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            recv_res = tokio::time::timeout(Duration::from_millis(40), video_udp.recv()) => {
                if let Ok(Ok(dg)) = recv_res {
                    if remote_port.is_none() {
                        remote_port = Some(dg.source_port);
                    }
                    if is_rtcp(&dg.data) {
                        continue;
                    }
                    if let Some(pkt) = RtpPacket::parse(&dg.data) {
                        remote_ssrc = pkt.ssrc;
                        if base_seq.is_none() {
                            base_seq = Some(pkt.sequence_number);
                        }
                        highest_seq = pkt.sequence_number;
                        let new_frame = last_ts != Some(pkt.timestamp);
                        if new_frame {
                            frame_count += 1;
                            last_ts = Some(pkt.timestamp);
                            if let Some(rp) = remote_port {
                                let ack = build_frame_ack(our_ssrc, pkt.timestamp);
                                let _ = video_udp.send_to(rp, ack).await;
                            }
                        }
                        depack.push(pkt.sequence_number, pkt.timestamp, pkt.payload);
                        let annexb = depack.take_output();
                        if !annexb.is_empty() {
                            mailbox.record_encoded(&annexb);
                            let pts_us = start.elapsed().as_micros() as u64;
                            if let Ok(frames) = decoder.decode(&annexb, pts_us) {
                                for f in frames {
                                    mailbox.publish(f);
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(rp) = remote_port {
            if last_rctl.elapsed() >= Duration::from_millis(50) {
                let clock_ms = (start.elapsed().as_millis() & 0xffff) as u16;
                let rel_seq = highest_seq.wrapping_sub(base_seq.unwrap_or(0));
                let rctl = build_rctl(our_ssrc, clock_ms, (frame_count & 0xffff) as u16, rel_seq);
                let _ = video_udp.send_to(rp, rctl).await;
                last_rctl = Instant::now();
            }
            if last_live.elapsed() >= Duration::from_millis(500) {
                let pkt = if !depack.has_parameter_sets() && remote_ssrc != 0 {
                    fir_seq = fir_seq.wrapping_add(1);
                    build_keyframe_request(our_ssrc, "iscrcpy", remote_ssrc, &[], fir_seq)
                } else {
                    build_liveness(our_ssrc, "iscrcpy", &[])
                };
                let _ = video_udp.send_to(rp, pkt).await;
                last_live = Instant::now();
            }
        }
    }

    let _ = display.stop_media_stream().await;
    Ok(())
}
