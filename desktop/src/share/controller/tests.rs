//! Тести на фейковому backend'і: справжнього захоплення тут немає.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SendError, Sender, SyncSender, TrySendError};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use luna_capture_api::{
    AudioSourceInfo, ClockDomain, FrameData, PixelFormat, SessionHandle, SessionInfo, Timestamp,
    TimestampQuality, VideoFrame, VideoSourceInfo,
};

use super::*;
use luna_media::Broadcast;
use luna_media::NullBroadcast;

#[derive(Default)]
struct Counters {
    /// Скільки разів відкривався системний вибір джерела (виклики `start`).
    starts: AtomicUsize,
    stops: AtomicUsize,
    /// Живі сесії захоплення.
    live: AtomicUsize,
    max_live: AtomicUsize,
    /// Живі сесії плюс запуски, що ще тривають (відкритий діалог).
    busy: AtomicUsize,
    max_busy: AtomicUsize,
}

impl Counters {
    fn enter(&self) {
        let busy = self.busy.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_busy.fetch_max(busy, Ordering::SeqCst);
    }
    fn leave(&self) {
        self.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

struct FakeHandle {
    c: Arc<Counters>,
    stopped: bool,
}

impl SessionHandle for FakeHandle {
    fn stop(&mut self) {
        // Drop теж зупиняє, тож рахуємо лише перший виклик цієї сесії.
        if !std::mem::replace(&mut self.stopped, true) {
            self.c.live.fetch_sub(1, Ordering::SeqCst);
            self.c.stops.fetch_add(1, Ordering::SeqCst);
            self.c.leave();
        }
    }
}

/// Що фейк робить на черговому `start`.
#[derive(Clone, Copy)]
enum Plan {
    Succeed,
    Fail(fn() -> CaptureError),
}

/// Канали, якими фейк «живить» одну сесію.
struct Feed {
    frames: SyncSender<VideoFrame>,
    status: Sender<StatusEvent>,
}

struct Fake {
    c: Arc<Counters>,
    /// Сценарії для наступних `start`; коли черга порожня — успіх.
    plans: Mutex<VecDeque<Plan>>,
    /// Блокує `start`, імітуючи відкритий системний діалог.
    gate: (Mutex<bool>, Condvar),
    /// Канали кожної створеної сесії, по порядку.
    feeds: Mutex<Vec<Feed>>,
}

fn frame() -> VideoFrame {
    VideoFrame {
        pts: Timestamp {
            pts_ns: 0,
            quality: TimestampQuality::Arrival,
        },
        seq: 0,
        width: 4,
        height: 2,
        stride: 16,
        format: PixelFormat::Bgrx,
        data: FrameData::Cpu(vec![0; 32]),
    }
}

impl Fake {
    fn new(plan: Plan, gated: bool) -> Arc<Self> {
        Self::with_plans([plan], gated)
    }

    fn with_plans(plans: impl IntoIterator<Item = Plan>, gated: bool) -> Arc<Self> {
        Arc::new(Self {
            c: Arc::default(),
            plans: Mutex::new(plans.into_iter().collect()),
            gate: (Mutex::new(!gated), Condvar::new()),
            feeds: Mutex::new(Vec::new()),
        })
    }

    fn release(&self) {
        *self.gate.0.lock().unwrap() = true;
        self.gate.1.notify_all();
    }

    fn sessions(&self) -> usize {
        self.feeds.lock().unwrap().len()
    }

    /// Чи закрито всі канали сесії номер `n` (з нуля) з боку Luna.
    fn feed_closed(&self, n: usize) -> bool {
        let feeds = self.feeds.lock().unwrap();
        let f = &feeds[n];
        matches!(
            f.frames.try_send(frame()),
            Err(TrySendError::Disconnected(_))
        ) && matches!(
            f.status.send(StatusEvent::Dropped {
                stream: StreamKind::Video,
                count: 0
            }),
            Err(SendError(_))
        )
    }

    fn send_frame(&self) {
        let feeds = self.feeds.lock().unwrap();
        let _ = feeds.last().expect("сесії немає").frames.try_send(frame());
    }

    fn send_status(&self, e: StatusEvent) {
        let feeds = self.feeds.lock().unwrap();
        feeds.last().expect("сесії немає").status.send(e).unwrap();
    }
}

impl CaptureProvider for Fake {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            video_monitor: true,
            video_window: true,
            system_audio: true,
            ..Capabilities::default()
        }
    }

    fn start(
        &self,
        request: CaptureRequest,
        _ctx: StartContext,
    ) -> Result<CaptureSession, CaptureError> {
        self.c.starts.fetch_add(1, Ordering::SeqCst);
        self.c.enter();
        {
            let (m, cv) = &self.gate;
            let _g = cv.wait_while(m.lock().unwrap(), |open| !*open).unwrap();
        }
        let plan = self
            .plans
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Plan::Succeed);
        if let Plan::Fail(f) = plan {
            self.c.leave();
            return Err(f());
        }
        let live = self.c.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.c.max_live.fetch_max(live, Ordering::SeqCst);
        let (vtx, vrx) = mpsc::sync_channel(4);
        let (stx, srx) = mpsc::channel();
        self.feeds.lock().unwrap().push(Feed {
            frames: vtx,
            status: stx,
        });
        Ok(CaptureSession::new(
            Some(vrx),
            None,
            srx,
            Box::new(FakeHandle {
                c: self.c.clone(),
                stopped: false,
            }),
            SessionInfo {
                clock: ClockDomain::LinuxMonotonic,
                video: Some(VideoSourceInfo {
                    kind: SourceKind::Monitor,
                    size: Some((4, 2)),
                }),
                audio: request.audio.map(|_| AudioSourceInfo {
                    node_name: "sink".into(),
                    description: "sink".into(),
                    sample_rate: 48000,
                    channels: 2,
                    output_latency_ns: None,
                }),
            },
        ))
    }
}

struct Harness {
    ctl: ShareController,
    fake: Arc<Fake>,
    views: Arc<Mutex<Vec<ShareView>>>,
    rt: tokio::runtime::Runtime,
}

/// Записує, що контролер повідомляв медіаконвеєру, у порядку виклику.
#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<String>>,
}

impl Recorder {
    fn log(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl luna_media::MediaSink for Recorder {
    fn video(&self, _frame: &VideoFrame) {}
    fn audio(&self, _chunk: &luna_capture_api::AudioChunk) {}
}

impl Broadcast for Recorder {
    fn go_live(&self, audio: bool, profile: VideoProfile) {
        let call = match profile {
            VideoProfile::Full => format!("go_live({audio})"),
            VideoProfile::Economy => format!("go_live({audio}, 720p)"),
        };
        self.calls.lock().unwrap().push(call);
    }
    fn audio_lost(&self) {
        self.calls.lock().unwrap().push("audio_lost".into());
    }
    fn source_lost(&self) {
        self.calls.lock().unwrap().push("source_lost".into());
    }
    fn stop(&self) {
        self.calls.lock().unwrap().push("stop".into());
    }
    fn viewers(&self) -> usize {
        3
    }
}

fn harness(plan: Plan, gated: bool) -> Harness {
    harness_with(plan, gated, Arc::new(NullBroadcast))
}

fn harness_with(plan: Plan, gated: bool, broadcast: Arc<dyn Broadcast>) -> Harness {
    harness_full(Fake::new(plan, gated), broadcast)
}

fn harness_full(fake: Arc<Fake>, broadcast: Arc<dyn Broadcast>) -> Harness {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let views = Arc::new(Mutex::new(Vec::new()));
    let v = views.clone();
    let ctl = ShareController::new(
        rt.handle().clone(),
        fake.clone(),
        broadcast,
        Publish {
            view: Arc::new(move |view| v.lock().unwrap().push(view)),
            preview: Arc::new(|_| {}),
        },
    );
    Harness {
        ctl,
        fake,
        views,
        rt,
    }
}

fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("не дочекались: {what}");
}

fn start(h: &Harness) {
    h.ctl.open();
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Full,
        StartContext::default(),
    );
}

#[test]
fn full_lifecycle_with_preview_live_and_stop() {
    let h = harness(Plan::Succeed, false);
    start(&h);
    wait_for("Preparing з сесією", || {
        h.fake.c.live.load(Ordering::SeqCst) == 1
    });
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    h.ctl.go_live();
    assert_eq!(h.ctl.state(), ShareState::Live);
    {
        let views = h.views.lock().unwrap();
        let live = views.iter().rev().find(|v| v.stage == Stage::Live).unwrap();
        assert_eq!(live.source, "Весь екран · 4×2");
        assert_eq!(live.audio_status, "Системний звук: увімкнено");
        assert!(!live.can_pause, "паузу API не підтримує");
    }
    h.ctl.stop();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(h.fake.c.stops.load(Ordering::SeqCst), 1);
    assert_eq!(h.fake.c.live.load(Ordering::SeqCst), 0);
    drop(h.rt);
}

#[test]
fn user_cancel_in_system_dialog_is_a_clear_error_and_retry_works() {
    let h = harness(Plan::Fail(|| CaptureError::Cancelled), false);
    start(&h);
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    let last = h.views.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.error_title, "Вибір скасовано");
    h.ctl.retry();
    assert_eq!(h.ctl.state(), ShareState::SelectingSource);
    h.ctl.close();
    assert_eq!(h.ctl.state(), ShareState::Idle);
}

#[test]
fn audio_error_offers_retry_without_audio() {
    let h = harness(Plan::Fail(|| CaptureError::NoAudioSink), false);
    start(&h);
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    h.ctl.retry();
    let last = h.views.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.audio_on, Some(false));
}

#[test]
fn second_start_while_dialog_is_open_is_ignored() {
    let h = harness(Plan::Succeed, true);
    start(&h);
    wait_for("start", || h.fake.c.starts.load(Ordering::SeqCst) == 1);
    for _ in 0..3 {
        h.ctl.open();
        h.ctl.begin(
            SourceChoice::Window,
            false,
            VideoProfile::Full,
            StartContext::default(),
        );
    }
    h.fake.release();
    wait_for("сесія", || h.fake.c.live.load(Ordering::SeqCst) == 1);
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Full,
        StartContext::default(),
    );
    assert_eq!(h.fake.c.starts.load(Ordering::SeqCst), 1);
    h.ctl.stop();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(h.fake.c.max_live.load(Ordering::SeqCst), 1);
}

#[test]
fn cancel_while_dialog_open_waits_and_closes_late_session() {
    let h = harness(Plan::Succeed, true);
    start(&h);
    wait_for("start", || h.fake.c.starts.load(Ordering::SeqCst) == 1);
    h.ctl.stop();
    assert_eq!(h.ctl.state(), ShareState::Stopping);
    // Поки діалог відкритий, новий запуск неможливий.
    h.ctl.open();
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Full,
        StartContext::default(),
    );
    assert_eq!(h.fake.c.starts.load(Ordering::SeqCst), 1);
    h.fake.release();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(
        h.fake.c.stops.load(Ordering::SeqCst),
        1,
        "пізню сесію закрито"
    );
    assert_eq!(h.fake.c.live.load(Ordering::SeqCst), 0);
}

#[test]
fn lost_source_stops_capture_and_reports_error() {
    let h = harness(Plan::Succeed, false);
    start(&h);
    wait_for("сесія", || h.fake.c.live.load(Ordering::SeqCst) == 1);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    h.ctl.go_live();
    h.fake.send_status(StatusEvent::Ended {
        stream: StreamKind::Video,
        reason: "вікно закрито".into(),
    });
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    assert_eq!(h.fake.c.live.load(Ordering::SeqCst), 0, "сесію закрито");
    let last = h.views.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.error_title, "Джерело зникло");
    // Після помилки можна почати знову, і сесія знову лише одна.
    h.ctl.retry();
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Full,
        StartContext::default(),
    );
    wait_for("друга сесія", || {
        h.fake.c.live.load(Ordering::SeqCst) == 1
    });
    assert_eq!(h.fake.c.max_live.load(Ordering::SeqCst), 1);
    h.ctl.stop();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
}

#[test]
fn audio_loss_keeps_video_running() {
    let h = harness(Plan::Succeed, false);
    start(&h);
    wait_for("сесія", || h.fake.c.live.load(Ordering::SeqCst) == 1);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    h.fake.send_status(StatusEvent::Ended {
        stream: StreamKind::Audio,
        reason: "sink зник".into(),
    });
    wait_for("статус звуку", || {
        h.views
            .lock()
            .unwrap()
            .last()
            .is_some_and(|v| v.audio_status.contains("втрачено"))
    });
    assert_eq!(h.ctl.state(), ShareState::Preview);
    h.ctl.stop();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
}

#[test]
fn stop_in_states_without_session_is_harmless() {
    let h = harness(Plan::Succeed, false);
    h.ctl.stop();
    h.ctl.go_live();
    h.ctl.pause();
    h.ctl.resume();
    h.ctl.close();
    assert_eq!(h.ctl.state(), ShareState::Idle);
    assert_eq!(h.fake.c.starts.load(Ordering::SeqCst), 0);
}

#[test]
fn students_are_told_only_after_go_live_and_about_the_end() {
    let rec = Arc::new(Recorder::default());
    let h = harness_with(Plan::Succeed, false, rec.clone());
    start(&h);
    wait_for("сесія", || h.fake.c.live.load(Ordering::SeqCst) == 1);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    assert!(
        rec.log().is_empty(),
        "у попередньому перегляді учні нічого не отримують"
    );
    h.ctl.go_live();
    h.ctl.go_live(); // повторне натискання нічого не змінює
    assert_eq!(rec.log(), ["go_live(true)"]);
    wait_for("кількість глядачів у вікні", || {
        h.views
            .lock()
            .unwrap()
            .last()
            .is_some_and(|v| v.viewers == 3)
    });
    h.ctl.stop();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(rec.log(), ["go_live(true)", "stop"]);
}

#[test]
fn lost_source_and_lost_audio_are_reported_to_students() {
    let rec = Arc::new(Recorder::default());
    let h = harness_with(Plan::Succeed, false, rec.clone());
    start(&h);
    wait_for("сесія", || h.fake.c.live.load(Ordering::SeqCst) == 1);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    h.ctl.go_live();
    h.fake.send_status(StatusEvent::Ended {
        stream: StreamKind::Audio,
        reason: "sink зник".into(),
    });
    wait_for("audio_lost", || {
        rec.log().contains(&"audio_lost".to_owned())
    });
    assert_eq!(h.ctl.state(), ShareState::Live, "відео триває");
    h.fake.send_status(StatusEvent::Ended {
        stream: StreamKind::Video,
        reason: "вікно закрито".into(),
    });
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    // Спершу учні дізнаються про втрату джерела, потім медіа закривається.
    assert_eq!(
        rec.log(),
        ["go_live(true)", "audio_lost", "source_lost", "stop"]
    );
}

// ---- повторні демонстрації в межах одного заняття ----

fn starts(h: &Harness) -> usize {
    h.fake.c.starts.load(Ordering::SeqCst)
}

fn live(h: &Harness) -> usize {
    h.fake.c.live.load(Ordering::SeqCst)
}

/// Від «Почати демонстрацію» до `Live`; `n` — номер сесії, що має з'явитися.
fn run_to_live(h: &Harness, n: usize) {
    assert_eq!(h.ctl.state(), ShareState::Idle);
    start(h);
    wait_for("нова сесія", || h.fake.sessions() == n);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    h.ctl.go_live();
    assert_eq!(h.ctl.state(), ShareState::Live);
}

fn stop_to_idle(h: &Harness) {
    h.ctl.stop();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(live(h), 0, "після завершення сесій захоплення немає");
}

fn assert_never_parallel(h: &Harness) {
    assert_eq!(h.fake.c.max_live.load(Ordering::SeqCst), 1);
    assert_eq!(
        h.fake.c.max_busy.load(Ordering::SeqCst),
        1,
        "запуск і жива сесія ніколи не існували одночасно"
    );
}

#[test]
fn three_demonstrations_in_one_lesson_each_open_the_picker() {
    let rec = Arc::new(Recorder::default());
    let h = harness_full(Fake::new(Plan::Succeed, false), rec.clone());
    for n in 1..=3 {
        run_to_live(&h, n);
        assert_eq!(starts(&h), n, "кожна демонстрація заново відкриває вибір");
        assert_eq!(live(&h), 1);
        stop_to_idle(&h);
        assert_eq!(h.fake.c.stops.load(Ordering::SeqCst), n);
        // Канали завершеної сесії закрито: стара сесія нічого не отримує й не шле.
        wait_for(
            "канали попередньої сесії закрито",
            || h.fake.feed_closed(n - 1),
        );
    }
    assert_eq!(
        rec.log(),
        [
            "go_live(true)",
            "stop",
            "go_live(true)",
            "stop",
            "go_live(true)",
            "stop"
        ]
    );
    assert_never_parallel(&h);
}

#[test]
fn picker_cancel_then_retry_and_then_reopen() {
    let fake = Fake::with_plans(
        [
            Plan::Fail(|| CaptureError::Cancelled),
            Plan::Succeed,
            Plan::Fail(|| CaptureError::Cancelled),
        ],
        false,
    );
    let h = harness_full(fake, Arc::new(NullBroadcast));
    start(&h);
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    assert_eq!(live(&h), 0);
    // «Спробувати ще раз» — знову системний вибір.
    h.ctl.retry();
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Full,
        StartContext::default(),
    );
    wait_for("сесія", || h.fake.sessions() == 1);
    assert_eq!(starts(&h), 2);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    stop_to_idle(&h);
    // Скасування після завершеної демонстрації, закриття повідомлення й новий запуск.
    start(&h);
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    h.ctl.close();
    assert_eq!(h.ctl.state(), ShareState::Idle);
    run_to_live(&h, 2);
    assert_eq!(starts(&h), 4);
    stop_to_idle(&h);
    assert_never_parallel(&h);
}

#[test]
fn capture_session_creation_error_then_retry() {
    let fake = Fake::with_plans(
        [
            Plan::Fail(|| CaptureError::Backend("PipeWire недоступний".into())),
            Plan::Fail(|| CaptureError::ServiceUnavailable("портал".into())),
        ],
        false,
    );
    let h = harness_full(fake, Arc::new(NullBroadcast));
    for attempt in 1..=2 {
        start(&h);
        wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
        assert_eq!(starts(&h), attempt);
        assert_eq!(
            h.fake.c.busy.load(Ordering::SeqCst),
            0,
            "нічого не лишилось"
        );
        h.ctl.close();
    }
    run_to_live(&h, 1);
    assert_eq!(starts(&h), 3);
    stop_to_idle(&h);
    assert_never_parallel(&h);
}

#[test]
fn lost_source_then_new_demonstration() {
    let rec = Arc::new(Recorder::default());
    let h = harness_full(Fake::new(Plan::Succeed, false), rec.clone());
    run_to_live(&h, 1);
    h.fake.send_status(StatusEvent::Ended {
        stream: StreamKind::Video,
        reason: "вікно закрито".into(),
    });
    wait_for("Error", || matches!(h.ctl.state(), ShareState::Error(_)));
    assert_eq!(live(&h), 0);
    wait_for("канали першої сесії закрито", || h.fake.feed_closed(0));
    h.ctl.close();
    run_to_live(&h, 2);
    assert_eq!(starts(&h), 2);
    stop_to_idle(&h);
    assert_eq!(
        rec.log(),
        [
            "go_live(true)",
            "source_lost",
            "stop",
            "go_live(true)",
            "stop"
        ]
    );
    assert_never_parallel(&h);
}

#[test]
fn lost_audio_then_new_demonstration_has_audio_again() {
    let h = harness(Plan::Succeed, false);
    run_to_live(&h, 1);
    h.fake.send_status(StatusEvent::Ended {
        stream: StreamKind::Audio,
        reason: "sink зник".into(),
    });
    wait_for("звук втрачено", || {
        h.views
            .lock()
            .unwrap()
            .last()
            .is_some_and(|v| v.audio_status.contains("втрачено"))
    });
    stop_to_idle(&h);
    h.ctl.open();
    let offered = h.views.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        offered.audio_on,
        Some(true),
        "нова спроба знову пропонує звук"
    );
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Full,
        StartContext::default(),
    );
    wait_for("друга сесія", || h.fake.sessions() == 2);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    let last = h.views.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.audio_status, "Системний звук: увімкнено");
    stop_to_idle(&h);
    assert_never_parallel(&h);
}

#[test]
fn ending_the_lesson_during_demonstration_frees_everything() {
    let rec = Arc::new(Recorder::default());
    let h = harness_full(Fake::new(Plan::Succeed, false), rec.clone());
    run_to_live(&h, 1);
    h.ctl.reset();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(live(&h), 0);
    assert_eq!(rec.log(), ["go_live(true)", "stop"]);
    // Наступне заняття: демонстрація знову запускається.
    run_to_live(&h, 2);
    stop_to_idle(&h);
    assert_eq!(starts(&h), 2);
    assert_never_parallel(&h);
}

#[test]
fn ending_the_lesson_while_picker_is_open_closes_late_session() {
    let h = harness(Plan::Succeed, true);
    start(&h);
    wait_for("діалог відкрито", || starts(&h) == 1);
    h.ctl.reset();
    assert_eq!(h.ctl.state(), ShareState::Stopping);
    h.fake.release();
    wait_for("Idle", || h.ctl.state() == ShareState::Idle);
    assert_eq!(live(&h), 0, "пізню сесію одразу закрито");
    // Після цього демонстрацію можна почати знову.
    run_to_live(&h, 2);
    stop_to_idle(&h);
    assert_eq!(starts(&h), 2);
    assert_never_parallel(&h);
}

#[test]
fn closing_app_during_demonstration_stops_capture_synchronously() {
    let h = harness(Plan::Succeed, false);
    run_to_live(&h, 1);
    h.ctl.shutdown();
    assert_eq!(live(&h), 0, "сесію закрито до виходу з shutdown");
    assert_eq!(h.ctl.state(), ShareState::Idle);
    assert!(h.fake.feed_closed(0));
}

#[test]
fn closing_app_while_picker_is_open_does_not_block_and_frees_late_session() {
    let h = harness(Plan::Succeed, true);
    start(&h);
    wait_for("діалог відкрито", || starts(&h) == 1);
    let t = std::time::Instant::now();
    h.ctl.shutdown();
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "закриття не чекає діалогу"
    );
    assert_eq!(h.ctl.state(), ShareState::Stopping);
    // Діалог повернувся вже після закриття вікна: сесію не можна залишити.
    h.fake.release();
    wait_for("пізню сесію закрито", || {
        h.fake.c.busy.load(Ordering::SeqCst) == 0
    });
    assert_eq!(starts(&h), 1);
    assert_never_parallel(&h);
}

/// Хаотичні натискання з кількох потоків: сесія захоплення завжди одна.
#[test]
fn concurrent_clicks_never_create_two_capture_sessions() {
    let h = harness(Plan::Succeed, false);
    std::thread::scope(|s| {
        for t in 0..4usize {
            let (ctl, fake) = (&h.ctl, &h.fake);
            s.spawn(move || {
                for i in 0..150usize {
                    match (i * 7 + t * 3) % 6 {
                        0 => ctl.open(),
                        1 | 2 => ctl.begin(
                            SourceChoice::Screen,
                            true,
                            VideoProfile::Full,
                            StartContext::default(),
                        ),
                        3 => {
                            if fake.sessions() > 0 {
                                fake.send_frame();
                            }
                            ctl.go_live();
                        }
                        4 => ctl.stop(),
                        _ => ctl.close(),
                    }
                    if i % 10 == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            });
        }
    });
    // Довести до кінця те, що лишилося.
    wait_for("спокій", || {
        !matches!(h.ctl.state(), ShareState::Stopping | ShareState::Preparing) || {
            h.ctl.stop();
            false
        }
    });
    h.ctl.stop();
    h.ctl.close();
    wait_for("Idle", || {
        h.ctl.close();
        h.ctl.state() == ShareState::Idle
    });
    assert!(starts(&h) > 1, "тест справді запускав демонстрації");
    assert_eq!(live(&h), 0);
    assert_eq!(h.fake.c.max_live.load(Ordering::SeqCst), 1);
    assert_eq!(h.fake.c.max_busy.load(Ordering::SeqCst), 1);
}

#[test]
fn economy_profile_reaches_broadcast_and_next_demo_uses_its_own_choice() {
    let rec = Arc::new(Recorder::default());
    let h = harness_full(Fake::new(Plan::Succeed, false), rec.clone());
    h.ctl.open();
    h.ctl.begin(
        SourceChoice::Screen,
        true,
        VideoProfile::Economy,
        StartContext::default(),
    );
    wait_for("сесія", || h.fake.sessions() == 1);
    h.fake.send_frame();
    wait_for("Preview", || h.ctl.state() == ShareState::Preview);
    h.ctl.go_live();
    stop_to_idle(&h);
    run_to_live(&h, 2); // стандартний профіль
    stop_to_idle(&h);
    assert_eq!(
        rec.log(),
        ["go_live(true, 720p)", "stop", "go_live(true)", "stop"]
    );
}
