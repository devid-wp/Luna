//! Фабрика WebRTC-з'єднань: кодеки, мережеві налаштування, читання RTCP.

use std::sync::Arc;
use std::time::Duration;

use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::{API, APIBuilder};
use webrtc::ice::udp_network::{EphemeralUDP, UDPNetwork};
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::rtp_transceiver::rtp_codec::{
    RTCRtpCodecCapability, RTCRtpCodecParameters, RTPCodecType,
};
use webrtc::track::track_local::TrackLocal;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

/// Діапазон UDP-портів медіа-з'єднань (на кожного учня — по одному порту).
pub const UDP_PORT_MIN: u16 = 50000;
pub const UDP_PORT_MAX: u16 = 50199;

pub const H264_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
pub const OPUS_FMTP: &str = "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1";

pub fn video_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90_000,
        channels: 0,
        sdp_fmtp_line: H264_FMTP.to_owned(),
        rtcp_feedback: video_feedback(),
    }
}

pub fn audio_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_OPUS.to_owned(),
        clock_rate: 48_000,
        channels: 2,
        sdp_fmtp_line: OPUS_FMTP.to_owned(),
        rtcp_feedback: vec![],
    }
}

fn video_feedback() -> Vec<RTCPFeedback> {
    ["goog-remb", "ccm fir", "nack", "nack pli"]
        .iter()
        .map(|s| {
            let (typ, parameter) = s.split_once(' ').unwrap_or((s, ""));
            RTCPFeedback {
                typ: typ.to_owned(),
                parameter: parameter.to_owned(),
            }
        })
        .collect()
}

/// Спільні для всіх з'єднань треки: один кодований потік — багато отримувачів.
#[derive(Clone)]
pub struct Tracks {
    pub video: Arc<TrackLocalStaticSample>,
    pub audio: Arc<TrackLocalStaticSample>,
}

impl Tracks {
    pub fn new() -> Self {
        Self {
            video: Arc::new(TrackLocalStaticSample::new(
                video_capability(),
                "video".to_owned(),
                "luna".to_owned(),
            )),
            audio: Arc::new(TrackLocalStaticSample::new(
                audio_capability(),
                "audio".to_owned(),
                "luna".to_owned(),
            )),
        }
    }
}

pub struct PeerFactory {
    api: API,
}

impl PeerFactory {
    /// `include_loopback` потрібен лише тестам (клієнт і сервер на одній машині).
    pub fn new(
        include_loopback: bool,
        filter: webrtc::ice::agent::agent_config::IpFilterFn,
    ) -> Result<Self, String> {
        let mut media = MediaEngine::default();
        media
            .register_codec(
                RTCRtpCodecParameters {
                    capability: video_capability(),
                    payload_type: 102,
                    ..Default::default()
                },
                RTPCodecType::Video,
            )
            .map_err(|e| e.to_string())?;
        media
            .register_codec(
                RTCRtpCodecParameters {
                    capability: audio_capability(),
                    payload_type: 111,
                    ..Default::default()
                },
                RTPCodecType::Audio,
            )
            .map_err(|e| e.to_string())?;
        let registry = register_default_interceptors(Registry::new(), &mut media)
            .map_err(|e| e.to_string())?;

        let mut settings = SettingEngine::default();
        // Фіксований діапазон UDP-портів: його легко відкрити в брандмауері.
        // (Мультиплексування на один порт у webrtc-rs нестабільне — DTLS не завершується.)
        let range = EphemeralUDP::new(UDP_PORT_MIN, UDP_PORT_MAX).map_err(|e| e.to_string())?;
        settings.set_udp_network(UDPNetwork::Ephemeral(range));
        settings.set_include_loopback_candidate(include_loopback);
        settings.set_ip_filter(filter);
        settings.set_ice_timeouts(
            Some(Duration::from_secs(6)),
            Some(Duration::from_secs(20)),
            Some(Duration::from_secs(2)),
        );
        let api = APIBuilder::new()
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .with_setting_engine(settings)
            .build();
        Ok(Self { api })
    }

    /// Нове з'єднання з уже підключеними треками. `on_keyframe` викликається, коли
    /// браузер просить ключовий кадр (PLI/FIR).
    pub async fn new_peer(
        &self,
        tracks: &Tracks,
        on_keyframe: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<RTCPeerConnection>, String> {
        // Без ICE-серверів: лише локальні (host) кандидати, інтернет не потрібен.
        let pc = Arc::new(
            self.api
                .new_peer_connection(RTCConfiguration::default())
                .await
                .map_err(|e| e.to_string())?,
        );
        for track in [
            tracks.video.clone() as Arc<dyn TrackLocal + Send + Sync>,
            tracks.audio.clone() as Arc<dyn TrackLocal + Send + Sync>,
        ] {
            let sender = pc.add_track(track).await.map_err(|e| e.to_string())?;
            let on_keyframe = on_keyframe.clone();
            tokio::spawn(async move {
                while let Ok((packets, _)) = sender.read_rtcp().await {
                    for p in packets {
                        let any = p.as_any();
                        if any.is::<PictureLossIndication>() || any.is::<FullIntraRequest>() {
                            on_keyframe();
                        }
                    }
                }
            });
        }
        Ok(pc)
    }
}
