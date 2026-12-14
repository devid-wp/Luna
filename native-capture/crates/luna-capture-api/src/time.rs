/// Наносекунди в часовому домені сесії ([`ClockDomain`]).
pub type Nanos = i64;

/// Годинник, у якому виражено всі `pts` однієї сесії.
///
/// Відео й звук **зобов'язані** використовувати один домен, інакше синхронізація
/// неможлива. Backend сам приводить нативний годинник ОС до цього домену.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClockDomain {
    /// Linux: `CLOCK_MONOTONIC` (той самий домен, що й у PipeWire `pw_stream_get_nsec`).
    LinuxMonotonic,
    /// Windows: `QueryPerformanceCounter`, перерахований у наносекунди.
    WindowsQpc,
    /// macOS: `mach_absolute_time`, перерахований у наносекунди.
    MacMach,
}

/// Звідки взято часову мітку. Що вища якість, то точніша синхронізація.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimestampQuality {
    /// Момент надходження в callback — запасний варіант, містить затримки черги.
    Arrival,
    /// Обчислено з годинника потоку з компенсацією затримки (напр. `pw_time.delay`).
    Derived,
    /// Видано самою ОС / композитором разом із буфером (напр. `SPA_META_Header.pts`).
    Native,
}

/// Часова мітка захоплення першого семпла / кадру.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    pub pts_ns: Nanos,
    pub quality: TimestampQuality,
}
