//! Пробник нативного захоплення: запускає backend, друкує статистику
//! часових міток і (за бажанням) пише події в JSONL для аналізу.
//!
//! Вміст екрана не зберігається: за кадрами рахується лише частка
//! змінених точок сітки 64×64 — цього досить для перевірки синхронізації.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use luna_capture_api::{
    AudioRequest, CaptureBackend, CaptureRequest, FrameData, SourceFilter, StatusEvent,
    StreamMonitor, TimestampQuality, VideoRequest,
};
#[cfg(target_os = "linux")]
use luna_capture_linux::{LinuxBackend, clock_now_ns};
#[cfg(windows)]
use luna_capture_windows::{WindowsBackend, WindowsOptions, WindowsTarget, clock_now_ns};

/// Вікно-власник для системного діалогу вибору (лише Windows): `--picker`.
#[cfg(windows)]
fn console_hwnd() -> isize {
    // SAFETY: виклик без аргументів; у процесу без консолі поверне нульовий HWND.
    unsafe { windows::Win32::System::Console::GetConsoleWindow() }.0 as isize
}

#[cfg(target_os = "linux")]
fn make_backend(_opts: &Args) -> impl CaptureBackend {
    LinuxBackend::new()
}

#[cfg(windows)]
fn make_backend(opts: &Args) -> impl CaptureBackend {
    WindowsBackend::with_options(WindowsOptions {
        target: opts.win_target,
        audio_pts_offset_ns: opts.audio_offset_ns,
    })
}

struct Args {
    video: bool,
    audio: bool,
    seconds: u64,
    jsonl: Option<String>,
    sources: SourceFilter,
    tone_hz: Option<f64>,
    #[cfg(windows)]
    win_target: WindowsTarget,
    #[cfg(windows)]
    audio_offset_ns: i64,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        video: false,
        audio: false,
        seconds: 5,
        jsonl: None,
        sources: SourceFilter::default(),
        tone_hz: None,
        #[cfg(windows)]
        win_target: WindowsTarget::PrimaryMonitor,
        #[cfg(windows)]
        audio_offset_ns: 0,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--video" => a.video = true,
            "--audio" => a.audio = true,
            "--seconds" => {
                a.seconds = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--seconds N")?
            }
            "--jsonl" => a.jsonl = Some(it.next().ok_or("--jsonl PATH")?),
            "--tone-hz" => {
                a.tone_hz = Some(
                    it.next()
                        .and_then(|v| v.parse().ok())
                        .ok_or("--tone-hz F")?,
                )
            }
            #[cfg(windows)]
            "--primary" => a.win_target = WindowsTarget::PrimaryMonitor,
            #[cfg(windows)]
            "--picker" => {
                a.win_target = WindowsTarget::Picker {
                    owner: console_hwnd(),
                }
            }
            #[cfg(windows)]
            "--hwnd" => {
                a.win_target =
                    WindowsTarget::Window(it.next().and_then(|v| v.parse().ok()).ok_or("--hwnd N")?)
            }
            #[cfg(windows)]
            "--audio-offset-ms" => {
                let ms: f64 = it
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--audio-offset-ms F")?;
                a.audio_offset_ns = (ms * 1e6) as i64;
            }
            "--monitors-only" => {
                a.sources = SourceFilter {
                    monitors: true,
                    windows: false,
                }
            }
            "--windows-only" => {
                a.sources = SourceFilter {
                    monitors: false,
                    windows: true,
                }
            }
            "-h" | "--help" => {
                return Err("luna-capture-probe [--video] [--audio] [--seconds N] [--jsonl PATH] [--tone-hz F] [--monitors-only|--windows-only]".into());
            }
            other => return Err(format!("невідомий аргумент {other}")),
        }
    }
    if !a.video && !a.audio {
        return Err("потрібен --video та/або --audio".into());
    }
    Ok(a)
}

/// Амплітуда складової `freq` у каналі 0 чанка (Goertzel). Самі семпли
/// нікуди не записуються — у журнал іде лише це число.
fn tone_amplitude(samples: &[f32], channels: usize, rate: u32, freq: f64) -> f64 {
    let n = samples.len() / channels.max(1);
    if n == 0 {
        return 0.0;
    }
    let w = 2.0 * std::f64::consts::PI * freq / rate as f64;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for i in 0..n {
        let s0 = samples[i * channels] as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    2.0 * power.max(0.0).sqrt() / n as f64
}

type Log = Arc<Mutex<Option<BufWriter<File>>>>;

fn log_line(log: &Log, line: String) {
    if let Some(w) = log.lock().unwrap().as_mut() {
        let _ = writeln!(w, "{line}");
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let log: Log = Arc::new(Mutex::new(
        args.jsonl
            .as_ref()
            .map(|p| BufWriter::new(File::create(p).expect("jsonl"))),
    ));

    let request = CaptureRequest {
        video: args.video.then(|| VideoRequest {
            sources: args.sources,
            ..Default::default()
        }),
        audio: args.audio.then_some(AudioRequest::SystemMix),
    };
    let backend = make_backend(&args);
    println!(
        "backend: {} — {}",
        backend.info().id,
        backend.info().description
    );
    if args.video {
        println!(
            "→ джерело обирається за режимом платформи (Linux: діалог порталу; Windows: див. --primary/--picker/--hwnd)"
        );
    }
    let mut session = match backend.start(request) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ПОМИЛКА запуску: {e}");
            std::process::exit(1);
        }
    };
    println!("годинник: {:?}", session.info().clock);
    if let Some(v) = &session.info().video {
        println!("відео: {:?} {:?}", v.kind, v.size);
    }
    if let Some(a) = &session.info().audio {
        println!(
            "звук: вузол «{}» ({}) {} Гц, {} кан.",
            a.node_name, a.description, a.sample_rate, a.channels
        );
        match a.output_latency_ns {
            Some(l) => println!(
                "затримка виведення пристрою (додана до pts звуку): {:.1} мс",
                l as f64 / 1e6
            ),
            None => println!("затримка виведення пристрою: невідома, компенсації немає"),
        }
    }

    let deadline = Instant::now() + Duration::from_secs(args.seconds);
    let mut joins = Vec::new();

    if let Some(rx) = session.take_video() {
        let log = log.clone();
        joins.push(thread::spawn(move || {
            let mut mon = StreamMonitor::new();
            let (mut native, mut derived, mut arrival_q) = (0u64, 0u64, 0u64);
            let (mut lat_min, mut lat_max, mut lat_sum) = (i64::MAX, i64::MIN, 0i64);
            let mut prev: Option<Vec<u8>> = None;
            let mut size = (0, 0);
            while Instant::now() < deadline {
                let Ok(f) = rx.recv_timeout(Duration::from_millis(200)) else { continue };
                let arrival = clock_now_ns();
                mon.push(f.pts.pts_ns, None);
                match f.pts.quality {
                    TimestampQuality::Native => native += 1,
                    TimestampQuality::Derived => derived += 1,
                    TimestampQuality::Arrival => arrival_q += 1,
                }
                let lat = arrival - f.pts.pts_ns;
                lat_min = lat_min.min(lat);
                lat_max = lat_max.max(lat);
                lat_sum += lat;
                size = (f.width, f.height);
                let FrameData::Cpu(px) = &f.data else { continue };
                // сітка 64×64: лише числа, не вміст
                let (w, h, stride) = (f.width as usize, f.height as usize, f.stride as usize);
                let mut sample = Vec::with_capacity(64 * 64 * 4);
                for gy in 0..64 {
                    let y = gy * h / 64;
                    for gx in 0..64 {
                        let x = gx * w / 64;
                        let o = y * stride + x * 4;
                        sample.extend_from_slice(&px[o..o + 4]);
                    }
                }
                let changed = prev.as_ref().map_or(0.0, |p| {
                    let n = sample.as_chunks::<4>().0.iter().zip(p.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
                    n as f64 / 4096.0
                });
                prev = Some(sample);
                log_line(&log, format!(
                    r#"{{"t":"v","pts":{},"arrival":{},"q":"{:?}","seq":{},"w":{},"h":{},"changed":{:.4}}}"#,
                    f.pts.pts_ns, arrival, f.pts.quality, f.seq, f.width, f.height, changed
                ));
            }
            let s = mon.stats();
            println!("\n== ВІДЕО {}×{} ==", size.0, size.1);
            println!("кадрів: {}  (native {native} / derived {derived} / arrival {arrival_q})", s.count);
            if s.count > 0 {
                let fps = if s.mean_dt_ms > 0.0 { 1000.0 / s.mean_dt_ms } else { 0.0 };
                println!("інтервал: середн. {:.2} мс (~{fps:.1} к/с), мін {:.2}, макс {:.2}, джитер {:.2} мс", s.mean_dt_ms, s.min_dt_ms, s.max_dt_ms, s.jitter_ms);
                println!("немонотонних міток: {}", s.non_monotonic);
                println!("затримка pts→приймання: мін {:.2} мс, середн. {:.2} мс, макс {:.2} мс", lat_min as f64 / 1e6, lat_sum as f64 / s.count as f64 / 1e6, lat_max as f64 / 1e6);
            }
        }));
    }

    if let Some(rx) = session.take_audio() {
        let log = log.clone();
        let tone_hz = args.tone_hz;
        joins.push(thread::spawn(move || {
            let mut mon = StreamMonitor::new();
            let (mut native, mut derived, mut arrival_q, mut disc) = (0u64, 0u64, 0u64, 0u64);
            let (mut lat_min, mut lat_max, mut lat_sum) = (i64::MAX, i64::MIN, 0i64);
            let mut peak_all = 0f32;
            let mut rate = 0;
            while Instant::now() < deadline {
                let Ok(c) = rx.recv_timeout(Duration::from_millis(200)) else { continue };
                let arrival = clock_now_ns();
                mon.push(c.pts.pts_ns, Some(c.duration_ns()));
                match c.pts.quality {
                    TimestampQuality::Native => native += 1,
                    TimestampQuality::Derived => derived += 1,
                    TimestampQuality::Arrival => arrival_q += 1,
                }
                disc += c.discontinuity as u64;
                // затримка до кінця чанка: arrival − (pts + тривалість)
                let lat = arrival - (c.pts.pts_ns + c.duration_ns());
                lat_min = lat_min.min(lat);
                lat_max = lat_max.max(lat);
                lat_sum += lat;
                rate = c.sample_rate;
                let peak = c.samples.iter().fold(0f32, |m, s| m.max(s.abs()));
                let rms = (c.samples.iter().map(|s| s * s).sum::<f32>() / c.samples.len().max(1) as f32).sqrt();
                peak_all = peak_all.max(peak);
                let tone = tone_hz.map_or(0.0, |f| tone_amplitude(&c.samples, c.channels as usize, c.sample_rate, f));
                log_line(&log, format!(
                    r#"{{"t":"a","pts":{},"arrival":{},"q":"{:?}","seq":{},"frames":{},"rate":{},"rms":{:.5},"peak":{:.5},"tone":{:.5}}}"#,
                    c.pts.pts_ns, arrival, c.pts.quality, c.seq, c.frames, c.sample_rate, rms, peak, tone
                ));
            }
            let s = mon.stats();
            println!("\n== ЗВУК {rate} Гц ==");
            println!("чанків: {}  (native {native} / derived {derived} / arrival {arrival_q}), розривів: {disc}", s.count);
            if s.count > 0 {
                println!("інтервал: середн. {:.2} мс, мін {:.2}, макс {:.2}, джитер {:.3} мс", s.mean_dt_ms, s.min_dt_ms, s.max_dt_ms, s.jitter_ms);
                println!("немонотонних міток: {}", s.non_monotonic);
                println!("дрейф pts відносно кількості семплів: {:+.3} мс", s.drift_ms.unwrap_or(0.0));
                println!("приймання − (pts+трив.) (<0 — момент відтворення в майбутньому): мін {:.2} мс, середн. {:.2} мс, макс {:.2} мс", lat_min as f64 / 1e6, lat_sum as f64 / s.count as f64 / 1e6, lat_max as f64 / 1e6);
                println!("піковий рівень за сесію: {peak_all:.4}");
            }
        }));
    }

    while Instant::now() < deadline {
        if let Ok(ev) = session.status().recv_timeout(Duration::from_millis(100)) {
            match ev {
                StatusEvent::Dropped { stream, count } => {
                    println!("! {stream:?}: скинуто {count}")
                }
                StatusEvent::Ended { stream, reason } => {
                    println!("! {stream:?} завершено: {reason}");
                }
                _ => {}
            }
        }
    }
    for j in joins {
        let _ = j.join();
    }
    session.stop();
    if let Some(w) = log.lock().unwrap().as_mut() {
        let _ = w.flush();
    }
}
