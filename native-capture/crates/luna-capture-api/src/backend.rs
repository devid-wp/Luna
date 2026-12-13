use std::sync::mpsc::Receiver;

use crate::{AudioChunk, ClockDomain, Result, StatusEvent, VideoFrame};

/// Какие источники видео пользователь может выбрать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceFilter {
    pub monitors: bool,
    pub windows: bool,
}

impl Default for SourceFilter {
    fn default() -> Self {
        Self {
            monitors: true,
            windows: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorMode {
    Hidden,
    #[default]
    Embedded,
}

#[derive(Debug, Clone, Default)]
pub struct VideoRequest {
    pub sources: SourceFilter,
    pub cursor: CursorMode,
    /// Токен предыдущей сессии: позволяет не показывать диалог выбора повторно.
    pub restore_token: Option<String>,
    /// Попросить ОС запомнить выбор (токен будет доступен через
    /// [`CaptureSession::restore_token`]). По умолчанию — нет.
    pub remember_choice: bool,
}

/// Единственный вариант — системный звук (микрофон намеренно отсутствует).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioRequest {
    SystemMix,
}

#[derive(Debug, Clone, Default)]
pub struct CaptureRequest {
    pub video: Option<VideoRequest>,
    pub audio: Option<AudioRequest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Monitor,
    Window,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct VideoSourceInfo {
    pub kind: SourceKind,
    /// Размер, объявленный ОС при выборе (реальный размер — в кадрах).
    pub size: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct AudioSourceInfo {
    /// Имя узла-источника звука (монитор устройства вывода).
    pub node_name: String,
    pub description: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Задержка от монитора до реального излучения звука (устройство вывода:
    /// у Bluetooth — сотни мс). Уже добавлена к `pts` чанков, чтобы звук был
    /// сопоставим с картинкой так, как его слышит пользователь. `None` — узел
    /// задержку не сообщил, компенсации нет.
    pub output_latency_ns: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub clock: ClockDomain,
    pub video: Option<VideoSourceInfo>,
    pub audio: Option<AudioSourceInfo>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    pub video_monitor: bool,
    pub video_window: bool,
    pub system_audio: bool,
    /// Метки видео приходят от ОС/композитора, а не вычисляются на приёме.
    pub native_video_pts: bool,
    pub dmabuf: bool,
}

#[derive(Debug, Clone)]
pub struct BackendInfo {
    pub id: &'static str,
    pub description: &'static str,
    pub clock: ClockDomain,
    pub capabilities: Capabilities,
}

/// Управление запущенной сессией (реализует backend).
pub trait SessionHandle: Send {
    /// Останавливает потоки и закрывает системные сессии. Идемпотентно.
    fn stop(&mut self);
    /// Токен для повторного запуска без диалога, если ОС его выдала.
    fn restore_token(&self) -> Option<String> {
        None
    }
}

/// Запущенный захват. Видео, звук и статус идут **разными** каналами:
/// перегрузка видео-потребителя не должна вытеснять звук, а звук прощает
/// потери хуже, чем видео. У каждого канала своя ёмкость и политика сброса.
pub struct CaptureSession {
    video: Option<Receiver<VideoFrame>>,
    audio: Option<Receiver<AudioChunk>>,
    status: Receiver<StatusEvent>,
    handle: Box<dyn SessionHandle>,
    info: SessionInfo,
}

impl CaptureSession {
    pub fn new(
        video: Option<Receiver<VideoFrame>>,
        audio: Option<Receiver<AudioChunk>>,
        status: Receiver<StatusEvent>,
        handle: Box<dyn SessionHandle>,
        info: SessionInfo,
    ) -> Self {
        Self {
            video,
            audio,
            status,
            handle,
            info,
        }
    }

    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    pub fn restore_token(&self) -> Option<String> {
        self.handle.restore_token()
    }

    /// Забирает приёмник видео, чтобы отдать его потоку кодирования.
    pub fn take_video(&mut self) -> Option<Receiver<VideoFrame>> {
        self.video.take()
    }

    /// Забирает приёмник звука, чтобы отдать его потоку кодирования.
    pub fn take_audio(&mut self) -> Option<Receiver<AudioChunk>> {
        self.audio.take()
    }

    pub fn status(&self) -> &Receiver<StatusEvent> {
        &self.status
    }

    pub fn stop(mut self) {
        self.handle.stop();
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.handle.stop();
    }
}

/// Нативный backend платформы. `start` может блокироваться на диалоге
/// выбора источника — вызывать вне UI-потока.
pub trait CaptureBackend: Send + Sync {
    fn info(&self) -> BackendInfo;
    fn start(&self, request: CaptureRequest) -> Result<CaptureSession>;
}
