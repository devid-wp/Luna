//! Переносимая (без Windows API) часть backend: арифметика времени, окно
//! правдоподобия нативных меток, конвертация сэмплов, решение о пересоздании
//! пула кадров. Вынесено, чтобы тестироваться на любой ОС.

/// Домен `WindowsQpc`: значение `QueryPerformanceCounter`, переведённое в
/// наносекунды (`ticks * 1e9 / freq`). Считаем в `i128`, чтобы не переполниться
/// при аптайме в месяцы и частоте 10 МГц.
pub fn qpc_to_ns(ticks: i64, freq: i64) -> i64 {
    if freq <= 0 {
        return 0;
    }
    (ticks as i128 * 1_000_000_000 / freq as i128) as i64
}

/// Единицы 100 нс (`TimeSpan`, QPC-позиция WASAPI) → наносекунды.
pub fn hns_to_ns(hns: i64) -> i64 {
    hns.saturating_mul(100)
}

/// Нативной метке верим, если она в «недавнем прошлом» домена сессии. Иначе
/// (другая шкала, ноль) — вызывающий обязан понизить качество до `Arrival` и
/// это не должно быть тихим: считаем такие случаи отдельно.
pub fn plausible_native_pts(pts: i64, now: i64) -> bool {
    pts > 0 && pts <= now + 50_000_000 && pts >= now - 2_000_000_000
}

/// Формат PCM-сэмплов эндпоинта в общем режиме.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    F32,
    I16,
    I24,
    I32,
}

impl SampleFormat {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 => 2,
        }
    }

    /// По полям `WAVEFORMATEX`/`EXTENSIBLE`. `float` — признак IEEE float
    /// (тег 3 или SubFormat `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`).
    pub fn from_wave(bits: u16, float: bool) -> Option<Self> {
        match (bits, float) {
            (32, true) => Some(Self::F32),
            (16, false) => Some(Self::I16),
            (24, false) => Some(Self::I24),
            (32, false) => Some(Self::I32),
            _ => None,
        }
    }
}

/// Добавляет в `out` сэмплы из `bytes` (interleaved, little-endian) как f32.
/// Хвост, не кратный размеру сэмпла, отбрасывается.
pub fn append_f32(bytes: &[u8], fmt: SampleFormat, out: &mut Vec<f32>) {
    let n = fmt.bytes_per_sample();
    out.reserve(bytes.len() / n);
    match fmt {
        SampleFormat::F32 => {
            let (c, _) = bytes.as_chunks::<4>();
            out.extend(c.iter().map(|b| f32::from_le_bytes(*b)));
        }
        SampleFormat::I16 => {
            let (c, _) = bytes.as_chunks::<2>();
            out.extend(c.iter().map(|b| i16::from_le_bytes(*b) as f32 / 32768.0));
        }
        SampleFormat::I24 => {
            let (c, _) = bytes.as_chunks::<3>();
            out.extend(c.iter().map(|b| {
                // Расширение знака: кладём в старшие 3 байта i32 и сдвигаем.
                let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                v as f32 / 8_388_608.0
            }));
        }
        SampleFormat::I32 => {
            let (c, _) = bytes.as_chunks::<4>();
            out.extend(
                c.iter()
                    .map(|b| i32::from_le_bytes(*b) as f32 / 2_147_483_648.0),
            );
        }
    }
}

/// Нужно ли пересоздать пул кадров: размер содержимого кадра изменился
/// относительно размера пула (изменение размера окна, смена режима монитора).
pub fn needs_recreate(pool: (u32, u32), content: (u32, u32)) -> bool {
    content.0 > 0 && content.1 > 0 && pool != content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpc_conversion_does_not_overflow() {
        // 10 МГц, ~200 суток аптайма: i64-умножение на 1e9 переполнилось бы.
        let freq = 10_000_000;
        let ticks = 200 * 86_400 * freq;
        assert_eq!(qpc_to_ns(ticks, freq), 200 * 86_400 * 1_000_000_000);
        assert_eq!(qpc_to_ns(1, 0), 0);
        assert_eq!(qpc_to_ns(3, 3), 1_000_000_000);
    }

    #[test]
    fn hns_scale() {
        assert_eq!(hns_to_ns(10_000_000), 1_000_000_000);
    }

    #[test]
    fn plausibility_window() {
        let now = 50_000_000_000;
        assert!(plausible_native_pts(now - 10_000_000, now));
        assert!(!plausible_native_pts(0, now));
        assert!(!plausible_native_pts(now - 3_000_000_000, now));
        assert!(!plausible_native_pts(now + 1_000_000_000, now));
    }

    #[test]
    fn sample_conversion_edges() {
        let mut o = Vec::new();
        append_f32(&i16::MIN.to_le_bytes(), SampleFormat::I16, &mut o);
        append_f32(&[0xFF, 0xFF, 0x7F], SampleFormat::I24, &mut o); // +max
        append_f32(&[0x00, 0x00, 0x80], SampleFormat::I24, &mut o); // −max
        append_f32(&i32::MIN.to_le_bytes(), SampleFormat::I32, &mut o);
        append_f32(&0.25f32.to_le_bytes(), SampleFormat::F32, &mut o);
        assert_eq!(o[0], -1.0);
        assert!((o[1] - 1.0).abs() < 1e-6 && o[1] < 1.0);
        assert_eq!(o[2], -1.0);
        assert_eq!(o[3], -1.0);
        assert_eq!(o[4], 0.25);
    }

    #[test]
    fn trailing_partial_sample_is_dropped() {
        let mut o = Vec::new();
        append_f32(&[1, 2, 3, 4, 5], SampleFormat::F32, &mut o);
        assert_eq!(o.len(), 1);
    }

    #[test]
    fn wave_format_mapping() {
        assert_eq!(SampleFormat::from_wave(32, true), Some(SampleFormat::F32));
        assert_eq!(SampleFormat::from_wave(24, false), Some(SampleFormat::I24));
        assert_eq!(SampleFormat::from_wave(8, false), None);
        assert_eq!(SampleFormat::from_wave(64, true), None);
    }

    #[test]
    fn recreate_only_on_real_change() {
        assert!(!needs_recreate((800, 600), (800, 600)));
        assert!(needs_recreate((800, 600), (1024, 600)));
        assert!(!needs_recreate((800, 600), (0, 0)));
    }
}
