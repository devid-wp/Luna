use crate::Timestamp;

/// Порядок байтів у пам'яті (слова little-endian, як у SPA/DRM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PixelFormat {
    /// B,G,R,X — альфа ігнорується (типово для екрана).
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

/// Де лежать пікселі кадру. Enum відкритий для додавання DMA-BUF (Linux),
/// `ID3D11Texture2D` (Windows), `IOSurface` (macOS) без зміни решти API.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameData {
    /// Пам'ять CPU, рядки через `stride` байтів.
    Cpu(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub pts: Timestamp,
    /// Порядковий номер, який видає ОС (якщо є), інакше лічильник backend'а.
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub data: FrameData,
}

/// Interleaved f32, діапазон -1.0..=1.0.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    /// Час захоплення **першого** семпла чанка.
    pub pts: Timestamp,
    pub seq: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Кількість кадрів (семплів на канал); `samples.len() == frames * channels`.
    pub frames: u32,
    pub samples: Vec<f32>,
    /// ОС повідомила про розрив потоку перед цим чанком.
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

/// Службові події сесії (не медіадані).
#[derive(Debug)]
#[non_exhaustive]
pub enum StatusEvent {
    /// Споживач не встигав: backend викинув `count` елементів потоку.
    Dropped { stream: StreamKind, count: u64 },
    /// Потік закінчився (вікно закрито, користувач зупинив показ, збій).
    Ended { stream: StreamKind, reason: String },
}
