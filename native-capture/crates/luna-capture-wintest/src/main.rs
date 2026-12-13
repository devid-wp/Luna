//! Тестовый источник для проверки захвата на Windows (на других ОС — заглушка).
//!
//! Раз в секунду на 100 мс меняет цвет окна 320×200 в левом верхнем углу
//! (поверх всех окон) и играет тон 1 кГц (амплитуда 0,15, 100 мс) через WASAPI.
//! В журнал JSONL пишет моменты в домене QPC (наносекунды) — те же, что в
//! `ClockDomain::WindowsQpc`.
//!
//! ВАЖНО: это ПРОГРАММНЫЕ эталонные времена, а не физическое измерение.
//! * Видео: `commit_ns` — перед отрисовкой, `flush_ns` — после `DwmFlush`
//!   (композитор обработал кадр; до фотонов на панели остаётся ещё задержка
//!   вывода дисплея, она здесь НЕ измеряется).
//! * Звук: `write_ns` — момент записи в буфер; `padding_frames` — сколько уже
//!   стоит в очереди; `stream_latency_ns` — `GetStreamLatency`. Оценка
//!   излучения = `write_ns + padding/rate + stream_latency`; задержки самого
//!   устройства (Bluetooth, USB, ЦАП) она может не включать.
//!
//! Режим `--coincident`: вспышка и тон стартуют в один логический момент —
//! для физического измерения (см. docs/WINDOWS_PLAN.md, раздел 6).
//!
//! Использование: `luna-capture-wintest OUT.jsonl [секунд] [--coincident]`

#[cfg(not(windows))]
fn main() {
    eprintln!("luna-capture-wintest работает только на Windows");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    imp::main();
}

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::Graphics::Gdi::{
        BLACK_BRUSH, CreateSolidBrush, GetStockObject, HBRUSH, InvalidateRect, UpdateWindow,
    };
    use windows::Win32::Media::Audio::{
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, IAudioClient,
        IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole,
        eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GCLP_HBRBACKGROUND, HWND_TOPMOST, MSG,
        PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
        SetClassLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WNDCLASSW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows::core::w;

    const TONE_HZ: f64 = 1000.0;
    const TONE_AMP: f32 = 0.15;
    const BURST_NS: i64 = 100_000_000;
    const PERIOD_NS: i64 = 1_000_000_000;

    fn qpc_ns() -> i64 {
        static F: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
        let f = *F.get_or_init(|| {
            let mut f = 0i64;
            // SAFETY: валидный указатель.
            let _ = unsafe { QueryPerformanceFrequency(&mut f) };
            f.max(1)
        });
        let mut c = 0i64;
        // SAFETY: валидный указатель.
        let _ = unsafe { QueryPerformanceCounter(&mut c) };
        (c as i128 * 1_000_000_000 / f as i128) as i64
    }

    type Log = Arc<Mutex<BufWriter<File>>>;

    fn log(l: &Log, line: String) {
        if let Ok(mut w) = l.lock() {
            let _ = writeln!(w, "{line}");
        }
    }

    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: стандартная обработка по умолчанию.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    pub fn main() {
        let mut args = std::env::args().skip(1);
        let out = args.next().unwrap_or_else(|| {
            eprintln!("использование: luna-capture-wintest OUT.jsonl [секунд] [--coincident]");
            std::process::exit(2);
        });
        let mut secs = 12u64;
        let mut coincident = false;
        for a in args {
            if a == "--coincident" {
                coincident = true;
            } else if let Ok(s) = a.parse() {
                secs = s;
            }
        }
        let log_w: Log = Arc::new(Mutex::new(BufWriter::new(
            File::create(&out).expect("jsonl"),
        )));
        log(
            &log_w,
            format!(
                r#"{{"t":"info","clock":"qpc","coincident":{coincident},"note":"программные эталонные времена, не физические"}}"#
            ),
        );
        let stop = Arc::new(AtomicBool::new(false));
        // Тон: смещение 0,5 с относительно вспышки, либо совпадает (физический режим).
        let phase = if coincident { 0 } else { PERIOD_NS / 2 };
        let t0 = qpc_ns() + 1_500_000_000; // даём окну и аудио подняться
        let audio = {
            let (l, s) = (Arc::clone(&log_w), Arc::clone(&stop));
            thread::spawn(move || audio_thread(l, s, t0, phase))
        };

        // SAFETY: Win32 GUI в главном потоке; все дескрипторы живут до выхода.
        unsafe {
            let hinst = GetModuleHandleW(None).expect("module");
            let dark: HBRUSH = HBRUSH(GetStockObject(BLACK_BRUSH).0);
            let light: HBRUSH = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x0090_9090));
            let class = w!("LunaCaptureWinTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                hbrBackground: dark,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("luna wintest"),
                WS_POPUP,
                0,
                0,
                320,
                200,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .expect("window");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 320, 200, SWP_NOACTIVATE);
            log(
                &log_w,
                format!(r#"{{"t":"window","hwnd":{}}}"#, hwnd.0 as isize),
            );

            let end = t0 + secs as i64 * 1_000_000_000;
            let mut next = t0;
            let mut off_at: Option<i64> = None;
            let mut msg = MSG::default();
            loop {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let now = qpc_ns();
                if now >= end + 1_000_000_000 {
                    break;
                }
                let paint = |brush: HBRUSH| -> (i64, i64) {
                    let commit = qpc_ns();
                    SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush.0 as isize);
                    let _ = InvalidateRect(Some(hwnd), None, true);
                    let _ = UpdateWindow(hwnd);
                    let _ = DwmFlush();
                    (commit, qpc_ns())
                };
                if off_at.is_none() && now >= next && next < end {
                    let (c, f) = paint(light);
                    log(
                        &log_w,
                        format!(r#"{{"t":"vflash","kind":"on","commit_ns":{c},"flush_ns":{f}}}"#),
                    );
                    off_at = Some(next + BURST_NS);
                    next += PERIOD_NS;
                }
                if let Some(t) = off_at
                    && now >= t
                {
                    let (c, f) = paint(dark);
                    log(
                        &log_w,
                        format!(r#"{{"t":"vflash","kind":"off","commit_ns":{c},"flush_ns":{f}}}"#),
                    );
                    off_at = None;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        stop.store(true, Ordering::Release);
        let _ = audio.join();
        log(&log_w, r#"{"t":"end"}"#.to_string());
        if let Ok(mut w) = log_w.lock() {
            let _ = w.flush();
        }
    }

    fn audio_thread(l: Log, stop: Arc<AtomicBool>, t0: i64, phase: i64) {
        // SAFETY: COM/WASAPI в собственном потоке; все указатели — локальные.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).expect("enumerator");
            let dev = en
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .expect("render endpoint");
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).expect("activate");
            let wf: *mut WAVEFORMATEX = client.GetMixFormat().expect("mix format");
            let (rate, ch, bits) = {
                let f = std::ptr::read_unaligned(wf);
                (f.nSamplesPerSec, f.nChannels as usize, f.wBitsPerSample)
            };
            if bits != 32 {
                // Микс почти всегда float32; иное — не поддержано тестовым источником.
                eprintln!("формат микширования {bits} бит не поддержан тестовым источником");
                CoTaskMemFree(Some(wf as *const _));
                return;
            }
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    0,
                    0,
                    wf,
                    None,
                )
                .expect("initialize render");
            CoTaskMemFree(Some(wf as *const _));
            let ev = CreateEventW(None, false, false, None).expect("event");
            client.SetEventHandle(ev).expect("event handle");
            let render: IAudioRenderClient = client.GetService().expect("render service");
            let total = client.GetBufferSize().expect("buffer size");
            let latency_ns = client.GetStreamLatency().map(|v| v * 100).unwrap_or(-1);
            log(
                &l,
                format!(
                    r#"{{"t":"audio_info","rate":{rate},"channels":{ch},"buffer_frames":{total},"stream_latency_ns":{latency_ns}}}"#
                ),
            );
            client.Start().expect("start");
            let mut in_burst = false;
            while !stop.load(Ordering::Acquire) {
                WaitForSingleObject(ev, 100);
                let Ok(pad) = client.GetCurrentPadding() else {
                    break;
                };
                let free = total.saturating_sub(pad);
                if free == 0 {
                    continue;
                }
                let Ok(p) = render.GetBuffer(free) else {
                    continue;
                };
                let buf = std::slice::from_raw_parts_mut(p as *mut f32, free as usize * ch);
                let write_ns = qpc_ns();
                for i in 0..free as usize {
                    // Момент выхода кадра из очереди по модели «очередь + задержка потока».
                    let emit = write_ns
                        + (pad as i64 + i as i64) * 1_000_000_000 / rate as i64
                        + latency_ns.max(0);
                    let rel = emit - t0 - phase;
                    let on = rel >= 0 && rel.rem_euclid(PERIOD_NS) < BURST_NS;
                    let v = if on {
                        let sec = (emit - t0) as f64 / 1e9;
                        (TONE_AMP as f64 * (2.0 * std::f64::consts::PI * TONE_HZ * sec).sin())
                            as f32
                    } else {
                        0.0
                    };
                    for c in 0..ch {
                        buf[i * ch + c] = v;
                    }
                    if on != in_burst {
                        in_burst = on;
                        if on {
                            log(
                                &l,
                                format!(
                                    r#"{{"t":"atone","write_ns":{write_ns},"padding_frames":{pad},"frame_index":{i},"rate":{rate},"stream_latency_ns":{latency_ns},"emit_est_ns":{emit}}}"#
                                ),
                            );
                        }
                    }
                }
                let _ = render.ReleaseBuffer(free, 0);
            }
            let _ = client.Stop();
        }
    }
}
