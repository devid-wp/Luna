//! Источник эталонных событий для проверки синхронизации захвата.
//!
//! Раз в секунду:
//!  * окно на 100 мс становится серым (вспышка); момент, когда кадр реально
//!    показан, приходит из `wp_presentation` (`CLOCK_MONOTONIC`);
//!  * через 0,5 с — тон 1 кГц на 100 мс через PipeWire; момент излучения =
//!    время цикла графа + задержка до устройства (`pw_time.delay`), как у плееров.
//!
//! Пишет JSONL: {"t":"vflash","kind":"on|off","commit_ns":..,"present_ns":..}
//!              {"t":"atone","emit_ns":..,"graph_ns":..,"delay_ns":..}
//!
//! Использование: luna-capture-testsource OUT.jsonl [секунд, по умолчанию 12]

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use pipewire as pw;
use pw::{
    properties::properties,
    spa::{
        param::{
            ParamType,
            audio::{AudioFormat, AudioInfoRaw},
        },
        pod::Pod,
        utils::Direction,
    },
    stream::{StreamFlags, StreamRc},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::wp::presentation_time::client::{wp_presentation, wp_presentation_feedback};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

fn now_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    #[allow(clippy::unnecessary_cast)]
    {
        ts.tv_sec as i64 * 1_000_000_000 + ts.tv_nsec as i64
    }
}

fn sleep_until(t: i64) {
    loop {
        let d = t - now_ns();
        if d <= 0 {
            return;
        }
        thread::sleep(Duration::from_nanos((d as u64).min(2_000_000)));
    }
}

type Out = Arc<Mutex<File>>;

fn emit(out: &Out, line: String) {
    let mut f = out.lock().unwrap();
    let _ = writeln!(f, "{line}");
    let _ = f.flush();
}

// ---------------- Wayland ----------------

struct Surfaces {
    surface: wl_surface::WlSurface,
    black: Option<wl_buffer::WlBuffer>,
    gray: Option<wl_buffer::WlBuffer>,
    size: (i32, i32),
    ready: bool,
}

struct FeedbackData {
    kind: &'static str,
    commit_ns: i64,
}

struct App {
    shared: Arc<Mutex<Surfaces>>,
    shm: wl_shm::WlShm,
    pending: (i32, i32),
    out: Out,
    clock_id: Option<u32>,
}

fn make_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<App>,
    w: i32,
    h: i32,
    argb: u32,
) -> wl_buffer::WlBuffer {
    let size = (w * h * 4) as usize;
    let name = std::ffi::CString::new("luna-sync").unwrap();
    // SAFETY: стандартная последовательность memfd_create/ftruncate/mmap; fd передаём композитору.
    unsafe {
        let fd = libc::memfd_create(name.as_ptr(), 0);
        assert!(fd >= 0, "memfd_create");
        libc::ftruncate(fd, size as i64);
        let p = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        assert!(p != libc::MAP_FAILED, "mmap");
        std::slice::from_raw_parts_mut(p as *mut u32, size / 4).fill(argb);
        libc::munmap(p, size);
        let owned = OwnedFd::from_raw_fd(fd);
        let pool = shm.create_pool(owned.as_fd(), size as i32, qh, ());
        let buf = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, qh, ());
        pool.destroy();
        buf
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(App: ignore wl_compositor::WlCompositor);
delegate_noop!(App: ignore wl_shm::WlShm);
delegate_noop!(App: ignore wl_shm_pool::WlShmPool);
delegate_noop!(App: ignore wl_buffer::WlBuffer);
delegate_noop!(App: ignore wl_surface::WlSurface);

delegate_noop!(App: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for App {
    fn event(
        app: &mut Self,
        ls: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        e: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match e {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                ls.ack_configure(serial);
                let (w, h) = (
                    if width > 0 {
                        width as i32
                    } else {
                        app.pending.0
                    },
                    if height > 0 {
                        height as i32
                    } else {
                        app.pending.1
                    },
                );
                let black = make_buffer(&app.shm, qh, w, h, 0xFF00_0000);
                let gray = make_buffer(&app.shm, qh, w, h, 0xFF90_9090);
                let mut s = app.shared.lock().unwrap();
                s.surface.attach(Some(&black), 0, 0);
                s.surface.damage_buffer(0, 0, w, h);
                s.surface.commit();
                s.black = Some(black);
                s.gray = Some(gray);
                s.size = (w, h);
                s.ready = true;
            }
            zwlr_layer_surface_v1::Event::Closed => std::process::exit(1),
            _ => {}
        }
    }
}

impl Dispatch<wp_presentation::WpPresentation, ()> for App {
    fn event(
        app: &mut Self,
        _: &wp_presentation::WpPresentation,
        e: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = e {
            app.clock_id = Some(clk_id);
            emit(
                &app.out,
                format!(r#"{{"t":"info","presentation_clock_id":{clk_id}}}"#),
            );
        }
    }
}

impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, FeedbackData> for App {
    fn event(
        app: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        e: wp_presentation_feedback::Event,
        d: &FeedbackData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                let sec = ((tv_sec_hi as u64) << 32) | tv_sec_lo as u64;
                let present = sec as i64 * 1_000_000_000 + tv_nsec as i64;
                emit(
                    &app.out,
                    format!(
                        r#"{{"t":"vflash","kind":"{}","commit_ns":{},"present_ns":{},"refresh_ns":{}}}"#,
                        d.kind, d.commit_ns, present, refresh
                    ),
                );
            }
            wp_presentation_feedback::Event::Discarded => {
                emit(
                    &app.out,
                    format!(
                        r#"{{"t":"vdiscard","kind":"{}","commit_ns":{}}}"#,
                        d.kind, d.commit_ns
                    ),
                );
            }
            _ => {}
        }
    }
}

// ---------------- PipeWire tone ----------------

fn run_tone(out: Out, stop_at: i64) {
    pw::init();
    let ml = pw::main_loop::MainLoopRc::new(None).expect("loop");
    let ctx = pw::context::ContextRc::new(&ml, None).expect("ctx");
    let core = ctx.connect_rc(None).expect("core");
    let stream = StreamRc::new(
        core,
        "luna-sync-tone",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::NODE_LATENCY => "512/48000",
        },
    )
    .expect("stream");

    const RATE: u32 = 48_000;
    let (tx, rx) = mpsc::channel::<String>();
    let mut frame_clock: u64 = 0;
    let _l = stream
        .add_local_listener_with_user_data(())
        .process(move |stream, _| {
            let Some(mut buf) = stream.dequeue_buffer() else {
                return;
            };
            let req = buf.requested() as usize;
            let datas = buf.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let stride = 8usize; // f32 × 2 канала
            let max = d.as_raw().maxsize as usize / stride;
            let frames = if req > 0 { req.min(max) } else { max.min(512) };
            let Some(t) = stream.time().ok() else { return };
            let ns_per_tick = t.rate().num as f64 * 1e9 / t.rate().denom.max(1) as f64;
            let delay_ns = (t.delay() as f64 * ns_per_tick) as i64;
            if let Some(raw) = d.data() {
                for i in 0..frames {
                    let n = frame_clock + i as u64;
                    // период 1 с, тон на 100 мс, начиная с 0,5 с периода
                    let phase = (n % RATE as u64) as i64 - (RATE / 2) as i64;
                    let on = (0..(RATE / 10) as i64).contains(&phase);
                    let v = if on {
                        0.15 * (2.0 * std::f32::consts::PI * 1000.0 * (phase as f32) / RATE as f32)
                            .sin()
                    } else {
                        0.0
                    };
                    if phase == 0 {
                        let graph = t.now() + (i as i64 * 1_000_000_000 / RATE as i64);
                        let _ = tx.send(format!(
                            r#"{{"t":"atone","emit_ns":{},"graph_ns":{},"delay_ns":{}}}"#,
                            graph + delay_ns,
                            graph,
                            delay_ns
                        ));
                    }
                    let b = v.to_le_bytes();
                    let o = i * stride;
                    raw[o..o + 4].copy_from_slice(&b);
                    raw[o + 4..o + 8].copy_from_slice(&b);
                }
            }
            frame_clock += frames as u64;
            let c = d.chunk_mut();
            *c.offset_mut() = 0;
            *c.stride_mut() = stride as i32;
            *c.size_mut() = (frames * stride) as u32;
        })
        .register()
        .expect("listener");

    let mut want = AudioInfoRaw::new();
    want.set_format(AudioFormat::F32LE);
    want.set_rate(RATE);
    want.set_channels(2);
    let obj = pw::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: want.into(),
    };
    let bytes = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(obj),
    )
    .unwrap()
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&bytes).unwrap()];
    stream
        .connect(
            Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut params,
        )
        .expect("connect");

    let lp = ml.loop_();
    let mut queue: VecDeque<String> = VecDeque::new();
    while now_ns() < stop_at {
        lp.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
        queue.extend(rx.try_iter());
        while let Some(l) = queue.pop_front() {
            emit(&out, l);
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: luna-capture-testsource OUT.jsonl [seconds]");
    let seconds: i64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(12);
    let out: Out = Arc::new(Mutex::new(File::create(&path).expect("out")));
    let stop_at = now_ns() + seconds * 1_000_000_000;

    // Звук — в своём потоке.
    let tone_out = out.clone();
    thread::spawn(move || run_tone(tone_out, stop_at));

    // Окно.
    let conn = Connection::connect_to_env().expect("wayland");
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor =
        globals.bind(&qh, 1..=4, ()).expect("wl_compositor");
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).expect("wl_shm");
    let layer_shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = globals
        .bind(&qh, 1..=4, ())
        .expect("wlr-layer-shell недоступен у композитора");
    let presentation: wp_presentation::WpPresentation = globals
        .bind(&qh, 1..=1, ())
        .expect("wp_presentation (presentation-time) недоступен");

    let surface = compositor.create_surface(&qh, ());
    // Слой overlay: всегда на экране, не зависит от фокуса и рабочих пространств.
    let layer = layer_shell.get_layer_surface(
        &surface,
        None,
        zwlr_layer_shell_v1::Layer::Overlay,
        "luna-sync-source".into(),
        &qh,
        (),
    );
    layer.set_size(320, 200);
    layer.set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left);
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
    surface.commit();

    let shared = Arc::new(Mutex::new(Surfaces {
        surface: surface.clone(),
        black: None,
        gray: None,
        size: (0, 0),
        ready: false,
    }));
    let mut app = App {
        shared: shared.clone(),
        shm,
        pending: (320, 200),
        out: out.clone(),
        clock_id: None,
    };

    // Планировщик вспышек.
    {
        let (shared, qh, conn, presentation, out) = (
            shared.clone(),
            qh.clone(),
            conn.clone(),
            presentation.clone(),
            out.clone(),
        );
        thread::spawn(move || {
            while !shared.lock().unwrap().ready {
                thread::sleep(Duration::from_millis(20));
            }
            let t0 = now_ns() + 2_000_000_000;
            let mut k = 0i64;
            loop {
                let on_t = t0 + k * 1_000_000_000;
                if on_t + 200_000_000 > stop_at {
                    break;
                }
                for (t, kind) in [(on_t, "on"), (on_t + 100_000_000, "off")] {
                    sleep_until(t);
                    let s = shared.lock().unwrap();
                    let buf = if kind == "on" {
                        s.gray.as_ref()
                    } else {
                        s.black.as_ref()
                    }
                    .unwrap();
                    let commit_ns = now_ns();
                    presentation.feedback(
                        &s.surface,
                        &qh,
                        FeedbackData {
                            kind: if kind == "on" { "on" } else { "off" },
                            commit_ns,
                        },
                    );
                    s.surface.attach(Some(buf), 0, 0);
                    s.surface.damage_buffer(0, 0, s.size.0, s.size.1);
                    s.surface.commit();
                    drop(s);
                    let _ = conn.flush();
                }
                k += 1;
            }
            sleep_until(stop_at);
            emit(&out, r#"{"t":"end"}"#.to_string());
            std::process::exit(0);
        });
    }

    loop {
        queue.blocking_dispatch(&mut app).expect("dispatch");
    }
}
