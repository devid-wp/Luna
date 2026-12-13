use crate::Timestamp;

/// Порядок байт в памяти (little-endian слова, как в SPA/DRM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PixelFormat {
    /// B,G,R,X — альфа игнорируется (типично для экрана).
    Bgrx,
    Bgra,
    Rgbx,
    Rgba,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        4
    }
}

/// Где лежат пиксели кадра. Enum открыт для добавления DMA-BUF (Linux),
/// `ID3D11Texture2D` (Windows), `IOSurface` (macOS) без смены остального API.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameData {
    /// Память CPU, строки через `stride` байт.
    Cpu(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub pts: Timestamp,
    /// Порядковый номер, который выдаёт ОС (если есть), иначе счётчик backend'а.
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub data: FrameData,
}

/// Interleaved f32, диапазон -1.0..=1.0.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    /// Время захвата **первого** сэмпла чанка.
    pub pts: Timestamp,
    pub seq: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Число кадров (сэмплов на канал); `samples.len() == frames * channels`.
    pub frames: u32,
    pub samples: Vec<f32>,
    /// ОС сообщила о разрыве потока перед этим чанком.
    pub discontinuity: bool,
}

impl AudioChunk {
    pub fn duration_ns(&self) -> i64 {
        self.frames as i64 * 1_000_000_000 / self.sample_rate.max(1) as i64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
}

/// Служебные события сессии (не медиаданные).
#[derive(Debug)]
#[non_exhaustive]
pub enum StatusEvent {
    /// Потребитель не успевал: backend выбросил `count` элементов потока.
    Dropped { stream: StreamKind, count: u64 },
    /// Поток закончился (окно закрыто, пользователь остановил шаринг, сбой).
    Ended { stream: StreamKind, reason: String },
}
