use std::sync::mpsc::Receiver;

use crate::{AudioChunk, ClockDomain, Result, StatusEvent, VideoFrame};

/// Які джерела відео користувач може обрати.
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
    /// Токен попередньої сесії: дає змогу не показувати діалог вибору повторно.
    pub restore_token: Option<String>,
    /// Попросити ОС запам'ятати вибір (токен буде доступний через
    /// [`CaptureSession::restore_token`]). За замовчуванням — ні.
    pub remember_choice: bool,
}

/// Єдиний варіант — системний звук (мікрофона навмисно немає).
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
    /// Розмір, оголошений ОС під час вибору (справжній розмір — у кадрах).
    pub size: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct AudioSourceInfo {
    /// Ім'я вузла-джерела звуку (монітор пристрою виведення).
    pub node_name: String,
    pub description: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Затримка від монітора до справжнього відтворення звуку (пристрій виведення:
    /// у Bluetooth — сотні мс). Уже додана до `pts` чанків, щоб звук можна було
    /// зіставити з картинкою так, як його чує користувач. `None` — вузол
    /// затримки не повідомив, компенсації немає.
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
    /// Мітки відео надходять від ОС/композитора, а не обчислюються під час приймання.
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

/// Керування запущеною сесією (реалізує backend).
pub trait SessionHandle: Send {
    /// Зупиняє потоки й закриває системні сесії. Ідемпотентно.
    fn stop(&mut self);
    /// Токен для повторного запуску без діалогу, якщо ОС його видала.
    fn restore_token(&self) -> Option<String> {
        None
    }
}

/// Запущене захоплення. Відео, звук і статус ідуть **різними** каналами:
/// перевантаження споживача відео не повинно витісняти звук, а звук гірше
/// переносить втрати, ніж відео. Кожен канал має власну місткість і політику скидання.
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

    /// Забирає приймач відео, щоб передати його потоку кодування.
    pub fn take_video(&mut self) -> Option<Receiver<VideoFrame>> {
        self.video.take()
    }

    /// Забирає приймач звуку, щоб передати його потоку кодування.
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

/// Нативний backend платформи. `start` може блокуватися на діалозі
/// вибору джерела — викликати поза UI-потоком.
pub trait CaptureBackend: Send + Sync {
    fn info(&self) -> BackendInfo;
    fn start(&self, request: CaptureRequest) -> Result<CaptureSession>;
}
