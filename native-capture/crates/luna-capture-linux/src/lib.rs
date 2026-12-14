//! Нативний backend Linux: відео — XDG Desktop Portal ScreenCast + PipeWire
//! (будь-який Wayland-композитор із backend'ом порталу), звук — PipeWire (монітор
//! пристрою виведення). X11 у цьому крейті поки **не реалізовано**.

mod audio;
mod clock;
mod dmabuf;
mod graph;
mod portal;
mod video;

use std::sync::mpsc;

use luna_capture_api::{
    AudioRequest, BackendInfo, Capabilities, CaptureBackend, CaptureError, CaptureRequest,
    CaptureSession, ClockDomain, Result, SessionHandle, SessionInfo, VideoSourceInfo,
};

/// Поточний час у домені сесії (`CLOCK_MONOTONIC`). Потрібен споживачам,
/// які зіставляють `pts` із зовнішніми подіями.
pub fn clock_now_ns() -> i64 {
    clock::now_ns()
}

#[derive(Debug, Default)]
pub struct LinuxBackend;

impl LinuxBackend {
    pub fn new() -> Self {
        Self
    }
}

struct Handle {
    video: Option<video::VideoWorker>,
    audio: Option<audio::AudioWorker>,
    portal: Option<portal::PortalKeeper>,
    restore_token: Option<String>,
}

impl SessionHandle for Handle {
    fn stop(&mut self) {
        // Спершу споживачі потоків, потім сесія порталу.
        if let Some(v) = self.video.as_mut() {
            v.stop();
        }
        if let Some(a) = self.audio.as_mut() {
            a.stop();
        }
        if let Some(p) = self.portal.as_mut() {
            p.close();
        }
    }

    fn restore_token(&self) -> Option<String> {
        self.restore_token.clone()
    }
}

impl CaptureBackend for LinuxBackend {
    fn info(&self) -> BackendInfo {
        BackendInfo {
            id: "linux-pipewire",
            description: "XDG Desktop Portal ScreenCast + PipeWire (відео), PipeWire sink monitor (звук)",
            clock: ClockDomain::LinuxMonotonic,
            capabilities: Capabilities {
                video_monitor: true,
                video_window: true,
                system_audio: true,
                native_video_pts: true,
                dmabuf: false,
            },
        }
    }

    fn start(&self, request: CaptureRequest) -> Result<CaptureSession> {
        if request.video.is_none() && request.audio.is_none() {
            return Err(CaptureError::Unsupported("запит без відео й звуку".into()));
        }
        let (status_tx, status_rx) = mpsc::channel();

        // Спершу відео: діалог вибору — найімовірніша відмова, і звук
        // не варто запускати, якщо користувач скасував вибір.
        let mut handle = Handle {
            video: None,
            audio: None,
            portal: None,
            restore_token: None,
        };
        let mut video_rx = None;
        let mut video_info = None;
        if let Some(vreq) = &request.video {
            let (keeper, neg) = portal::negotiate(vreq, std::time::Duration::from_secs(300))?;
            handle.portal = Some(keeper);
            handle.restore_token = neg.restore_token.clone();
            let (tx, rx) = mpsc::sync_channel(video::VIDEO_QUEUE);
            let (worker, n) = video::start(neg.fd, neg.node_id, tx, status_tx.clone())?;
            handle.video = Some(worker);
            video_rx = Some(rx);
            video_info = Some(VideoSourceInfo {
                kind: neg.kind,
                // niri повідомляє для вікна заглушку (1, 1) — віримо погодженому формату.
                size: neg
                    .size
                    .filter(|&(w, h)| w > 1 && h > 1)
                    .or(Some((n.width, n.height))),
            });
        }

        let mut audio_rx = None;
        let mut audio_info = None;
        if let Some(AudioRequest::SystemMix) = request.audio {
            let (tx, rx) = mpsc::sync_channel(audio::AUDIO_QUEUE);
            let (worker, info) = audio::start(tx, status_tx.clone())?;
            handle.audio = Some(worker);
            audio_rx = Some(rx);
            audio_info = Some(info);
        }

        Ok(CaptureSession::new(
            video_rx,
            audio_rx,
            status_rx,
            Box::new(handle),
            SessionInfo {
                clock: ClockDomain::LinuxMonotonic,
                video: video_info,
                audio: audio_info,
            },
        ))
    }
}
