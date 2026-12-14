//! Живі тести на справжній Windows (інтерактивна сесія, є пристрій виведення).
//! Усі `#[ignore]`: запускати явно —
//!
//!     cargo test -p luna-capture-windows --test windows_live -- --ignored --test-threads=1 --nocapture
//!
//! Для звуку потрібен відтворюваний сигнал: паралельно запустіть
//! `luna-capture-wintest out.jsonl 60` (або будь-який плеєр). Тести перевіряють
//! інваріанти потоків; точність синхронізації — `scripts/win_sync_test.py`.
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
    // SAFETY: коректний вказівник, псевдодескриптор поточного процесу.
    let _ = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) };
    n
}

fn monitor_request(audio: bool) -> CaptureRequest {
    CaptureRequest {
        video: Some(VideoRequest::default()),
        audio: audio.then_some(AudioRequest::SystemMix),
    }
}

/// Монітор: кадри йдуть, мітки монотонні, частка нативних міток виводиться в журнал.
#[test]
#[ignore = "потрібна інтерактивна сесія Windows"]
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
    println!("кадрів {total}, нативних міток {native}, статистика {st:?}");
    assert!(
        total > 0,
        "немає кадрів (статичний екран теж дає перший кадр)"
    );
    assert_eq!(st.non_monotonic, 0, "мітки відео не монотонні");
    s.stop();
}

/// Системний звук: чанки йдуть, мітки монотонні, немонотонності немає.
/// Розриви допустимі лише як тиша (loopback мовчить без відтворення).
#[test]
#[ignore = "потрібне відтворення звуку"]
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
        "пристрій {} {} Гц {} кан.",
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
    println!("чанків {n}, розривів {gaps}, статистика {:?}", mon.stats());
    assert!(n > 0, "немає звуку: запустіть відтворення");
    assert_eq!(mon.stats().non_monotonic, 0);
    s.stop();
}

/// Запуск/зупинка 20 разів: лічильник дескрипторів процесу не повинен зростати.
#[test]
#[ignore = "потрібна інтерактивна сесія Windows"]
fn start_stop_does_not_leak_handles() {
    let backend = WindowsBackend::new();
    // Прогрів: перша сесія створює кеші рантайму.
    backend.start(monitor_request(true)).expect("warmup").stop();
    let before = handle_count();
    for _ in 0..20 {
        let s = backend.start(monitor_request(true)).expect("start");
        std::thread::sleep(Duration::from_millis(300));
        s.stop();
    }
    let after = handle_count();
    println!("дескриптори: до {before}, після {after}");
    assert!(
        after <= before + 8,
        "витік дескрипторів: {before} → {after}"
    );
}

/// Закриття захоплюваного вікна або відключення джерела → `Ended` у статусі.
/// Вікно задається змінною `LUNA_TEST_HWND`; під час тесту його треба закрити
/// вручну (або завершити процес, що володіє вікном) протягом 20 с.
#[test]
#[ignore = "ручний: потрібні LUNA_TEST_HWND і закриття вікна"]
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
    println!("закрийте вікно {hwnd} протягом 20 с");
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if let Ok(StatusEvent::Ended { reason, .. }) =
            s.status().recv_timeout(Duration::from_millis(200))
        {
            println!("Ended: {reason}");
            return;
        }
    }
    panic!("подію Ended не отримано");
}

/// Зміна розміру вікна: розміри кадрів мають змінитися. Вікно задається
/// `LUNA_TEST_HWND`; під час тесту його розмір треба змінити вручну.
#[test]
#[ignore = "ручний: потрібні LUNA_TEST_HWND і зміна розміру вікна"]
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
    println!("змініть розмір вікна {hwnd} протягом 20 с");
    let mut sizes = std::collections::BTreeSet::new();
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if let Ok(f) = rx.recv_timeout(Duration::from_millis(200)) {
            sizes.insert((f.width, f.height));
        }
    }
    println!("розміри кадрів: {sizes:?}");
    assert!(sizes.len() >= 2, "розмір кадру не змінювався");
}

/// Тривале захоплення (за замовчуванням 10 хвилин, `LUNA_SOAK_SECS`): без немонотонності,
/// без скидань, дрейф мітки звуку відносно кількості семплів — у журнал.
#[test]
#[ignore = "довгий: LUNA_SOAK_SECS (за замовчуванням 600) і звук на тлі"]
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
        "відео {:?}\nзвук {:?}\nскидань {dropped}",
        vm.stats(),
        am.stats()
    );
    assert_eq!(vm.stats().non_monotonic, 0);
    assert_eq!(am.stats().non_monotonic, 0);
    assert_eq!(dropped, 0, "споживач не встигав");
}
