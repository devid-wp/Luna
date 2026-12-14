//! Керування демонстрацією: перетворює дії користувача на переходи станів і
//! керує єдиною `CaptureSession`. Не знає про Slint — результат віддає через [`Publish`].
//!
//! Правила:
//! * UI-потік лише викликає методи й одразу повертається; запуск і зупинка
//!   (які можуть блокуватись на системному діалозі чи D-Bus) ідуть через `spawn_blocking`;
//! * друга сесія неможлива: `begin` дозволений лише зі `SelectingSource`, а станів
//!   `Preparing`…`Stopping` не покинути, доки сесію не закрито;
//! * скасування під час системного діалогу не можна перервати, тому стан лишається
//!   `Stopping`, доки діалог не повернеться, і лише тоді можна починати знову.
//!
//! Життєвий цикл однієї демонстрації:
//!
//! * кожна спроба (`begin`) — новий виклик [`CaptureProvider::start`], тобто новий
//!   системний вибір джерела; попередню сесію ніколи не використовують повторно;
//! * створеною сесією володіє лише [`ShareSession`] у `Inner::session`; її закриття
//!   зупиняє читання медіа, задачу нагляду й саму `CaptureSession`. Якщо її скинуть
//!   без явного закриття (помилка, паніка), те саме робить `Drop` полів;
//! * поки є `ShareSession` або незавершений запуск, нова спроба неможлива.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use luna_capture_api::{
    AudioRequest, Capabilities, CaptureError, CaptureRequest, CaptureSession, CursorMode,
    SourceFilter, SourceKind, StatusEvent, StreamKind, VideoRequest,
};
use luna_media::{Broadcast, VideoProfile};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use super::error::{ErrorKind, ShareError};
use super::provider::{CaptureProvider, StartContext};
use super::pump::Pump;
use super::state::{ShareMachine, ShareState};
use super::view::{ShareView, Stage};
use crate::texts;

/// `luna-capture-api` не має операції паузи, тому пауза не підтримується.
/// Стан `Paused` у моделі є, але недосяжний, доки це `false`.
const PAUSE_SUPPORTED: bool = false;
/// Скільки чекаємо перший кадр після запуску, перш ніж вважати джерело недоступним.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceChoice {
    Screen,
    Window,
}

/// Куди контролер віддає результат (UI або тест).
#[derive(Clone)]
pub struct Publish {
    pub view: Arc<dyn Fn(ShareView) + Send + Sync>,
    /// `Some` — новий реальний кадр, `None` — прибрати зображення.
    pub preview: Arc<dyn Fn(Option<SharedPixelBuffer<Rgba8Pixel>>) + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioStatus {
    Off,
    On,
    Lost,
}

/// Одна демонстрація від вибраного джерела до завершення.
///
/// Порядок полів важливий для `Drop`: спершу закривається сесія захоплення
/// (backend припиняє надсилати кадри), потім зупиняються потоки читання,
/// а скинутий `watch_stop` завершує задачу нагляду.
struct ShareSession {
    /// Номер спроби: задачі чужої (старої) спроби її не чіпають.
    id: u64,
    capture: CaptureSession,
    pump: Pump,
    /// Сигнал зупинки задачі нагляду: спрацьовує, коли відправника скидають.
    watch_stop: oneshot::Sender<()>,
    /// Профіль якості, обраний перед запуском.
    profile: VideoProfile,
    source: String,
    audio: AudioStatus,
    stats: String,
    /// Скільком учням медіа фактично доставляється.
    viewers: usize,
    started: Instant,
    last_tick: Instant,
    last_frames: u64,
}

impl ShareSession {
    /// Явне закриття (блокує: чекає backend і потоки) — викликати поза UI-потоком.
    fn close(self) {
        let Self {
            capture,
            pump,
            watch_stop,
            ..
        } = self;
        drop(watch_stop);
        pump.request_stop();
        capture.stop();
        pump.join();
    }
}

struct Inner {
    machine: ShareMachine,
    /// Системний діалог/запуск ще не повернувся.
    start_pending: bool,
    /// Номер останньої спроби запуску.
    attempt: u64,
    /// Єдиний власник поточної демонстрації.
    session: Option<ShareSession>,
    audio_on: Option<bool>,
}

struct Shared {
    runtime: Handle,
    provider: Arc<dyn CaptureProvider>,
    caps: Capabilities,
    broadcast: Arc<dyn Broadcast>,
    publish: Publish,
    inner: Mutex<Inner>,
}

#[derive(Clone)]
pub struct ShareController {
    shared: Arc<Shared>,
}

impl ShareController {
    pub fn new(
        runtime: Handle,
        provider: Arc<dyn CaptureProvider>,
        broadcast: Arc<dyn Broadcast>,
        publish: Publish,
    ) -> Self {
        let caps = provider.capabilities();
        let this = Self {
            shared: Arc::new(Shared {
                runtime,
                provider,
                caps,
                broadcast,
                publish,
                inner: Mutex::new(Inner {
                    machine: ShareMachine::new(PAUSE_SUPPORTED),
                    start_pending: false,
                    attempt: 0,
                    session: None,
                    audio_on: None,
                }),
            }),
        };
        let mut inner = this.lock();
        this.publish(&mut inner);
        drop(inner);
        this
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    // ---- дії користувача (UI-потік, не блокують) ----

    /// «Почати демонстрацію» → вибір джерела.
    pub fn open(&self) {
        let mut inner = self.lock();
        if self.step(&mut inner, |m| m.open()) {
            inner.audio_on = Some(self.shared.caps.system_audio);
            self.publish(&mut inner);
        }
    }

    /// Закрити налаштування або повідомлення про помилку.
    pub fn close(&self) {
        let mut inner = self.lock();
        if self.step(&mut inner, |m| m.close()) {
            self.publish(&mut inner);
        }
    }

    /// «Спробувати ще раз» після помилки.
    pub fn retry(&self) {
        let mut inner = self.lock();
        let no_audio = matches!(
            inner.machine.state(),
            ShareState::Error(e) if e.kind == ErrorKind::AudioUnavailable
        );
        if self.step(&mut inner, |m| m.retry()) {
            inner.audio_on = Some(self.shared.caps.system_audio && !no_audio);
            self.publish(&mut inner);
        }
    }

    /// Запуск захоплення: щоразу заново відкриває системний вибір джерела.
    pub fn begin(
        &self,
        choice: SourceChoice,
        audio: bool,
        profile: VideoProfile,
        ctx: StartContext,
    ) {
        let attempt = {
            let mut inner = self.lock();
            if !self.step(&mut inner, |m| m.prepare()) {
                return;
            }
            debug_assert!(inner.session.is_none() && !inner.start_pending);
            inner.start_pending = true;
            inner.attempt += 1;
            self.publish(&mut inner);
            inner.attempt
        };
        let audio = audio && self.shared.caps.system_audio;
        let request = CaptureRequest {
            video: Some(VideoRequest {
                sources: SourceFilter {
                    monitors: choice == SourceChoice::Screen,
                    windows: choice == SourceChoice::Window,
                },
                cursor: CursorMode::Embedded,
                restore_token: None,
                remember_choice: false,
            }),
            audio: audio.then_some(AudioRequest::SystemMix),
        };
        let this = self.clone();
        self.shared.runtime.spawn(async move {
            let provider = this.shared.provider.clone();
            let result = tokio::task::spawn_blocking(move || provider.start(request, ctx))
                .await
                .unwrap_or_else(|e| Err(CaptureError::Backend(format!("збій запуску: {e}"))));
            this.finish_start(attempt, audio, profile, result).await;
        });
    }

    /// Preview → Live: з цього моменту учні отримують демонстрацію.
    pub fn go_live(&self) {
        let mut inner = self.lock();
        if self.step(&mut inner, |m| m.go_live()) {
            let (audio, profile) = inner
                .session
                .as_ref()
                .map_or((false, VideoProfile::default()), |a| {
                    (a.audio == AudioStatus::On, a.profile)
                });
            self.shared.broadcast.go_live(audio, profile);
            self.publish(&mut inner);
        }
    }

    pub fn pause(&self) {
        let mut inner = self.lock();
        if self.step(&mut inner, |m| m.pause()) {
            self.publish(&mut inner);
        }
    }

    pub fn resume(&self) {
        let mut inner = self.lock();
        if self.step(&mut inner, |m| m.resume()) {
            self.publish(&mut inner);
        }
    }

    /// Завершення або скасування в будь-якому стані, де є що завершувати.
    ///
    /// Перехід у `Stopping` і вилучення сесії відбуваються одразу, під замком;
    /// у фоні лишається тільки закриття. Інакше відкладена зупинка могла б
    /// спрацювати вже на наступній спробі.
    pub fn stop(&self) {
        let Some(session) = self.take_for_stop() else {
            return;
        };
        let this = self.clone();
        self.shared.runtime.spawn(async move {
            this.finish_stop(session, None).await;
        });
    }

    /// Заняття закінчується: прибрати демонстрацію, яка ще існує.
    pub fn reset(&self) {
        let selecting = {
            let mut inner = self.lock();
            matches!(
                inner.machine.state(),
                ShareState::SelectingSource | ShareState::Error(_)
            ) && {
                let ok = self.step(&mut inner, |m| m.close());
                self.publish(&mut inner);
                ok
            }
        };
        if !selecting {
            self.stop();
        }
    }

    /// Синхронна зупинка при закритті вікна. Відкритий системний діалог не
    /// чекаємо: сесію, яку він поверне, закриє `finish_start` (або її `Drop`).
    pub fn shutdown(&self) {
        if let Some(session) = self.take_for_stop() {
            self.shared
                .runtime
                .block_on(self.finish_stop(session, None));
        }
    }

    #[cfg(test)]
    pub fn state(&self) -> ShareState {
        self.lock().machine.state().clone()
    }

    // ---- внутрішнє ----

    fn step(
        &self,
        inner: &mut Inner,
        f: impl FnOnce(&mut ShareMachine) -> Result<(), super::state::InvalidTransition>,
    ) -> bool {
        match f(&mut inner.machine) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(
                    from = e.from,
                    action = e.action,
                    "перехід демонстрації відхилено"
                );
                false
            }
        }
    }

    async fn finish_start(
        &self,
        attempt: u64,
        audio_requested: bool,
        profile: VideoProfile,
        result: Result<CaptureSession, CaptureError>,
    ) {
        let leftover = {
            let mut inner = self.lock();
            inner.start_pending = false;
            match (inner.machine.state().clone(), result) {
                (ShareState::Preparing, Ok(capture)) => {
                    let (session, watch_stop) =
                        self.activate(attempt, audio_requested, profile, capture);
                    inner.session = Some(session);
                    self.publish(&mut inner);
                    let this = self.clone();
                    self.shared
                        .runtime
                        .spawn(async move { this.watch(attempt, watch_stop).await });
                    return;
                }
                (ShareState::Preparing, Err(error)) => {
                    tracing::warn!(%error, "захоплення не запустилося");
                    let _ = inner.machine.fail_before_start(ShareError::from(&error));
                    self.publish(&mut inner);
                    return;
                }
                (ShareState::Stopping, Err(_)) => {
                    let _ = inner.machine.finish_stop(None);
                    self.publish(&mut inner);
                    return;
                }
                (_, Ok(session)) => session,
                (_, Err(_)) => return,
            }
        };
        // Користувач скасував, поки був відкритий діалог: сесію одразу закриваємо.
        let _ = tokio::task::spawn_blocking(move || leftover.stop()).await;
        let mut inner = self.lock();
        let _ = inner.machine.finish_stop(None);
        self.publish(&mut inner);
    }

    fn activate(
        &self,
        id: u64,
        audio_requested: bool,
        profile: VideoProfile,
        mut capture: CaptureSession,
    ) -> (ShareSession, oneshot::Receiver<()>) {
        let info = capture.info().clone();
        let source = match &info.video {
            Some(v) => describe_source(v.kind, v.size),
            None => texts::SOURCE_GENERIC.to_owned(),
        };
        let audio = if info.audio.is_some() {
            AudioStatus::On
        } else {
            if audio_requested {
                tracing::warn!("звук запитано, але backend його не надав");
            }
            AudioStatus::Off
        };
        let preview = self.shared.publish.preview.clone();
        let sink: Arc<dyn luna_media::MediaSink> = self.shared.broadcast.clone();
        let pump = Pump::start(
            capture.take_video(),
            capture.take_audio(),
            sink,
            Arc::new(move |image| preview(Some(image))),
        );
        let now = Instant::now();
        let (watch_stop, watch_rx) = oneshot::channel();
        let session = ShareSession {
            id,
            capture,
            pump,
            watch_stop,
            profile,
            source,
            audio,
            stats: String::new(),
            viewers: 0,
            started: now,
            last_tick: now,
            last_frames: 0,
        };
        (session, watch_rx)
    }

    /// Раз на 200 мс: події backend'а, підтвердження першого кадру, статистика.
    /// Завершується, щойно її сесію закрили (`stop` спрацьовує).
    async fn watch(&self, id: u64, mut stop: oneshot::Receiver<()>) {
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = &mut stop => return,
            }
            let fatal = {
                let mut inner = self.lock();
                let inner_state = inner.machine.state().clone();
                let preparing = matches!(inner_state, ShareState::Preparing);
                let Some(a) = inner.session.as_mut().filter(|a| a.id == id) else {
                    return;
                };
                let mut changed = false;
                let mut fatal = None;
                while let Ok(event) = a.capture.status().try_recv() {
                    match event {
                        StatusEvent::Ended {
                            stream: StreamKind::Video,
                            reason,
                        } => {
                            tracing::warn!(%reason, "потік відео завершився");
                            if !preparing {
                                self.shared.broadcast.source_lost();
                            }
                            fatal = Some(ShareError::new(if preparing {
                                ErrorKind::SourceUnavailable
                            } else {
                                ErrorKind::SourceLost
                            }));
                        }
                        StatusEvent::Ended {
                            stream: StreamKind::Audio,
                            reason,
                        } => {
                            tracing::warn!(%reason, "потік звуку завершився");
                            a.audio = AudioStatus::Lost;
                            // Відео триває; учні бачать, що звуку немає.
                            self.shared.broadcast.audio_lost();
                            changed = true;
                        }
                        StatusEvent::Dropped { stream, count } => {
                            tracing::debug!(?stream, count, "backend відкинув елементи");
                        }
                        _ => {}
                    }
                }
                let frames = a.pump.stats.frames();
                let size = a.pump.stats.size();
                let dt = a.last_tick.elapsed();
                if dt >= Duration::from_secs(1) {
                    let fps = (frames - a.last_frames) as f64 / dt.as_secs_f64();
                    let live = matches!(inner_state, ShareState::Live);
                    a.stats = match (live, self.shared.broadcast.stats()) {
                        // Під час трансляції — те, що справді отримують учні.
                        (true, Some(s)) => texts::live_stats(
                            fps,
                            s.encoder_fps,
                            s.size,
                            s.bitrate_kbps,
                            (s.viewers.reporting > 0).then_some(s.viewers.render_fps_avg),
                        ),
                        _ => match size {
                            Some((w, h)) => texts::stats(w, h, fps),
                            None => String::new(),
                        },
                    };
                    a.last_tick = Instant::now();
                    a.last_frames = frames;
                    changed = true;
                }
                let viewers = self.shared.broadcast.viewers();
                if viewers != a.viewers {
                    a.viewers = viewers;
                    changed = true;
                }
                let waited = a.started.elapsed();
                if preparing && fatal.is_none() {
                    if frames > 0 {
                        let _ = inner.machine.ready();
                        changed = true;
                    } else if waited > FIRST_FRAME_TIMEOUT {
                        tracing::warn!("джерело не віддало жодного кадру");
                        fatal = Some(ShareError::new(ErrorKind::SourceUnavailable));
                    }
                }
                if changed && fatal.is_none() {
                    self.publish(&mut inner);
                }
                match fatal {
                    Some(error) => self
                        .take_for_stop_locked(&mut inner)
                        .map(|session| (session, error)),
                    None => None,
                }
            };
            if let Some((session, error)) = fatal {
                self.finish_stop(session, Some(error)).await;
                return;
            }
        }
    }

    /// Під замком: перехід у `Stopping` і вилучення сесії.
    ///
    /// * `None` — зупиняти нічого (або запуск ще чекає системний діалог: тоді
    ///   стан стає `Stopping`, а завершить його `finish_start`);
    /// * `Some(сесія)` — викликач мусить передати її в [`Self::finish_stop`].
    fn take_for_stop(&self) -> Option<Option<ShareSession>> {
        let mut inner = self.lock();
        self.take_for_stop_locked(&mut inner)
    }

    fn take_for_stop_locked(&self, inner: &mut Inner) -> Option<Option<ShareSession>> {
        if !self.step(inner, |m| m.begin_stop()) {
            return None;
        }
        self.publish(inner);
        if inner.start_pending {
            debug_assert!(inner.session.is_none());
            return None;
        }
        Some(inner.session.take())
    }

    /// Закриває вилучену сесію (якщо вона є) і завершує перехід
    /// `Stopping → Idle | Error`. Наступна спроба можлива лише після цього.
    async fn finish_stop(&self, session: Option<ShareSession>, outcome: Option<ShareError>) {
        if let Some(session) = session {
            // Якщо задачу скасують, `JoinHandle` не зупиняє `spawn_blocking`:
            // сесію все одно буде закрито до кінця.
            let _ = tokio::task::spawn_blocking(move || session.close()).await;
        }
        // Учні дізнаються про завершення, а медіа-з'єднання закриваються.
        self.shared.broadcast.stop();
        (self.shared.publish.preview)(None);
        let mut inner = self.lock();
        let _ = inner.machine.finish_stop(outcome);
        self.publish(&mut inner);
    }

    fn publish(&self, inner: &mut Inner) {
        let view = self.build_view(inner);
        (self.shared.publish.view)(view);
    }

    fn build_view(&self, inner: &mut Inner) -> ShareView {
        let caps = &self.shared.caps;
        let available = caps.video_monitor || caps.video_window;
        let availability = if !available {
            texts::CAPTURE_UNAVAILABLE.to_owned()
        } else {
            texts::availability(caps.video_monitor, caps.video_window, caps.system_audio)
        };
        let (stage, error) = match inner.machine.state() {
            ShareState::Idle => (Stage::Idle, None),
            ShareState::SelectingSource => (Stage::SelectingSource, None),
            ShareState::Preparing => (Stage::Preparing, None),
            ShareState::Preview => (Stage::Preview, None),
            ShareState::Live => (Stage::Live, None),
            ShareState::Paused => (Stage::Paused, None),
            ShareState::Stopping => (Stage::Stopping, None),
            ShareState::Error(e) => (Stage::Error, Some(e.clone())),
        };
        let active = inner.session.as_ref();
        ShareView {
            stage,
            available,
            availability,
            audio_available: caps.system_audio,
            audio_reason: if caps.system_audio {
                String::new()
            } else {
                texts::AUDIO_UNAVAILABLE.to_owned()
            },
            audio_on: inner.audio_on.take(),
            source: active.map(|a| a.source.clone()).unwrap_or_default(),
            audio_status: active
                .map(|a| match a.audio {
                    AudioStatus::On => texts::AUDIO_ON,
                    AudioStatus::Off => texts::AUDIO_OFF,
                    AudioStatus::Lost => texts::AUDIO_LOST,
                })
                .unwrap_or_default()
                .to_owned(),
            stats: active.map(|a| a.stats.clone()).unwrap_or_default(),
            viewers: active.map_or(0, |a| a.viewers),
            can_pause: inner.machine.pause_supported(),
            error_title: error
                .as_ref()
                .map(|e| e.title().to_owned())
                .unwrap_or_default(),
            error_text: error
                .as_ref()
                .map(|e| e.text().to_owned())
                .unwrap_or_default(),
        }
    }
}

fn describe_source(kind: SourceKind, size: Option<(u32, u32)>) -> String {
    texts::source_with_size(texts::source_name(kind), size)
}

#[cfg(test)]
mod tests;
