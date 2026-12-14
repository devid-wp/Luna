//! Агреговані метрики медіаконвеєра. Лічильники лише накопичуються атомарно;
//! раз на секунду з них складається [`StatsSnapshot`]. Жодного запису на кожен кадр.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use luna_core::ParticipantId;
use luna_protocol::ViewerStats;

/// Лічильники одного вікна вимірювання (зазвичай 1 с). Час — у мікросекундах.
#[derive(Default)]
pub struct Counters {
    /// Кадри, що надійшли із захоплення.
    pub captured: AtomicU64,
    /// Відкинуті обмеженням частоти (надходять частіше, ніж кодуються).
    pub paced_out: AtomicU64,
    pub converted: AtomicU64,
    pub conversion_us: AtomicU64,
    /// Кадри, які кодувальник не встиг узяти: їх замінив свіжіший.
    pub stale: AtomicU64,
    /// Кадри, які кодувальник видав (без пропущених ним).
    pub encoded: AtomicU64,
    /// Кадри, які кодувальник пропустив, тримаючи бітрейт.
    pub encoder_skipped: AtomicU64,
    pub encode_us: AtomicU64,
    pub encode_us_max: AtomicU64,
    /// Від надходження кадру із захоплення до кінця кодування.
    pub capture_to_encode_us: AtomicU64,
    /// Відкинуті через повну чергу запису в WebRTC.
    pub send_dropped: AtomicU64,
    pub sent: AtomicU64,
    pub sent_bytes: AtomicU64,
    pub width: AtomicU32,
    pub height: AtomicU32,
}

impl Counters {
    pub fn add_time(sum: &AtomicU64, d: Duration) {
        sum.fetch_add(d.as_micros() as u64, Ordering::Relaxed);
    }

    pub fn max_time(max: &AtomicU64, d: Duration) {
        max.fetch_max(d.as_micros() as u64, Ordering::Relaxed);
    }
}

/// Зведення звітів браузерів учнів за останні секунди.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ViewersSummary {
    /// Скільки учнів надіслали свіжий звіт.
    pub reporting: usize,
    /// Частота показу кадрів (`requestVideoFrameCallback`): найменша й середня.
    pub render_fps_min: f64,
    pub render_fps_avg: f64,
    /// Частота декодування (`getStats().framesDecoded`), середня.
    pub decode_fps_avg: f64,
    /// Частка втрачених пакетів відео, %.
    pub packet_loss_percent: f64,
    /// Кадри, відкинуті браузером (`getVideoPlaybackQuality`), сума за звіт.
    pub frames_dropped: f64,
    pub jitter_ms_max: f64,
}

/// Знімок метрик за одне вікно.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatsSnapshot {
    pub window: Duration,
    pub capture_fps: f64,
    pub paced_out: u64,
    pub conversion_fps: f64,
    pub conversion_ms: f64,
    pub encoder_fps: f64,
    pub encoder_skipped: u64,
    pub encode_ms: f64,
    pub encode_ms_max: f64,
    pub capture_to_encode_ms: f64,
    pub stale_dropped: u64,
    pub send_fps: f64,
    pub send_dropped: u64,
    pub queue_depth: usize,
    pub bitrate_kbps: f64,
    pub size: Option<(u32, u32)>,
    pub viewers: ViewersSummary,
    /// Завантаження процесора всім процесом Luna, % одного ядра (лише Linux).
    pub cpu_percent: Option<f64>,
    /// Резидентна пам'ять процесу, МБ (лише Linux).
    pub rss_mb: Option<f64>,
}

impl Counters {
    /// Забирає накопичене за вікно `window` і обнуляє лічильники.
    pub fn take(&self, window: Duration, queue_depth: usize) -> StatsSnapshot {
        let t = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
        let secs = window.as_secs_f64().max(1e-3);
        let (captured, paced_out, converted, conversion_us) = (
            t(&self.captured),
            t(&self.paced_out),
            t(&self.converted),
            t(&self.conversion_us),
        );
        let (encoded, skipped, encode_us, encode_max) = (
            t(&self.encoded),
            t(&self.encoder_skipped),
            t(&self.encode_us),
            t(&self.encode_us_max),
        );
        let attempts = encoded + skipped;
        let c2e = t(&self.capture_to_encode_us);
        let (sent, sent_bytes) = (t(&self.sent), t(&self.sent_bytes));
        let avg_ms = |sum: u64, n: u64| {
            if n == 0 {
                0.0
            } else {
                sum as f64 / n as f64 / 1e3
            }
        };
        let (w, h) = (
            self.width.load(Ordering::Relaxed),
            self.height.load(Ordering::Relaxed),
        );
        StatsSnapshot {
            window,
            capture_fps: captured as f64 / secs,
            paced_out,
            conversion_fps: converted as f64 / secs,
            conversion_ms: avg_ms(conversion_us, converted),
            encoder_fps: encoded as f64 / secs,
            encoder_skipped: skipped,
            encode_ms: avg_ms(encode_us, attempts),
            encode_ms_max: encode_max as f64 / 1e3,
            capture_to_encode_ms: avg_ms(c2e, attempts),
            stale_dropped: t(&self.stale),
            send_fps: sent as f64 / secs,
            send_dropped: t(&self.send_dropped),
            queue_depth,
            bitrate_kbps: sent_bytes as f64 * 8.0 / secs / 1e3,
            size: (w > 0 && h > 0).then_some((w, h)),
            viewers: ViewersSummary::default(),
            cpu_percent: None,
            rss_mb: None,
        }
    }
}

/// Звіти браузерів: останній від кожного учня.
#[derive(Default)]
pub struct ViewerReports {
    reports: HashMap<ParticipantId, (ViewerStats, Instant)>,
}

/// Звіт старший за це не враховується (учень пішов або вкладка у фоні).
const REPORT_TTL: Duration = Duration::from_secs(6);

impl ViewerReports {
    pub fn insert(&mut self, id: ParticipantId, stats: ViewerStats) {
        self.reports.insert(id, (stats.sanitized(), Instant::now()));
    }

    pub fn remove(&mut self, id: &ParticipantId) {
        self.reports.remove(id);
    }

    pub fn clear(&mut self) {
        self.reports.clear();
    }

    pub fn summary(&mut self) -> ViewersSummary {
        self.reports.retain(|_, (_, at)| at.elapsed() < REPORT_TTL);
        let fresh: Vec<&ViewerStats> = self.reports.values().map(|(s, _)| s).collect();
        if fresh.is_empty() {
            return ViewersSummary::default();
        }
        let n = fresh.len() as f64;
        let lost: f64 = fresh.iter().map(|s| s.packets_lost).sum();
        let received: f64 = fresh.iter().map(|s| s.packets_received).sum();
        ViewersSummary {
            reporting: fresh.len(),
            render_fps_min: fresh
                .iter()
                .map(|s| s.render_fps)
                .fold(f64::INFINITY, f64::min),
            render_fps_avg: fresh.iter().map(|s| s.render_fps).sum::<f64>() / n,
            decode_fps_avg: fresh.iter().map(|s| s.decode_fps).sum::<f64>() / n,
            packet_loss_percent: if lost + received > 0.0 {
                lost / (lost + received) * 100.0
            } else {
                0.0
            },
            frames_dropped: fresh.iter().map(|s| s.frames_dropped).sum(),
            jitter_ms_max: fresh.iter().map(|s| s.jitter_ms).fold(0.0, f64::max),
        }
    }
}

/// Сумарний час процесора процесу (Linux, `/proc/self/stat`).
pub fn process_cpu_time() -> Option<Duration> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // Назва процесу в дужках може містити пробіли: поля рахуємо після «)».
    let rest = &stat[stat.rfind(')')? + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    // utime і stime — 14-те і 15-те поля (тут 12-те і 13-те після назви та стану).
    let ticks: u64 = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
    // USER_HZ у /proc — частина ABI Linux і дорівнює 100.
    Some(Duration::from_millis(ticks * 10))
}

/// Резидентна пам'ять процесу, МБ (Linux, `/proc/self/status`).
pub fn process_rss_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0)
}

impl std::fmt::Display for StatsSnapshot {
    /// Один рядок для журналу (для розробників).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (w, h) = self.size.unwrap_or((0, 0));
        write!(
            f,
            "{w}×{h} захоплення {:.1} к/с (обмеження частоти відкинуло {}), перетворення {:.1} к/с за {:.1} мс, \
             кодування {:.1} к/с за {:.1} мс (макс {:.1}, пропущено кодувальником {}), застарілих {}, \
             захоплення→кодування {:.1} мс, надіслано {:.1} к/с, черга {} (відкинуто {}), {:.0} кбіт/с",
            self.capture_fps,
            self.paced_out,
            self.conversion_fps,
            self.conversion_ms,
            self.encoder_fps,
            self.encode_ms,
            self.encode_ms_max,
            self.encoder_skipped,
            self.stale_dropped,
            self.capture_to_encode_ms,
            self.send_fps,
            self.queue_depth,
            self.send_dropped,
            self.bitrate_kbps,
        )?;
        if let Some(cpu) = self.cpu_percent {
            write!(f, ", процесор {cpu:.0}%")?;
        }
        if let Some(rss) = self.rss_mb {
            write!(f, ", пам'ять {rss:.0} МБ")?;
        }
        let v = &self.viewers;
        if v.reporting > 0 {
            write!(
                f,
                "; учні ({}): показ сер. {:.1} к/с (мін {:.1}), декодування {:.1} к/с, втрати {:.2}%, відкинуто браузером {:.0}, джитер до {:.0} мс",
                v.reporting,
                v.render_fps_avg,
                v.render_fps_min,
                v.decode_fps_avg,
                v.packet_loss_percent,
                v.frames_dropped,
                v.jitter_ms_max,
            )?;
        }
        Ok(())
    }
}
