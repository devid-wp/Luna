//! Публічний backend: складання сесії з відео- й аудіо-воркерів.

use std::sync::mpsc;

use luna_capture_api::{
    AudioRequest, BackendInfo, Capabilities, CaptureBackend, CaptureError, CaptureRequest,
    CaptureSession, ClockDomain, Result, SessionHandle, SessionInfo,
};

use crate::{audio, video};

/// Що захоплювати. Системний вибір вікна/монітора (picker) потребує вікна-власника.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowsTarget {
    /// Основний монітор без діалогу.
    #[default]
    PrimaryMonitor,
    /// Монітор за `HMONITOR` (значення як `isize`).
    Monitor(isize),
    /// Вікно за `HWND` (значення як `isize`).
    Window(isize),
    /// Системний діалог вибору `GraphicsCapturePicker`; `owner` — `HWND` вікна
    /// застосунку, чий потік обслуговує чергу повідомлень.
    Picker { owner: isize },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsOptions {
    pub target: WindowsTarget,
    /// Зсув `pts` звуку, нс. **0 за замовчуванням**: поправку на затримку пристрою
    /// виведення не підтверджено вимірюваннями на Windows (див. docs/WINDOWS_PLAN.md).
    /// Значення з'являється лише за результатами фізичного вимірювання.
    pub audio_pts_offset_ns: i64,
}

#[derive(Debug, Default)]
pub struct WindowsBackend {
    options: WindowsOptions,
}

impl WindowsBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_options(options: WindowsOptions) -> Self {
        Self { options }
    }
}

struct Handle {
    video: Option<video::VideoWorker>,
    audio: Option<audio::AudioWorker>,
}

impl SessionHandle for Handle {
    fn stop(&mut self) {
        if let Some(v) = self.video.as_mut() {
            v.stop();
        }
        if let Some(a) = self.audio.as_mut() {
            a.stop();
        }
    }
}

impl CaptureBackend for WindowsBackend {
    fn info(&self) -> BackendInfo {
        BackendInfo {
            id: "windows-wgc-wasapi",
            description: "Windows Graphics Capture + Direct3D 11 (відео), WASAPI loopback (звук)",
            clock: ClockDomain::WindowsQpc,
            capabilities: Capabilities {
                video_monitor: true,
                video_window: true,
                system_audio: true,
                native_video_pts: true,
                dmabuf: false,
            },
        }
    }

    /// Блокує потік: за `WindowsTarget::Picker` — до вибору в діалозі. З
    /// async-коду викликати через `spawn_blocking`.
    fn start(&self, request: CaptureRequest) -> Result<CaptureSession> {
        if request.video.is_none() && request.audio.is_none() {
            return Err(CaptureError::Unsupported("запит без відео й звуку".into()));
        }
        let (status_tx, status_rx) = mpsc::channel();
        let mut info = SessionInfo {
            clock: ClockDomain::WindowsQpc,
            video: None,
            audio: None,
        };
        let mut handle = Handle {
            video: None,
            audio: None,
        };
        let mut video_rx = None;
        let mut audio_rx = None;

        if let Some(req) = request.video.as_ref() {
            let started = video::start(&self.options, req, status_tx.clone())?;
            info.video = Some(started.info);
            video_rx = Some(started.rx);
            handle.video = Some(started.worker);
        }
        if let Some(AudioRequest::SystemMix) = request.audio {
            match audio::start(&self.options, status_tx.clone()) {
                Ok(s) => {
                    info.audio = Some(s.info);
                    audio_rx = Some(s.rx);
                    handle.audio = Some(s.worker);
                }
                Err(e) => {
                    handle.stop(); // відео вже запущено — не залишаємо його працювати
                    return Err(e);
                }
            }
        }
        Ok(CaptureSession::new(
            video_rx,
            audio_rx,
            status_rx,
            Box::new(handle),
            info,
        ))
    }
}
