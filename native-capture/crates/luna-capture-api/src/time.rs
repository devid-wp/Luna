/// Наносекунды в часовом домене сессии ([`ClockDomain`]).
pub type Nanos = i64;

/// Часы, в которых выражены все `pts` одной сессии.
///
/// Видео и звук **обязаны** использовать один домен, иначе синхронизация
/// невозможна. Backend сам приводит нативные часы ОС к этому домену.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClockDomain {
    /// Linux: `CLOCK_MONOTONIC` (тот же домен, что у PipeWire `pw_stream_get_nsec`).
    LinuxMonotonic,
    /// Windows: `QueryPerformanceCounter`, пересчитанный в наносекунды.
    WindowsQpc,
    /// macOS: `mach_absolute_time`, пересчитанный в наносекунды.
    MacMach,
}

/// Откуда взята метка времени. Чем выше качество, тем точнее синхронизация.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimestampQuality {
    /// Момент поступления в callback — запасной вариант, включает задержки очереди.
    Arrival,
    /// Вычислено из часов потока с компенсацией задержки (напр. `pw_time.delay`).
    Derived,
    /// Выдано самой ОС / композитором вместе с буфером (напр. `SPA_META_Header.pts`).
    Native,
}

/// Метка времени захвата первого сэмпла / кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    pub pts_ns: Nanos,
    pub quality: TimestampQuality,
}
