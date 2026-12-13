//! Публичный backend: сборка сессии из видео- и аудио-воркеров.

use std::sync::mpsc;

use luna_capture_api::{
    AudioRequest, BackendInfo, Capabilities, CaptureBackend, CaptureError, CaptureRequest,
    CaptureSession, ClockDomain, Result, SessionHandle, SessionInfo,
};

use crate::{audio, video};

/// Что захватывать. Системный выбор окна/монитора (picker) требует окна-владельца.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowsTarget {
    /// Основной монитор без диалога.
    #[default]
    PrimaryMonitor,
    /// Монитор по `HMONITOR` (значение как `isize`).
    Monitor(isize),
    /// Окно по `HWND` (значение как `isize`).
    Window(isize),
    /// Системный диалог выбора `GraphicsCapturePicker`; `owner` — `HWND` окна
    /// приложения, чей поток обслуживает очередь сообщений.
    Picker { owner: isize },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsOptions {
    pub target: WindowsTarget,
    /// Сдвиг `pts` звука, нс. **0 по умолчанию**: поправка на задержку устройства
    /// вывода не подтверждена измерениями на Windows (см. docs/WINDOWS_PLAN.md).
    /// Значение появляется только по результатам физического измерения.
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
            description: "Windows Graphics Capture + Direct3D 11 (видео), WASAPI loopback (звук)",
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

    /// Блокирует поток: при `WindowsTarget::Picker` — до выбора в диалоге. Из
    /// async-кода вызывать через `spawn_blocking`.
    fn start(&self, request: CaptureRequest) -> Result<CaptureSession> {
        if request.video.is_none() && request.audio.is_none() {
            return Err(CaptureError::Unsupported("запрос без видео и звука".into()));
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
                    handle.stop(); // видео уже запущено — не оставляем его работать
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
