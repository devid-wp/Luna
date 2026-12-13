//! Живые тесты на настоящей Windows (интерактивная сессия, есть устройство вывода).
//! Все `#[ignore]`: запускать явно —
//!
//!     cargo test -p luna-capture-windows --test windows_live -- --ignored --test-threads=1 --nocapture
//!
//! Для звука нужен воспроизводимый сигнал: параллельно запустите
//! `luna-capture-wintest out.jsonl 60` (или любой плеер). Тесты проверяют
//! инварианты потоков; точность синхронизации — `scripts/win_sync_test.py`.
#![cfg(windows)]

use std::time::{Duration, Instant};

use luna_capture_api::{
    AudioRequest, CaptureBackend, CaptureRequest, StatusEvent, StreamMonitor, TimestampQuality,
    VideoRequest,
};
use luna_capture_windows::{WindowsBackend, WindowsOptions, WindowsTarget};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};

fn handle_count() -> u32 {
    let mut n = 0;
    // SAFETY: валидный указатель, псевдо-дескриптор текущего процесса.
    let _ = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    n
}

fn monitor_request(audio: bool) -> CaptureRequest {
    CaptureRequest {
        video: Some(VideoRequest::default()),
        audio: audio.then_some(AudioRequest::SystemMix),
    }
}

/// Монитор: кадры идут, метки монотонны, доля нативных меток выводится в лог.
#[test]
#[ignore = "нужна интерактивная сессия Windows"]
fn monitor_capture_monotonic() {
    let backend = WindowsBackend::new();
    let mut s = backend.start(monitor_request(false)).expect("start");
    let rx = s.take_video().unwrap();
    let mut mon = StreamMonitor::default();
    let (mut native, mut total) = (0u64, 0u64);
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Ok(f) = rx.recv_timeout(Duration::from_millis(500)) {
            mon.push(f.pts.pts_ns, None);
            total += 1;
            native += (f.pts.quality == TimestampQuality::Native) as u64;
            assert_eq!(f.stride as usize, f.width as usize * 4);
        }
    }
    let st = mon.stats();
    println!("кадров {total}, нативных меток {native}, статистика {st:?}");
    assert!(
        total > 0,
        "нет кадров (статичный экран тоже даёт первый кадр)"
    );
    assert_eq!(st.non_monotonic, 0, "метки видео не монотонны");
    s.stop();
}

/// Системный звук: чанки идут, метки монотонны, нет немонотонности.
/// Разрывы допустимы только как тишина (loopback молчит без воспроизведения).
#[test]
#[ignore = "нужно воспроизведение звука"]
fn system_audio_monotonic() {
    let backend = WindowsBackend::new();
    let mut s = backend
        .start(CaptureRequest {
            video: None,
            audio: Some(AudioRequest::SystemMix),
        })
        .expect("start");
    let info = s.info().audio.clone().expect("audio info");
    println!(
        "устройство {} {} Гц {} кан.",
        info.node_name, info.sample_rate, info.channels
    );
    let rx = s.take_audio().unwrap();
    let mut mon = StreamMonitor::default();
    let (mut n, mut gaps) = (0u64, 0u64);
    let end = Instant::now() + Duration::from_secs(8);
    while Instant::now() < end {
        if let Ok(c) = rx.recv_timeout(Duration::from_millis(500)) {
            mon.push(c.pts.pts_ns, Some(c.duration_ns()));
            n += 1;
            gaps += c.discontinuity as u64;
            assert_eq!(c.samples.len(), c.frames as usize * c.channels as usize);
        }
    }
    println!("чанков {n}, разрывов {gaps}, статистика {:?}", mon.stats());
    assert!(n > 0, "нет звука: запустите воспроизведение");
    assert_eq!(mon.stats().non_monotonic, 0);
    s.stop();
}

/// Старт/стоп 20 раз: счётчик дескрипторов процесса не должен расти.
#[test]
#[ignore = "нужна интерактивная сессия Windows"]
fn start_stop_does_not_leak_handles() {
    let backend = WindowsBackend::new();
    // Прогрев: первая сессия создаёт кеши рантайма.
    backend.start(monitor_request(true)).expect("warmup").stop();
    let before = handle_count();
    for _ in 0..20 {
        let s = backend.start(monitor_request(true)).expect("start");
        std::thread::sleep(Duration::from_millis(300));
        s.stop();
    }
    let after = handle_count();
    println!("дескрипторы: до {before}, после {after}");
    assert!(
        after <= before + 8,
        "утечка дескрипторов: {before} → {after}"
    );
}

/// Закрытие захватываемого окна или отключение источника → `Ended` в статусе.
/// Окно задаётся переменной `LUNA_TEST_HWND`; во время теста его нужно закрыть
/// вручную (или завершить процесс, владеющий окном) в течение 20 с.
#[test]
#[ignore = "ручной: нужен LUNA_TEST_HWND и закрытие окна"]
fn window_close_reports_ended() {
    let hwnd: isize = std::env::var("LUNA_TEST_HWND")
        .expect("задайте LUNA_TEST_HWND")
        .parse()
        .expect("число");
    let backend = WindowsBackend::with_options(WindowsOptions {
        target: WindowsTarget::Window(hwnd),
        audio_pts_offset_ns: 0,
    });
    let s = backend.start(monitor_request(false)).expect("start");
    println!("закройте окно {hwnd} в течение 20 с");
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if let Ok(StatusEvent::Ended { reason, .. }) =
            s.status().recv_timeout(Duration::from_millis(200))
        {
            println!("Ended: {reason}");
            return;
        }
    }
    panic!("событие Ended не получено");
}

/// Изменение размера окна: размеры кадров должны смениться. Окно задаётся
/// `LUNA_TEST_HWND`; во время теста его размер нужно изменить вручную.
#[test]
#[ignore = "ручной: нужен LUNA_TEST_HWND и изменение размера окна"]
fn window_resize_changes_frame_size() {
    let hwnd: isize = std::env::var("LUNA_TEST_HWND")
        .expect("задайте LUNA_TEST_HWND")
        .parse()
        .expect("число");
    let backend = WindowsBackend::with_options(WindowsOptions {
        target: WindowsTarget::Window(hwnd),
        audio_pts_offset_ns: 0,
    });
    let mut s = backend.start(monitor_request(false)).expect("start");
    let rx = s.take_video().unwrap();
    println!("измените размер окна {hwnd} в течение 20 с");
    let mut sizes = std::collections::BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if let Ok(f) = rx.recv_timeout(Duration::from_millis(200)) {
            sizes.insert((f.width, f.height));
        }
    }
    println!("размеры кадров: {sizes:?}");
    assert!(sizes.len() >= 2, "размер кадра не менялся");
}

/// Длительный захват (по умолчанию 10 минут, `LUNA_SOAK_SECS`): без немонотонности,
/// без сбросов, дрейф метки звука относительно числа сэмплов — в лог.
#[test]
#[ignore = "долгий: LUNA_SOAK_SECS (по умолчанию 600) и звук на фоне"]
fn soak() {
    let secs: u64 = std::env::var("LUNA_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    let backend = WindowsBackend::new();
    let mut s = backend.start(monitor_request(true)).expect("start");
    let vrx = s.take_video().unwrap();
    let arx = s.take_audio().unwrap();
    let (mut vm, mut am) = (StreamMonitor::default(), StreamMonitor::default());
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        while let Ok(f) = vrx.try_recv() {
            vm.push(f.pts.pts_ns, None);
        }
        while let Ok(c) = arx.try_recv() {
            am.push(c.pts.pts_ns, Some(c.duration_ns()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut dropped = 0;
    while let Ok(ev) = s.status().try_recv() {
        if let StatusEvent::Dropped { count, .. } = ev {
            dropped = dropped.max(count);
        }
    }
    println!(
        "видео {:?}\nзвук {:?}\nсбросов {dropped}",
        vm.stats(),
        am.stats()
    );
    assert_eq!(vm.stats().non_monotonic, 0);
    assert_eq!(am.stats().non_monotonic, 0);
    assert_eq!(dropped, 0, "потребитель не успевал");
}
