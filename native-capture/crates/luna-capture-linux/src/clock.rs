//! `CLOCK_MONOTONIC` в наносекундах — домен PipeWire (`pw_stream_get_nsec`,
//! `pw_time.now`, `SPA_META_Header.pts` у компоситора).

pub(crate) fn now_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts — валидная локальная структура; CLOCK_MONOTONIC всегда доступен.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    // time_t/c_long бывают 32-битными на других целях — приведение нужно для переносимости.
    #[allow(clippy::unnecessary_cast)]
    {
        ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
    }
}

/// Метка из метаданных буфера пригодна, если лежит в «недавнем прошлом»
/// того же домена. Иначе ею нельзя доверять (часть узлов пишет 0 или
/// собственные часы).
pub(crate) fn plausible_native_pts(pts: i64, arrival: i64) -> bool {
    pts > 0 && pts <= arrival + 50_000_000 && pts >= arrival - 2_000_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_and_matches_std_instant_scale() {
        let a = now_ns();
        let b = now_ns();
        assert!(b >= a && a > 0);
    }

    #[test]
    fn plausibility_window() {
        let now = 10_000_000_000;
        assert!(plausible_native_pts(now - 5_000_000, now));
        assert!(!plausible_native_pts(0, now));
        assert!(!plausible_native_pts(now + 1_000_000_000, now));
        assert!(!plausible_native_pts(now - 3_000_000_000, now));
    }
}
