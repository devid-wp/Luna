//! Медіаконвеєр Luna: від кадрів і звуку `CaptureSession` до браузера учня.
//!
//! ```text
//! MediaSink::video ─► [масштаб + BGRA→I420] ─► H.264 (OpenH264) ─┐
//!                                                                ├─► TrackLocalStaticSample ─► WebRTC (RTP/SRTP) ─► <video> учня
//! MediaSink::audio ─► [ресемплінг 48 кГц стерео] ─► Opus ────────┘
//! ```
//!
//! Кодування виконується **один раз** для всіх учнів: закодований потік
//! пакетизується й розсилається в усі медіа-з'єднання. Нові учні підключаються
//! до вже активної демонстрації й отримують ключовий кадр за запитом.
//! Жодних зовнішніх сервісів (STUN/TURN) не використовується — лише локальна мережа.

mod audio;
mod hub;
mod peers;
mod sdp;
pub mod stats;
pub mod video;

pub use audio::{AudioEncoder, OPUS_FRAME};
pub use hub::{Broadcast, MediaHub, MediaSink, NullBroadcast, Settings};
pub use stats::{StatsSnapshot, ViewersSummary};
pub use video::{VideoEncoder, VideoLimits, VideoProfile};
