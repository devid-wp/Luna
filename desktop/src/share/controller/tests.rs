//! Тести на фейковому backend'і: справжнього захоплення тут немає.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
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
    starts: AtomicUsize,
    stops: AtomicUsize,
    live: AtomicUsize,
    max_live: AtomicUsize,
}

struct FakeHandle(Arc<Counters>);

impl SessionHandle for FakeHandle {
    fn stop(&mut self) {
        // Drop тоже зупиняє, тож рахуємо лише перший виклик.
        if self.0.live.load(Ordering::SeqCst) > 0 {
            self.0.live.fetch_sub(1, Ordering::SeqCst);
            self.0.stops.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Що фейк робить на `start`.
enum Plan {
    Succeed,
    Fail(fn() -> CaptureError),
}

struct Fake {
    c: Arc<Counters>,
    plan: Plan,
    /// Блокує `start`, імітуючи відкритий системний діалог.
    gate: (Mutex<bool>, Condvar),
    gated: bool,
    frames: Mutex<Option<SyncSender<VideoFrame>>>,
    status: Mutex<Option<Sender<StatusEvent>>>,
}

impl Fake {
    fn new(plan: Plan, gated: bool) -> Arc<Self> {
        Arc::new(Self {
            c: Arc::default(),
            plan,
            gate: (Mutex::new(!gated), Condvar::new()),
            gated,
            frames: Mutex::new(None),
            status: Mutex::new(None),
        })
    }

    fn release(&self) {
        *self.gate.0.lock().unwrap() = true;
        self.gate.1.notify_all();
    }

    fn send_frame(&self) {
        let tx = self.frames.lock().unwrap().clone().expect("сесії немає");
        let _ = tx.try_send(VideoFrame {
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
        });
    }

    fn send_status(&self, e: StatusEvent) {
        let tx = self.status.lock().unwrap().clone().expect("сесії немає");
        tx.send(e).unwrap();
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
        if self.gated {
            let (m, cv) = &self.gate;
            let _g = cv.wait_while(m.lock().unwrap(), |open| !*open).unwrap();
        }
        if let Plan::Fail(f) = &self.plan {
            return Err(f());
        }
        let live = self.c.live.fetch_add(1, Ordering::SeqCst) + 1;
        self.c.max_live.fetch_max(live, Ordering::SeqCst);
        let (vtx, vrx) = mpsc::sync_channel(4);
        let (stx, srx) = mpsc::channel();
        *self.frames.lock().unwrap() = Some(vtx);
        *self.status.lock().unwrap() = Some(stx);
        Ok(CaptureSession::new(
            Some(vrx),
            None,
            srx,
            Box::new(FakeHandle(self.c.clone())),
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
    fn go_live(&self, audio: bool) {
        self.calls.lock().unwrap().push(format!("go_live({audio})"));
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
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let fake = Fake::new(plan, gated);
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
    h.ctl
        .begin(SourceChoice::Screen, true, StartContext::default());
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
        h.ctl
            .begin(SourceChoice::Window, false, StartContext::default());
    }
    h.fake.release();
    wait_for("сесія", || h.fake.c.live.load(Ordering::SeqCst) == 1);
    h.ctl
        .begin(SourceChoice::Screen, true, StartContext::default());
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
    h.ctl
        .begin(SourceChoice::Screen, true, StartContext::default());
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
    h.ctl
        .begin(SourceChoice::Screen, true, StartContext::default());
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
