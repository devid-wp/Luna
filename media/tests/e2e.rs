//! Наскрізна перевірка без браузера: «учень» — справжній WebRTC-клієнт (webrtc-rs),
//! що отримує RTP від `MediaHub` через локальний UDP, розпаковує H.264 і декодує його.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use luna_capture_api::{
    AudioChunk, FrameData, PixelFormat, Timestamp, TimestampQuality, VideoFrame,
};
use luna_core::{MediaError, MediaGateway, ParticipantId, Session, ShareState};
use luna_media::{Broadcast, MediaHub, MediaSink, Settings};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use tokio::sync::{Mutex, mpsc};
use webrtc::api::APIBuilder;
use webrtc::api::media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtp::codecs::h264::H264Packet;
use webrtc::rtp::packetizer::Depacketizer;
use webrtc::rtp_transceiver::RTCRtpTransceiverInit;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;

fn ts() -> Timestamp {
    Timestamp {
        pts_ns: 0,
        quality: TimestampQuality::Arrival,
    }
}

fn frame(w: u32, h: u32, rgb: (u8, u8, u8)) -> VideoFrame {
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..w * h {
        data.extend_from_slice(&[rgb.2, rgb.1, rgb.0, 255]);
    }
    VideoFrame {
        pts: ts(),
        seq: 0,
        width: w,
        height: h,
        stride: w * 4,
        format: PixelFormat::Bgra,
        data: FrameData::Cpu(data),
    }
}

fn tone(seq: u64) -> AudioChunk {
    let frames = 480u32; // 10 мс
    let mut samples = Vec::new();
    for i in 0..frames {
        let t = (seq * frames as u64 + i as u64) as f32 / 48_000.0;
        let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.4;
        samples.extend_from_slice(&[v, v]);
    }
    AudioChunk {
        pts: ts(),
        seq,
        sample_rate: 48_000,
        channels: 2,
        frames,
        samples,
        discontinuity: false,
    }
}

/// Колір центру кадру (R, G, B) і розмір (ширина, висота).
type Decoded = (u8, u8, u8, usize, usize);

#[derive(Default)]
struct Received {
    video_rtp: AtomicUsize,
    audio_rtp: AtomicUsize,
    /// Середній колір центру останнього декодованого кадру (R, G, B).
    decoded: Mutex<Option<Decoded>>,
}

/// «Браузер»: створює пропозицію recvonly, отримує відповідь від хаба й збирає статистику.
async fn connect_viewer(
    hub: &MediaHub,
    id: ParticipantId,
    rx: Arc<Received>,
) -> Arc<webrtc::peer_connection::RTCPeerConnection> {
    let mut media = MediaEngine::default();
    media
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    sdp_fmtp_line:
                        "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                            .to_owned(),
                    ..Default::default()
                },
                payload_type: 102,
                ..Default::default()
            },
            RTPCodecType::Video,
        )
        .unwrap();
    media
        .register_codec(
            RTCRtpCodecParameters {
                capability: RTCRtpCodecCapability {
                    mime_type: MIME_TYPE_OPUS.to_owned(),
                    clock_rate: 48_000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                    ..Default::default()
                },
                payload_type: 111,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )
        .unwrap();
    let mut settings = SettingEngine::default();
    settings.set_include_loopback_candidate(true);
    let api = APIBuilder::new()
        .with_media_engine(media)
        .with_setting_engine(settings)
        .build();
    let pc = Arc::new(
        api.new_peer_connection(RTCConfiguration::default())
            .await
            .unwrap(),
    );
    for kind in [RTPCodecType::Video, RTPCodecType::Audio] {
        pc.add_transceiver_from_kind(
            kind,
            Some(RTCRtpTransceiverInit {
                direction: RTCRtpTransceiverDirection::Recvonly,
                send_encodings: vec![],
            }),
        )
        .await
        .unwrap();
    }
    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let rx2 = rx.clone();
    pc.on_track(Box::new(move |track, _, _| {
        let rx = rx2.clone();
        let frame_tx = frame_tx.clone();
        Box::pin(async move {
            let is_video = track.kind() == RTPCodecType::Video;

            tokio::spawn(async move {
                let mut depay = H264Packet::default();
                let mut au: Vec<u8> = Vec::new();
                loop {
                    let Ok((pkt, _)) = track.read_rtp().await else {
                        break;
                    };
                    if !is_video {
                        rx.audio_rtp.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    rx.video_rtp.fetch_add(1, Ordering::Relaxed);
                    if let Ok(b) = depay.depacketize(&pkt.payload) {
                        au.extend_from_slice(&b);
                    }
                    if pkt.header.marker {
                        let _ = frame_tx.send(std::mem::take(&mut au));
                    }
                }
            });
        })
    }));
    let rx3 = rx.clone();
    tokio::spawn(async move {
        let mut decoder = Decoder::new().unwrap();
        while let Some(au) = frame_rx.recv().await {
            if let Ok(Some(img)) = decoder.decode(&au) {
                let (w, h) = img.dimensions();
                let (sy, su) = (img.strides().0, img.strides().1);
                let (cx, cy) = (w / 2, h / 2);
                let y = img.y()[cy * sy + cx] as f32;
                let u = img.u()[(cy / 2) * su + cx / 2] as f32;
                let v = img.v()[(cy / 2) * su + cx / 2] as f32;
                let c = 1.164 * (y - 16.0);
                let r = (c + 1.596 * (v - 128.0)).clamp(0.0, 255.0) as u8;
                let g = (c - 0.392 * (u - 128.0) - 0.813 * (v - 128.0)).clamp(0.0, 255.0) as u8;
                let b = (c + 2.017 * (u - 128.0)).clamp(0.0, 255.0) as u8;
                *rx3.decoded.lock().await = Some((r, g, b, w, h));
            }
        }
    });

    let (up_tx, mut up_rx) = mpsc::unbounded_channel::<()>();
    pc.on_peer_connection_state_change(Box::new(move |s| {
        if s == webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState::Connected {
            let _ = up_tx.send(());
        }
        Box::pin(async {})
    }));
    let offer = pc.create_offer(None).await.unwrap();
    let mut gathered = pc.gathering_complete_promise().await;
    pc.set_local_description(offer).await.unwrap();
    let _ = gathered.recv().await;
    let sdp = pc.local_description().await.unwrap().sdp;
    let answer = hub.answer(id, sdp).await.expect("відповідь хаба");
    pc.set_remote_description(RTCSessionDescription::answer(answer).unwrap())
        .await
        .unwrap();
    // У debug-збірці DTLS повільний — чекаємо на справжнє встановлення з'єднання.
    tokio::time::timeout(Duration::from_secs(30), up_rx.recv())
        .await
        .expect("з'єднання не встановилось");
    pc
}

async fn feed(hub: &MediaHub, rgb: (u8, u8, u8), seconds: f32) {
    let steps = (seconds * 30.0) as u64;
    for i in 0..steps {
        hub.video(&frame(640, 360, rgb));
        for k in 0..3 {
            hub.audio(&tone(i * 3 + k));
        }
        tokio::time::sleep(Duration::from_millis(33)).await;
    }
}

fn hub() -> MediaHub {
    MediaHub::new(
        tokio::runtime::Handle::current(),
        Settings {
            include_loopback: true,
            ..Settings::default()
        },
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn viewer_receives_decodable_video_and_audio_and_late_joiner_works() {
    let hub = hub();
    let session = Session::new();
    hub.attach(&session);
    assert_eq!(session.share().state, ShareState::Idle);

    // До початку демонстрації медіа не віддається.
    let none = hub
        .answer(ParticipantId::new(), "v=0\r\nm=video".into())
        .await;
    assert_eq!(none.unwrap_err(), MediaError::NotLive);

    hub.go_live(true);
    assert_eq!(session.share().state, ShareState::Live);
    assert!(session.share().audio);

    let first = Arc::new(Received::default());
    let id1 = ParticipantId::new();
    let pc1 = connect_viewer(&hub, id1, first.clone()).await;
    feed(&hub, (200, 30, 30), 2.5).await;

    assert!(
        first.video_rtp.load(Ordering::Relaxed) > 5,
        "відео RTP не надійшло"
    );
    assert!(
        first.audio_rtp.load(Ordering::Relaxed) > 20,
        "аудіо RTP не надійшло"
    );
    let (r, g, b, w, h) = first
        .decoded
        .lock()
        .await
        .expect("жодного декодованого кадру");
    assert_eq!((w, h), (640, 360));
    assert!(
        r > 150 && g < 90 && b < 90,
        "колір після кодування: {r},{g},{b}"
    );
    assert_eq!(
        hub.viewers(),
        1,
        "учень має рахуватися лише після встановлення з'єднання"
    );

    // Новий учень підключається до вже активної демонстрації й також бачить картинку.
    let second = Arc::new(Received::default());
    let id2 = ParticipantId::new();
    let pc2 = connect_viewer(&hub, id2, second.clone()).await;
    feed(&hub, (200, 30, 30), 2.5).await;
    assert!(
        second.decoded.lock().await.is_some(),
        "пізній учень не отримав кадр"
    );
    assert_eq!(hub.viewers(), 2);

    // Втрата звуку: відео триває, стан узгоджений.
    hub.audio_lost();
    assert!(!session.share().audio);
    assert_eq!(session.share().state, ShareState::Live);

    // Завершення: стан для учнів, звільнення ресурсів.
    hub.stop();
    assert_eq!(session.share().state, ShareState::Ended);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(hub.viewers(), 0);
    assert_eq!(
        hub.answer(ParticipantId::new(), "v=0\r\nm=video".into())
            .await
            .unwrap_err(),
        MediaError::NotLive
    );
    let _ = pc1.close().await;
    let _ = pc2.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_lost_is_reported_and_bad_offer_rejected() {
    let hub = hub();
    let session = Session::new();
    hub.attach(&session);
    hub.go_live(false);
    assert!(!session.share().audio);
    let err = hub
        .answer(
            ParticipantId::new(),
            "v=0\r\nm=video 9 RTP/AVP 0\r\nгарбадж".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(err, MediaError::BadOffer);
    hub.source_lost();
    assert_eq!(session.share().state, ShareState::SourceLost);
    // Подальше завершення не перетирає «джерело втрачено».
    hub.stop();
    assert_eq!(session.share().state, ShareState::SourceLost);
}
