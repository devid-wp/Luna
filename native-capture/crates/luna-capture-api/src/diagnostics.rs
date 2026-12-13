//! Проверка качества временных меток потока. Используется пробником и тестами
//! backend'ов; общий конвейер может применять её для мониторинга в рантайме.

use crate::Nanos;

/// Накапливает статистику по последовательности `pts` одного потока.
#[derive(Debug, Clone, Default)]
pub struct StreamMonitor {
    count: u64,
    last_pts: Option<Nanos>,
    first_pts: Option<Nanos>,
    non_monotonic: u64,
    min_dt: Option<Nanos>,
    max_dt: Option<Nanos>,
    sum_dt: i128,
    sum_dt_sq: i128,
    n_dt: u64,
    /// Для аудио: сумма заявленных длительностей (по числу сэмплов).
    expected_span: Nanos,
    last_expected_dur: Nanos,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamStats {
    pub count: u64,
    pub non_monotonic: u64,
    pub mean_dt_ms: f64,
    pub min_dt_ms: f64,
    pub max_dt_ms: f64,
    /// Среднеквадратичное отклонение интервала между элементами.
    pub jitter_ms: f64,
    /// Аудио: (фактический span по pts) − (span по числу сэмплов), мс.
    /// Растёт со временем при дрейфе часов; около 0 при честных метках.
    pub drift_ms: Option<f64>,
}

impl StreamMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// `duration_ns` — длительность элемента по его содержимому (для аудио:
    /// frames/rate); для видео передавайте `None`.
    pub fn push(&mut self, pts: Nanos, duration_ns: Option<Nanos>) {
        self.count += 1;
        self.first_pts.get_or_insert(pts);
        if let Some(last) = self.last_pts {
            if pts <= last {
                self.non_monotonic += 1;
            } else {
                let dt = pts - last;
                self.min_dt = Some(self.min_dt.map_or(dt, |m| m.min(dt)));
                self.max_dt = Some(self.max_dt.map_or(dt, |m| m.max(dt)));
                self.sum_dt += dt as i128;
                self.sum_dt_sq += (dt as i128) * (dt as i128);
                self.n_dt += 1;
            }
        }
        if let Some(d) = duration_ns {
            // Длительность элемента N учитывается, когда приходит N+1.
            if self.last_pts.is_some() {
                self.expected_span += self.last_expected_dur;
            }
            self.last_expected_dur = d;
        }
        self.last_pts = Some(pts);
    }

    pub fn stats(&self) -> StreamStats {
        let ms = |ns: f64| ns / 1e6;
        let n = self.n_dt.max(1) as f64;
        let mean = self.sum_dt as f64 / n;
        let var = (self.sum_dt_sq as f64 / n - mean * mean).max(0.0);
        let drift_ms = match (self.first_pts, self.last_pts) {
            (Some(f), Some(l)) if self.expected_span > 0 => {
                Some(ms((l - f - self.expected_span) as f64))
            }
            _ => None,
        };
        StreamStats {
            count: self.count,
            non_monotonic: self.non_monotonic,
            mean_dt_ms: ms(mean),
            min_dt_ms: ms(self.min_dt.unwrap_or(0) as f64),
            max_dt_ms: ms(self.max_dt.unwrap_or(0) as f64),
            jitter_ms: ms(var.sqrt()),
            drift_ms,
        }
    }
}

/// Смещение «видео минус звук» для двух событий, произошедших одновременно
/// (например, вспышка и щелчок). Положительное значение — видео отстаёт.
pub fn av_offset_ms(video_event_pts: Nanos, audio_event_pts: Nanos) -> f64 {
    (video_event_pts - audio_event_pts) as f64 / 1e6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_video_has_low_jitter() {
        let mut m = StreamMonitor::new();
        for i in 0..100 {
            m.push(i * 16_666_667, None);
        }
        let s = m.stats();
        assert_eq!(s.non_monotonic, 0);
        assert!((s.mean_dt_ms - 16.666667).abs() < 1e-3);
        assert!(s.jitter_ms < 1e-3);
        assert_eq!(s.drift_ms, None);
    }

    #[test]
    fn detects_non_monotonic() {
        let mut m = StreamMonitor::new();
        for pts in [10, 20, 20, 15, 30] {
            m.push(pts, None);
        }
        assert_eq!(m.stats().non_monotonic, 2);
    }

    #[test]
    fn audio_without_drift_reports_zero() {
        let mut m = StreamMonitor::new();
        // 10 мс чанки ровно
        for i in 0..200 {
            m.push(i * 10_000_000, Some(10_000_000));
        }
        assert!(m.stats().drift_ms.unwrap().abs() < 1e-6);
    }

    #[test]
    fn audio_drift_is_visible() {
        let mut m = StreamMonitor::new();
        // метки уходят вперёд на 0.1 мс за чанк: часы быстрее сэмплов
        for i in 0..200 {
            m.push(i * 10_100_000, Some(10_000_000));
        }
        let d = m.stats().drift_ms.unwrap();
        assert!((d - 19.9).abs() < 0.1, "drift {d}");
    }

    #[test]
    fn offset_sign() {
        assert_eq!(av_offset_ms(50_000_000, 20_000_000), 30.0);
    }
}
