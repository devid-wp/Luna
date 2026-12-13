//! Вузол трансляції: приймає кадри й звук, кодує їх один раз і роздає всім учням.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
use crate::video::{VideoEncoder, VideoLimits, Yuv, convert};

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
    fn go_live(&self, audio: bool);
    /// Системний звук зник; відео триває.
    fn audio_lost(&self);
    /// Джерело відео зникло: учні бачать відповідний стан, медіа закрито.
    fn source_lost(&self);
    /// Вчитель завершив демонстрацію: медіа закрито, ресурси звільнено.
    fn stop(&self);
    /// Скільком учням медіа фактично доставляється (з'єднання встановлено).
    fn viewers(&self) -> usize;
}

/// Трансляція, що нікуди нічого не передає (тести й режим без мережі).
#[derive(Debug, Default, Clone, Copy)]
pub struct NullBroadcast;

impl MediaSink for NullBroadcast {
    fn video(&self, _frame: &VideoFrame) {}
    fn audio(&self, _chunk: &AudioChunk) {}
}

impl Broadcast for NullBroadcast {
    fn go_live(&self, _audio: bool) {}
    fn audio_lost(&self) {}
    fn source_lost(&self) {}
    fn stop(&self) {}
    fn viewers(&self) -> usize {
        0
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Settings {
    pub limits: VideoLimits,
    /// Лише для тестів: дозволити loopback-кандидатів ICE.
    pub include_loopback: bool,
}

/// Ключовий кадр принаймні раз на стільки — підстраховка від втрат.
const KEYFRAME_EVERY: Duration = Duration::from_secs(5);
/// Якщо екран не змінюється, повторно кодуємо останній кадр раз на стільки,
/// щоб потік не «завмирав» і новий учень одразу отримував картинку.
const IDLE_REFRESH: Duration = Duration::from_secs(1);

enum Out {
    Video(Sample),
    Audio(Sample),
}

struct LiveInner {
    encoder: Option<VideoEncoder>,
    last: Option<Yuv>,
    idr_pending: bool,
    last_keyframe: Instant,
    last_encoded: Instant,
    last_sample: Instant,
    audio: Option<AudioEncoder>,
}

/// Одна трансляція: свої треки, кодувальники й канал запису.
struct LiveCell {
    generation: u64,
    limits: VideoLimits,
    tracks: Tracks,
    tx: mpsc::Sender<Out>,
    peers: Arc<AtomicUsize>,
    stop: AtomicBool,
    started: Instant,
    inner: Mutex<LiveInner>,
}

impl LiveCell {
    fn inner(&self) -> MutexGuard<'_, LiveInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn request_keyframe(&self) {
        self.inner().idr_pending = true;
    }

    fn on_video(&self, frame: &VideoFrame) {
        let Some(yuv) = convert(frame, &self.limits) else {
            return;
        };
        let mut g = self.inner();
        g.last = Some(yuv);
        if self.peers.load(Ordering::Relaxed) > 0 {
            self.encode_last(&mut g);
        }
    }

    fn on_audio(&self, chunk: &AudioChunk) {
        if self.peers.load(Ordering::Relaxed) == 0 {
            return;
        }
        let mut g = self.inner();
        let Some(enc) = g.audio.as_mut() else {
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

    /// Кодує останній кадр і віддає його в канал запису.
    fn encode_last(&self, g: &mut LiveInner) {
        let Some(yuv) = g.last.take() else {
            return;
        };
        let size = (yuv.width, yuv.height);
        if g.encoder.as_ref().is_none_or(|e| e.size() != size) {
            match VideoEncoder::new(size, self.limits) {
                Ok(enc) => {
                    g.encoder = Some(enc);
                    g.idr_pending = true;
                }
                Err(error) => {
                    tracing::error!(%error, "не вдалося створити відеокодувальник");
                    g.last = Some(yuv);
                    return;
                }
            }
        }
        let now = Instant::now();
        let force = g.idr_pending || now.duration_since(g.last_keyframe) >= KEYFRAME_EVERY;
        let millis = now.duration_since(self.started).as_millis() as u64;
        let enc = g.encoder.as_mut().expect("кодувальник створено вище");
        if force {
            enc.force_keyframe();
        }
        match enc.encode(&yuv, millis) {
            Ok(bytes) if !bytes.is_empty() => {
                if force {
                    g.idr_pending = false;
                    g.last_keyframe = now;
                }
                let duration = now
                    .duration_since(g.last_sample)
                    .clamp(Duration::from_millis(1), Duration::from_secs(1));
                g.last_sample = now;
                g.last_encoded = now;
                let sample = Sample {
                    data: Bytes::from(bytes),
                    duration,
                    ..Default::default()
                };
                if self.tx.try_send(Out::Video(sample)).is_err() {
                    tracing::debug!("черга відео заповнена, кадр відкинуто");
                }
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "не вдалося закодувати кадр"),
        }
        g.last = Some(yuv);
    }

    /// Фоновий потік: повторне кодування за запитом ключового кадру й для статичного екрана.
    fn keepalive(self: Arc<Self>) {
        while !self.stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
            if self.peers.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let mut g = self.inner();
            if g.last.is_some() && (g.idr_pending || g.last_encoded.elapsed() >= IDLE_REFRESH) {
                self.encode_last(&mut g);
            }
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

    pub fn detach(&self) {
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
        }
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

    async fn factory(&self) -> Result<Arc<PeerFactory>, MediaError> {
        let include_loopback = self.sh.settings.include_loopback;
        self.sh
            .factory
            .get_or_try_init(|| async move { PeerFactory::new(include_loopback).map(Arc::new) })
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
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.recv()).await;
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
    fn go_live(&self, audio: bool) {
        self.teardown();
        let generation = {
            let mut g = lock(&self.sh.generation);
            *g += 1;
            *g
        };
        let tracks = Tracks::new();
        let (tx, mut rx) = mpsc::channel::<Out>(256);
        let writer_tracks = tracks.clone();
        // Єдиний запис кожного семпла: пакетизація одна, розсилка — у всі з'єднання.
        self.sh.runtime.spawn(async move {
            while let Some(out) = rx.recv().await {
                let result = match out {
                    Out::Video(s) => writer_tracks.video.write_sample(&s).await,
                    Out::Audio(s) => writer_tracks.audio.write_sample(&s).await,
                };
                if let Err(error) = result {
                    tracing::debug!(%error, "запис медіа-семпла не вдався");
                }
            }
        });
        let now = Instant::now();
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
            limits: self.sh.settings.limits,
            tracks,
            tx,
            peers: self.sh.peer_count.clone(),
            stop: AtomicBool::new(false),
            started: now,
            inner: Mutex::new(LiveInner {
                encoder: None,
                last: None,
                idr_pending: true,
                last_keyframe: now,
                last_encoded: now,
                last_sample: now,
                audio: audio_encoder,
            }),
        });
        let keepalive = cell.clone();
        thread::Builder::new()
            .name("luna-video-keepalive".into())
            .spawn(move || keepalive.keepalive())
            .expect("не вдалося створити потік підтримки відео");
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
            cell.inner().audio = None;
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
            if let Some(p) = peer {
                let _ = p.pc.close().await;
            }
        });
    }
}
