//! Наскрізна перевірка без браузера: «учень» — справжній WebRTC-клієнт (webrtc-rs),
//! що отримує RTP від `MediaHub` через локальний UDP, розпаковує H.264 і декодує його.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use luna_capture_api::{
    AudioChunk, FrameData, PixelFormat, Timestamp, TimestampQuality, VideoFrame,
};
use luna_core::{MediaError, MediaGateway, ParticipantId, Session, ShareState};
use luna_media::{Broadcast, MediaHub, MediaSink, Settings, VideoProfile};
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
    /// Скільки кадрів «учень» успішно декодував.
    decoded_frames: AtomicUsize,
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
                rx3.decoded_frames.fetch_add(1, Ordering::Relaxed);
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

    hub.go_live(true, VideoProfile::Full);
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
    hub.go_live(false, VideoProfile::Full);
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

/// Кадр 1080p, що змінюється щокадру (рухомий градієнт із текстурою у вікні 2/3 екрана).
fn moving_frame(w: u32, h: u32, t: u32) -> VideoFrame {
    let (wu, hu) = (w as usize, h as usize);
    let mut d = vec![0u8; wu * hu * 4];
    for y in 0..hu {
        for x in 0..wu {
            let o = (y * wu + x) * 4;
            let inside = x > wu / 6 && x < wu * 5 / 6 && y > hu / 6 && y < hu * 5 / 6;
            let (r, g, b) = if inside {
                let fx = x as u32 + t * 7;
                let fy = y as u32 + t * 3;
                let tex = ((fx.wrapping_mul(2654435761) ^ fy.wrapping_mul(40503)) >> 27) as u8;
                (
                    ((fx / 4) % 128) as u8 + tex,
                    ((fy / 3) % 128) as u8 + tex,
                    ((fx + fy) / 5 % 128) as u8,
                )
            } else {
                (240, 240, 235)
            };
            d[o..o + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    VideoFrame {
        pts: ts(),
        seq: t as u64,
        width: w,
        height: h,
        stride: w * 4,
        format: PixelFormat::Bgrx,
        data: FrameData::Cpu(d),
    }
}

/// Подає кадри з постійною частотою з окремого потоку (як потік захоплення).
fn feed_at(
    hub: MediaHub,
    frames: Arc<Vec<VideoFrame>>,
    fps: u32,
    seconds: f64,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let period = Duration::from_secs_f64(1.0 / fps as f64);
        let total = (seconds * fps as f64) as u32;
        for i in 0..total {
            hub.video(&frames[i as usize % frames.len()]);
            if i % 2 == 0 {
                hub.audio(&tone(i as u64));
            }
            let next = start + period * (i + 1);
            if let Some(wait) = next.checked_duration_since(std::time::Instant::now()) {
                std::thread::sleep(wait);
            }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capture_at_60fps_is_encoded_at_profile_fps_without_stale_backlog() {
    let hub = hub();
    let session = Session::new();
    hub.attach(&session);
    hub.go_live(true, VideoProfile::Full);
    let rx = Arc::new(Received::default());
    let _pc = connect_viewer(&hub, ParticipantId::new(), rx.clone()).await;
    let frames = Arc::new(
        (0..8)
            .map(|t| moving_frame(320, 180, t))
            .collect::<Vec<_>>(),
    );
    let feeder = feed_at(hub.clone(), frames, 60, 3.2);
    let mut snaps = Vec::new();
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if let Some(s) = hub.stats() {
            snaps.push(s);
        }
    }
    feeder.join().unwrap();
    let last = snaps.last().expect("метрики надходять раз на секунду");
    assert!(
        last.capture_fps > 50.0,
        "захоплення {:.1}",
        last.capture_fps
    );
    assert!(
        last.encoder_fps <= 31.5 && last.encoder_fps >= 20.0,
        "кодування {:.1} к/с",
        last.encoder_fps
    );
    assert!(
        last.paced_out >= 20,
        "зайві кадри відкидаються до перетворення: {last}"
    );
    assert_eq!(last.queue_depth, 0, "черга запису не накопичується: {last}");
    assert!(
        rx.decoded_frames.load(Ordering::Relaxed) > 30,
        "учень декодує кадри"
    );
}

/// Вимірювання конвеєра (синтетичні кадри, без справжнього екрана й браузера):
/// `cargo test --release -p luna-media --test e2e -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "вимірювання, запускати в release"]
async fn measure_pipeline_profiles() {
    for profile in [VideoProfile::Full, VideoProfile::Economy] {
        let hub = hub();
        let session = Session::new();
        hub.attach(&session);
        hub.go_live(true, profile);
        let rx = Arc::new(Received::default());
        let _pc = connect_viewer(&hub, ParticipantId::new(), rx.clone()).await;
        let frames = Arc::new(
            (0..30)
                .map(|t| moving_frame(1920, 1080, t))
                .collect::<Vec<_>>(),
        );
        let seconds = 10.0;
        let feeder = feed_at(hub.clone(), frames, 60, seconds + 1.0);
        tokio::time::sleep(Duration::from_secs(1)).await; // розгін
        let decoded0 = rx.decoded_frames.load(Ordering::Relaxed);
        let started = std::time::Instant::now();
        let mut snaps = Vec::new();
        for _ in 0..seconds as u32 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            snaps.push(hub.stats().expect("метрики"));
        }
        let decoded = rx.decoded_frames.load(Ordering::Relaxed) - decoded0;
        let elapsed = started.elapsed().as_secs_f64();
        feeder.join().unwrap();
        let avg = |f: fn(&luna_media::StatsSnapshot) -> f64| {
            snaps.iter().map(f).sum::<f64>() / snaps.len() as f64
        };
        println!(
            "{profile:?}: захоплення {:.1} к/с → перетворення {:.1} к/с ({:.1} мс) → кодування {:.1} к/с ({:.1} мс, макс {:.1}) → надіслано {:.1} к/с, {:.0} кбіт/с; захоплення→кодування {:.1} мс; застарілих {}; декодовано учнем {:.1} к/с; процесор {:.0}%",
            avg(|s| s.capture_fps),
            avg(|s| s.conversion_fps),
            avg(|s| s.conversion_ms),
            avg(|s| s.encoder_fps),
            avg(|s| s.encode_ms),
            snaps.iter().map(|s| s.encode_ms_max).fold(0.0, f64::max),
            avg(|s| s.send_fps),
            avg(|s| s.bitrate_kbps),
            avg(|s| s.capture_to_encode_ms),
            snaps.iter().map(|s| s.stale_dropped).sum::<u64>(),
            decoded as f64 / elapsed,
            avg(|s| s.cpu_percent.unwrap_or(0.0)),
        );
        hub.stop();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "потрібен активний LAN-інтерфейс"]
async fn production_ice_only_advertises_verified_lan() {
    let ip = luna_network::NetworkDiscovery::candidates(None, None).unwrap()[0]
        .network
        .ip;
    let hub = MediaHub::new(tokio::runtime::Handle::current(), Settings::default());
    hub.attach(&Session::new());
    hub.set_lan(Some(ip));
    hub.go_live(true, VideoProfile::Full);
    let received = Arc::new(Received::default());
    let pc = connect_viewer(&hub, ParticipantId::new(), received.clone()).await;
    let sdp = pc.remote_description().await.unwrap().sdp;
    let candidates: Vec<_> = sdp
        .lines()
        .filter(|line| line.starts_with("a=candidate:"))
        .collect();
    assert!(!candidates.is_empty());
    for line in candidates {
        let fields: Vec<_> = line.split_whitespace().collect();
        assert_eq!(fields[4], ip.to_string());
        assert!(fields[2].eq_ignore_ascii_case("udp"));
    }
    feed(&hub, (200, 30, 30), 1.5).await;
    assert!(received.decoded_frames.load(Ordering::Relaxed) > 0);
    assert!(received.audio_rtp.load(Ordering::Relaxed) > 0);
    pc.close().await.unwrap();
    hub.detach();
}
