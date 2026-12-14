//! Вузол трансляції: приймає кадри й звук, кодує їх один раз і роздає всім учням.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use bytes::Bytes;
use luna_capture_api::{AudioChunk, VideoFrame};
use luna_core::{
    MediaError, MediaFuture, MediaGateway, ParticipantId, Session, ShareState, ShareStatus,
};
use tokio::runtime::Handle;
use tokio::sync::{OnceCell, mpsc};
use webrtc::media::Sample;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;

use crate::audio::{AudioEncoder, OPUS_FRAME};
use crate::peers::{PeerFactory, Tracks};
use crate::sdp;
use crate::stats::{Counters, StatsSnapshot, ViewerReports, process_cpu_time, process_rss_mb};
use crate::video::{VideoEncoder, VideoLimits, VideoProfile, Yuv, convert};

/// Споживач медіа. Викликається з потоків читання, тож має бути швидким:
/// повільний споживач змушує backend відкидати кадри.
pub trait MediaSink: Send + Sync {
    fn video(&self, frame: &VideoFrame);
    fn audio(&self, chunk: &AudioChunk);
}

/// Керування трансляцією учням. Стан, який бачить учень, змінюється лише тут,
/// тож вікно вчителя, сервер і браузери не розходяться.
pub trait Broadcast: MediaSink {
    /// Учні починають бачити демонстрацію. `audio` — чи є системний звук.
    fn go_live(&self, audio: bool, profile: VideoProfile);
    /// Системний звук зник; відео триває.
    fn audio_lost(&self);
    /// Джерело відео зникло: учні бачать відповідний стан, медіа закрито.
    fn source_lost(&self);
    /// Вчитель завершив демонстрацію: медіа закрито, ресурси звільнено.
    fn stop(&self);
    /// Скільком учням медіа фактично доставляється (з'єднання встановлено).
    fn viewers(&self) -> usize;
    /// Останній знімок метрик конвеєра (раз на секунду), якщо демонстрація триває.
    fn stats(&self) -> Option<StatsSnapshot> {
        None
    }
}

/// Трансляція, що нікуди нічого не передає (тести й режим без мережі).
#[derive(Debug, Default, Clone, Copy)]
pub struct NullBroadcast;

impl MediaSink for NullBroadcast {
    fn video(&self, _frame: &VideoFrame) {}
    fn audio(&self, _chunk: &AudioChunk) {}
}

impl Broadcast for NullBroadcast {
    fn go_live(&self, _audio: bool, _profile: VideoProfile) {}
    fn audio_lost(&self) {}
    fn source_lost(&self) {}
    fn stop(&self) {}
    fn viewers(&self) -> usize {
        0
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Settings {
    /// Лише для тестів: замінити ліміти профілю.
    pub limits_override: Option<VideoLimits>,
    /// Лише для тестів: дозволити loopback-кандидатів ICE.
    pub include_loopback: bool,
}

/// Ключовий кадр принаймні раз на стільки — підстраховка від втрат.
const KEYFRAME_EVERY: Duration = Duration::from_secs(5);
/// Якщо екран не змінюється, повторно кодуємо останній кадр раз на стільки,
/// щоб потік не «завмирав» і новий учень одразу отримував картинку.
const IDLE_REFRESH: Duration = Duration::from_secs(1);
/// Поки жоден учень не дивиться, кадри перетворюються лише зрідка —
/// щоб першому глядачеві одразу було що показати.
const IDLE_CONVERT_EVERY: Duration = Duration::from_secs(1);
/// Допуск обмеження частоти: при 60 Гц захоплення інтервал 33,3 мс дає рівно
/// кожен другий кадр, а не «то 2, то 3».
const PACE_TOLERANCE: Duration = Duration::from_millis(4);
/// Місткість черги запису в WebRTC (≈ 1 с відео й звуку). Повна черга означає,
/// що мережа не встигає, — тоді новий семпл відкидається, а не накопичується.
const OUT_QUEUE: usize = 128;
/// Як часто складається знімок метрик і як часто він потрапляє в журнал.
const STATS_WINDOW: Duration = Duration::from_secs(1);
const STATS_LOG_EVERY: u32 = 5;

enum Out {
    Video(Sample),
    Audio(Sample),
}

/// Кадр, перетворений і готовий до кодування.
struct Pending {
    yuv: Yuv,
    /// Коли кадр надійшов із захоплення (для тривалості семпла й затримки).
    captured: Instant,
}

/// «Поштова скринька» на один кадр між потоком захоплення й потоком кодування.
/// Новий кадр замінює ще не взятий: кодується завжди найсвіжіший, черга не росте.
#[derive(Default)]
struct Slot {
    pending: Option<Pending>,
    idr_pending: bool,
}

/// Одна трансляція: свої треки, кодувальники, потік кодування й канал запису.
struct LiveCell {
    generation: u64,
    limits: VideoLimits,
    tracks: Tracks,
    tx: mpsc::Sender<Out>,
    peers: Arc<AtomicUsize>,
    stop: AtomicBool,
    stats: Arc<Counters>,
    /// Коли було прийнято останній кадр (обмеження частоти).
    last_accepted: Mutex<Option<Instant>>,
    slot: Mutex<Slot>,
    wake: Condvar,
    audio: Mutex<Option<AudioEncoder>>,
}

impl LiveCell {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        lock(&self.slot)
    }

    fn request_keyframe(&self) {
        self.slot().idr_pending = true;
        self.wake.notify_one();
    }

    fn watching(&self) -> bool {
        self.peers.load(Ordering::Relaxed) > 0
    }

    /// Викликається з потоку читання захоплення: лише обмеження частоти й
    /// перетворення (≈ 2 мс на 1080p). Кодування — в окремому потоці.
    fn on_video(&self, frame: &VideoFrame) {
        let now = Instant::now();
        self.stats.captured.fetch_add(1, Ordering::Relaxed);
        let interval = if self.watching() {
            Duration::from_secs(1) / self.limits.fps.max(1)
        } else {
            IDLE_CONVERT_EVERY
        };
        {
            let mut last = lock(&self.last_accepted);
            if last.is_some_and(|t| now.duration_since(t) + PACE_TOLERANCE < interval) {
                self.stats.paced_out.fetch_add(1, Ordering::Relaxed);
                return;
            }
            *last = Some(now);
        }
        let Some(yuv) = convert(frame, &self.limits) else {
            return;
        };
        Counters::add_time(&self.stats.conversion_us, now.elapsed());
        self.stats.converted.fetch_add(1, Ordering::Relaxed);
        self.stats.width.store(yuv.width as u32, Ordering::Relaxed);
        self.stats
            .height
            .store(yuv.height as u32, Ordering::Relaxed);
        let replaced = self
            .slot()
            .pending
            .replace(Pending { yuv, captured: now })
            .is_some();
        if replaced {
            self.stats.stale.fetch_add(1, Ordering::Relaxed);
        }
        self.wake.notify_one();
    }

    fn on_audio(&self, chunk: &AudioChunk) {
        if !self.watching() {
            return;
        }
        let mut audio = lock(&self.audio);
        let Some(enc) = audio.as_mut() else {
            return;
        };
        for packet in enc.push(chunk) {
            let sample = Sample {
                data: Bytes::from(packet),
                duration: OPUS_FRAME,
                ..Default::default()
            };
            if self.tx.try_send(Out::Audio(sample)).is_err() {
                tracing::debug!("черга звуку заповнена, пакет відкинуто");
            }
        }
    }

    /// Потік кодування: бере найсвіжіший кадр, а якщо нових немає —
    /// повторно кодує останній (запит ключового кадру або статичний екран).
    fn encode_loop(self: Arc<Self>) {
        let mut enc = EncodeState::new();
        while !self.stop.load(Ordering::Relaxed) {
            let (next, idr) = {
                let mut slot = self.slot();
                if slot.pending.is_none() && !slot.idr_pending {
                    slot = self
                        .wake
                        .wait_timeout(slot, Duration::from_millis(100))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                (slot.pending.take(), std::mem::take(&mut slot.idr_pending))
            };
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            if idr {
                enc.idr_pending = true;
            }
            let watching = self.watching();
            match next {
                Some(p) => {
                    if watching {
                        self.encode(&mut enc, &p.yuv, p.captured);
                    }
                    enc.last = Some(p.yuv);
                }
                None if watching
                    && (enc.idr_pending || enc.last_encoded.elapsed() >= IDLE_REFRESH) =>
                {
                    if let Some(yuv) = enc.last.take() {
                        self.encode(&mut enc, &yuv, Instant::now());
                        enc.last = Some(yuv);
                    }
                }
                None => {}
            }
        }
    }

    fn encode(&self, st: &mut EncodeState, yuv: &Yuv, captured: Instant) {
        let size = (yuv.width, yuv.height);
        if st.encoder.as_ref().is_none_or(|e| e.size() != size) {
            match VideoEncoder::new(size, self.limits) {
                Ok(e) => {
                    st.encoder = Some(e);
                    st.idr_pending = true;
                }
                Err(error) => {
                    tracing::error!(%error, "не вдалося створити відеокодувальник");
                    return;
                }
            }
        }
        let start = Instant::now();
        let force = st.idr_pending || start.duration_since(st.last_keyframe) >= KEYFRAME_EVERY;
        let millis = captured.duration_since(st.started).as_millis() as u64;
        let e = st.encoder.as_mut().expect("кодувальник створено вище");
        if force {
            e.force_keyframe();
        }
        let result = e.encode(yuv, millis);
        let done = Instant::now();
        Counters::add_time(&self.stats.encode_us, done - start);
        Counters::max_time(&self.stats.encode_us_max, done - start);
        Counters::add_time(
            &self.stats.capture_to_encode_us,
            done.saturating_duration_since(captured),
        );
        match result {
            Ok(bytes) if !bytes.is_empty() => {
                self.stats.encoded.fetch_add(1, Ordering::Relaxed);
                if force {
                    st.idr_pending = false;
                    st.last_keyframe = start;
                }
                // Тривалість семпла — за часом захоплення, а не кодування:
                // так RTP-мітки відповідають реальному темпу кадрів.
                let duration = captured
                    .saturating_duration_since(st.last_sample)
                    .clamp(Duration::from_millis(1), Duration::from_secs(1));
                st.last_sample = captured;
                st.last_encoded = done;
                let sample = Sample {
                    data: Bytes::from(bytes),
                    duration,
                    ..Default::default()
                };
                if self.tx.try_send(Out::Video(sample)).is_err() {
                    self.stats.send_dropped.fetch_add(1, Ordering::Relaxed);
                    // Відкинутий кадр ламає ланцюжок P-кадрів: наступний — ключовий.
                    st.idr_pending = true;
                }
            }
            Ok(_) => {
                self.stats.encoder_skipped.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => tracing::warn!(%error, "не вдалося закодувати кадр"),
        }
    }
}

/// Стан, яким володіє лише потік кодування.
struct EncodeState {
    encoder: Option<VideoEncoder>,
    last: Option<Yuv>,
    idr_pending: bool,
    started: Instant,
    last_keyframe: Instant,
    last_encoded: Instant,
    last_sample: Instant,
}

impl EncodeState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            encoder: None,
            last: None,
            idr_pending: true,
            started: now,
            last_keyframe: now,
            last_encoded: now,
            last_sample: now,
        }
    }
}

struct Peer {
    generation: u64,
    pc: Arc<RTCPeerConnection>,
}

struct Shared {
    runtime: Handle,
    settings: Settings,
    live: Mutex<Option<Arc<LiveCell>>>,
    generation: Mutex<u64>,
    status: Mutex<ShareStatus>,
    session: Mutex<Option<Session>>,
    peers: tokio::sync::Mutex<HashMap<ParticipantId, Peer>>,
    peer_count: Arc<AtomicUsize>,
    connected: Mutex<HashSet<ParticipantId>>,
    factory: OnceCell<Arc<PeerFactory>>,
    lan: Arc<Mutex<Option<std::net::Ipv4Addr>>>,
    reports: Mutex<ViewerReports>,
    last_stats: Mutex<Option<StatsSnapshot>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
pub struct MediaHub {
    sh: Arc<Shared>,
}

impl std::fmt::Debug for MediaHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaHub").finish_non_exhaustive()
    }
}

impl MediaHub {
    pub fn new(runtime: Handle, settings: Settings) -> Self {
        Self {
            sh: Arc::new(Shared {
                runtime,
                settings,
                live: Mutex::new(None),
                generation: Mutex::new(0),
                status: Mutex::new(ShareStatus::default()),
                session: Mutex::new(None),
                peers: tokio::sync::Mutex::new(HashMap::new()),
                peer_count: Arc::new(AtomicUsize::new(0)),
                connected: Mutex::new(HashSet::new()),
                factory: OnceCell::new(),
                lan: Arc::new(Mutex::new(None)),
                reports: Mutex::new(ViewerReports::default()),
                last_stats: Mutex::new(None),
            }),
        }
    }

    /// Підключає заняття: учні отримують стан демонстрації й можуть запитувати медіа.
    pub fn attach(&self, session: &Session) {
        session.set_gateway(Arc::new(self.clone()));
        let status = {
            let mut status = lock(&self.sh.status);
            // Підсумок попередньої демонстрації не стосується нового заняття.
            if status.state != ShareState::Live {
                *status = ShareStatus::default();
            }
            *status
        };
        session.set_share(status);
        *lock(&self.sh.session) = Some(session.clone());
    }

    /// Нова пропозиція використовує адресу останньої успішної перевірки HTTP.
    pub fn set_lan(&self, ip: Option<std::net::Ipv4Addr>) {
        *lock(&self.sh.lan) = ip;
    }

    pub fn detach(&self) {
        self.set_lan(None);
        *lock(&self.sh.session) = None;
    }

    pub fn status(&self) -> ShareStatus {
        *lock(&self.sh.status)
    }

    fn set_status(&self, f: impl FnOnce(&mut ShareStatus)) {
        let status = {
            let mut s = lock(&self.sh.status);
            f(&mut s);
            *s
        };
        if let Some(session) = lock(&self.sh.session).as_ref() {
            session.set_share(status);
        }
    }

    /// Зупиняє кодування й закриває всі медіа-з'єднання.
    fn teardown(&self) {
        if let Some(cell) = lock(&self.sh.live).take() {
            cell.stop.store(true, Ordering::Relaxed);
            cell.wake.notify_all();
        }
        lock(&self.sh.reports).clear();
        *lock(&self.sh.last_stats) = None;
        let sh = self.sh.clone();
        self.sh.runtime.spawn(async move {
            let peers: Vec<Peer> = sh.peers.lock().await.drain().map(|(_, p)| p).collect();
            sh.peer_count.store(0, Ordering::Relaxed);
            lock(&sh.connected).clear();
            for p in peers {
                let _ = p.pc.close().await;
            }
        });
    }

    /// Раз на секунду: знімок метрик конвеєра; кожен п'ятий — у журнал.
    fn spawn_stats(&self, cell: Arc<LiveCell>) {
        let sh = self.sh.clone();
        self.sh.runtime.spawn(async move {
            let mut tick = tokio::time::interval(STATS_WINDOW);
            tick.tick().await;
            let mut last = Instant::now();
            let mut cpu_last = process_cpu_time();
            let mut n = 0u32;
            loop {
                tick.tick().await;
                if cell.stop.load(Ordering::Relaxed) {
                    return;
                }
                let now = Instant::now();
                let window = now - last;
                last = now;
                let mut snap = cell.stats.take(window, OUT_QUEUE - cell.tx.capacity());
                let cpu_now = process_cpu_time();
                if let (Some(a), Some(b)) = (cpu_last, cpu_now) {
                    snap.cpu_percent = Some((b - a).as_secs_f64() / window.as_secs_f64() * 100.0);
                }
                cpu_last = cpu_now;
                snap.rss_mb = process_rss_mb();
                snap.viewers = lock(&sh.reports).summary();
                n += 1;
                if n.is_multiple_of(STATS_LOG_EVERY) {
                    tracing::info!(target: "luna_media::stats", "{snap}");
                } else {
                    tracing::debug!(target: "luna_media::stats", "{snap}");
                }
                *lock(&sh.last_stats) = Some(snap);
            }
        });
    }

    async fn factory(&self) -> Result<Arc<PeerFactory>, MediaError> {
        let include_loopback = self.sh.settings.include_loopback;
        let lan = self.sh.lan.clone();
        self.sh
            .factory
            .get_or_try_init(|| async move {
                PeerFactory::new(
                    include_loopback,
                    Box::new(move |ip| include_loopback || lock(&lan).is_some_and(|v| ip == v)),
                )
                .map(Arc::new)
            })
            .await
            .cloned()
            .map_err(|error| {
                tracing::error!(%error, "не вдалося ініціалізувати WebRTC");
                MediaError::Unavailable
            })
    }

    async fn answer_inner(
        &self,
        participant: ParticipantId,
        offer: String,
    ) -> Result<String, MediaError> {
        let cell = lock(&self.sh.live).clone().ok_or(MediaError::NotLive)?;
        let expected = *lock(&self.sh.lan);
        if !self.sh.settings.include_loopback && expected.is_none() {
            return Err(MediaError::Unavailable);
        }
        let offer = sdp::strip_mdns_candidates(&offer);
        if !sdp::looks_like_offer(&offer) {
            return Err(MediaError::BadOffer);
        }
        let factory = self.factory().await?;
        let keyframe_cell = cell.clone();
        let pc = factory
            .new_peer(
                &cell.tracks,
                Arc::new(move || keyframe_cell.request_keyframe()),
            )
            .await
            .map_err(|error| {
                tracing::error!(%error, "не вдалося створити медіа-з'єднання");
                MediaError::Unavailable
            })?;
        self.watch_state(&pc, participant, cell.generation);

        let negotiated = async {
            pc.set_remote_description(
                RTCSessionDescription::offer(offer).map_err(|_| MediaError::BadOffer)?,
            )
            .await
            .map_err(|error| {
                tracing::info!(%error, "пропозицію учня відхилено");
                MediaError::BadOffer
            })?;
            let answer = pc.create_answer(None).await.map_err(|error| {
                tracing::info!(%error, "не вдалося створити відповідь");
                MediaError::BadOffer
            })?;
            let mut gathered = pc.gathering_complete_promise().await;
            pc.set_local_description(answer)
                .await
                .map_err(|_| MediaError::Unavailable)?;
            if tokio::time::timeout(Duration::from_secs(3), gathered.recv())
                .await
                .is_err()
            {
                tracing::warn!("Час збору ICE вичерпано");
            }
            pc.local_description()
                .await
                .map(|d| d.sdp)
                .ok_or(MediaError::Unavailable)
        }
        .await;
        let answer = match negotiated {
            Ok(a) => a,
            Err(e) => {
                let _ = pc.close().await;
                return Err(e);
            }
        };

        for candidate in answer
            .lines()
            .filter(|line| line.starts_with("a=candidate:"))
        {
            tracing::info!(%participant, %candidate, "Кандидат ICE у відповіді WebRTC");
        }
        if let Some(ip) = expected {
            let advertised = answer
                .lines()
                .filter(|line| line.starts_with("a=candidate:"))
                .any(|line| line.split_whitespace().nth(4) == Some(ip.to_string().as_str()));
            if !advertised || *lock(&self.sh.lan) != expected {
                tracing::warn!(%ip,"ICE не підтвердив актуальну адресу");
                if let Err(error) = pc.close().await {
                    tracing::warn!(%error,"Не вдалося закрити WebRTC");
                }
                return Err(MediaError::Unavailable);
            }
        }
        // Трансляцію могли завершити, поки тривали переговори.
        let still_live = lock(&self.sh.live)
            .as_ref()
            .is_some_and(|c| c.generation == cell.generation);
        if !still_live {
            let _ = pc.close().await;
            return Err(MediaError::NotLive);
        }
        let old = {
            let mut peers = self.sh.peers.lock().await;
            let old = peers.insert(
                participant,
                Peer {
                    generation: cell.generation,
                    pc,
                },
            );
            self.sh.peer_count.store(peers.len(), Ordering::Relaxed);
            old
        };
        if let Some(old) = old {
            let _ = old.pc.close().await;
        }
        // Новий учень починає з ключового кадру.
        cell.request_keyframe();
        Ok(answer)
    }

    fn watch_state(&self, pc: &Arc<RTCPeerConnection>, id: ParticipantId, generation: u64) {
        let this = self.clone();
        let weak = Arc::downgrade(pc);
        pc.on_peer_connection_state_change(Box::new(move |state| {
            let this = this.clone();
            let weak = weak.clone();
            Box::pin(async move {
                tracing::info!(%id,?state,"Стан WebRTC");
                match state {
                    RTCPeerConnectionState::Connected => {
                        // Лише якщо це з'єднання досі актуальне для учасника.
                        let current = {
                            let peers = this.sh.peers.lock().await;
                            peers.get(&id).is_some_and(|p| {
                                p.generation == generation
                                    && weak.upgrade().is_some_and(|pc| Arc::ptr_eq(&pc, &p.pc))
                            })
                        };
                        if current {
                            lock(&this.sh.connected).insert(id);
                            // Пакети, надіслані до завершення рукостискання, втрачені: учневі
                            // потрібен свіжий ключовий кадр саме тепер.
                            if let Some(cell) = lock(&this.sh.live).as_ref() {
                                cell.request_keyframe();
                            }
                        }
                    }
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                        let mut peers = this.sh.peers.lock().await;
                        let same = peers.get(&id).is_some_and(|p| {
                            weak.upgrade().is_none_or(|pc| Arc::ptr_eq(&pc, &p.pc))
                        });
                        if same {
                            if state == RTCPeerConnectionState::Failed
                                && let Some(session) = lock(&this.sh.session).as_ref() {
                                    session.report_network_error("Збій WebRTC. Перевірте Wi-Fi та UDP 50000–50199 або змініть мережу.");
                                }
                            peers.remove(&id);
                            this.sh.peer_count.store(peers.len(), Ordering::Relaxed);
                            lock(&this.sh.connected).remove(&id);
                        }
                        drop(peers);
                        if let Some(pc) = weak.upgrade() {
                            let _ = pc.close().await;
                        }
                    }
                    _ => {}
                }
            })
        }));
    }
}

impl MediaSink for MediaHub {
    fn video(&self, frame: &VideoFrame) {
        let cell = lock(&self.sh.live).clone();
        if let Some(cell) = cell {
            cell.on_video(frame);
        }
    }

    fn audio(&self, chunk: &AudioChunk) {
        let cell = lock(&self.sh.live).clone();
        if let Some(cell) = cell {
            cell.on_audio(chunk);
        }
    }
}

impl Broadcast for MediaHub {
    fn go_live(&self, audio: bool, profile: VideoProfile) {
        self.teardown();
        let generation = {
            let mut g = lock(&self.sh.generation);
            *g += 1;
            *g
        };
        let limits = self.sh.settings.limits_override.unwrap_or(profile.limits());
        let tracks = Tracks::new();
        let stats = Arc::new(Counters::default());
        let (tx, mut rx) = mpsc::channel::<Out>(OUT_QUEUE);
        let writer_tracks = tracks.clone();
        let writer_stats = stats.clone();
        // Єдиний запис кожного семпла: пакетизація одна, розсилка — у всі з'єднання.
        self.sh.runtime.spawn(async move {
            while let Some(out) = rx.recv().await {
                let result = match out {
                    Out::Video(s) => {
                        writer_stats.sent.fetch_add(1, Ordering::Relaxed);
                        writer_stats
                            .sent_bytes
                            .fetch_add(s.data.len() as u64, Ordering::Relaxed);
                        writer_tracks.video.write_sample(&s).await
                    }
                    Out::Audio(s) => writer_tracks.audio.write_sample(&s).await,
                };
                if let Err(error) = result {
                    tracing::debug!(%error, "запис медіа-семпла не вдався");
                }
            }
        });
        let audio_encoder = if audio {
            AudioEncoder::new()
                .map_err(|error| tracing::error!(%error, "не вдалося створити аудіокодувальник"))
                .ok()
        } else {
            None
        };
        let has_audio = audio_encoder.is_some();
        let cell = Arc::new(LiveCell {
            generation,
            limits,
            tracks,
            tx,
            peers: self.sh.peer_count.clone(),
            stop: AtomicBool::new(false),
            stats,
            last_accepted: Mutex::new(None),
            slot: Mutex::new(Slot {
                pending: None,
                idr_pending: true,
            }),
            wake: Condvar::new(),
            audio: Mutex::new(audio_encoder),
        });
        let encoder = cell.clone();
        thread::Builder::new()
            .name("luna-video-encode".into())
            .spawn(move || encoder.encode_loop())
            .expect("не вдалося створити потік кодування відео");
        self.spawn_stats(cell.clone());
        tracing::info!(
            ?profile,
            width = limits.max_width,
            height = limits.max_height,
            fps = limits.fps,
            bitrate = limits.bitrate_bps,
            "демонстрація для учнів розпочата"
        );
        *lock(&self.sh.live) = Some(cell);
        self.set_status(|s| {
            s.state = ShareState::Live;
            s.audio = has_audio;
        });
    }

    fn audio_lost(&self) {
        if self.status().state != ShareState::Live {
            return;
        }
        if let Some(cell) = lock(&self.sh.live).as_ref() {
            *lock(&cell.audio) = None;
        }
        self.set_status(|s| s.audio = false);
    }

    fn source_lost(&self) {
        if self.status().state != ShareState::Live {
            return;
        }
        self.teardown();
        self.set_status(|s| {
            s.state = ShareState::SourceLost;
            s.audio = false;
        });
    }

    fn stop(&self) {
        let was_live = self.status().state == ShareState::Live;
        self.teardown();
        if was_live {
            self.set_status(|s| {
                s.state = ShareState::Ended;
                s.audio = false;
            });
        }
    }

    fn viewers(&self) -> usize {
        lock(&self.sh.connected).len()
    }

    fn stats(&self) -> Option<StatsSnapshot> {
        lock(&self.sh.last_stats).clone()
    }
}

impl MediaGateway for MediaHub {
    fn answer(
        &self,
        participant: ParticipantId,
        offer_sdp: String,
    ) -> MediaFuture<'_, Result<String, MediaError>> {
        Box::pin(self.answer_inner(participant, offer_sdp))
    }

    fn close(&self, participant: ParticipantId) {
        let sh = self.sh.clone();
        self.sh.runtime.spawn(async move {
            let peer = {
                let mut peers = sh.peers.lock().await;
                let p = peers.remove(&participant);
                sh.peer_count.store(peers.len(), Ordering::Relaxed);
                p
            };
            lock(&sh.connected).remove(&participant);
            lock(&sh.reports).remove(&participant);
            if let Some(p) = peer {
                let _ = p.pc.close().await;
            }
        });
    }

    fn viewer_stats(&self, participant: ParticipantId, stats: luna_protocol::ViewerStats) {
        if lock(&self.sh.live).is_some() {
            lock(&self.sh.reports).insert(participant, stats);
        }
    }
}
