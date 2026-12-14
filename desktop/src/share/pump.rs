//! Читання медіа з `CaptureSession`. Кадри й звук ідуть у [`MediaSink`] —
//! медіаконвеєр (`luna-media`: кодування й WebRTC).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use luna_capture_api::{AudioChunk, VideoFrame};
use luna_media::MediaSink;
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::preview;

pub type PreviewFn = Arc<dyn Fn(SharedPixelBuffer<Rgba8Pixel>) + Send + Sync>;

#[derive(Default)]
pub struct Stats {
    pub video_frames: AtomicU64,
    pub audio_chunks: AtomicU64,
    pub width: AtomicU32,
    pub height: AtomicU32,
}

impl Stats {
    pub fn frames(&self) -> u64 {
        self.video_frames.load(Ordering::Relaxed)
    }
    pub fn size(&self) -> Option<(u32, u32)> {
        let (w, h) = (
            self.width.load(Ordering::Relaxed),
            self.height.load(Ordering::Relaxed),
        );
        (w > 0 && h > 0).then_some((w, h))
    }
}

const POLL: Duration = Duration::from_millis(100);
const PREVIEW_INTERVAL: Duration = Duration::from_millis(250);

/// Скринька на один кадр для попереднього перегляду: новий кадр замінює старий.
#[derive(Default)]
struct PreviewSlot {
    frame: Mutex<Option<VideoFrame>>,
    wake: Condvar,
}

pub struct Pump {
    stop: Arc<AtomicBool>,
    preview: Arc<PreviewSlot>,
    threads: Vec<JoinHandle<()>>,
    pub stats: Arc<Stats>,
}

impl Pump {
    pub fn start(
        video: Option<Receiver<VideoFrame>>,
        audio: Option<Receiver<AudioChunk>>,
        sink: Arc<dyn MediaSink>,
        preview: PreviewFn,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        let slot = Arc::new(PreviewSlot::default());
        let mut threads = Vec::new();
        if let Some(rx) = video {
            let (stop, stats, sink, slot) =
                (stop.clone(), stats.clone(), sink.clone(), slot.clone());
            let preview_stop = stop.clone();
            let preview_slot = slot.clone();
            // Читання кадрів: лише передача в трансляцію (вона сама обмежує частоту)
            // і зрідка — кадр у скриньку перегляду. Тут нічого не малюється.
            threads.push(spawn("luna-video-pump", move || {
                let mut last_preview: Option<Instant> = None;
                while let Some(frame) = next(&rx, &stop) {
                    stats.width.store(frame.width, Ordering::Relaxed);
                    stats.height.store(frame.height, Ordering::Relaxed);
                    sink.video(&frame);
                    stats.video_frames.fetch_add(1, Ordering::Relaxed);
                    if last_preview.is_none_or(|t| t.elapsed() >= PREVIEW_INTERVAL) {
                        last_preview = Some(Instant::now());
                        // Кадр переміщується без копіювання; незабраний старий замінюється.
                        *slot.frame.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame);
                        slot.wake.notify_one();
                    }
                }
            }));
            let (stop, slot) = (preview_stop, preview_slot);
            // Попередній перегляд — окремий потік: повільне малювання не гальмує трансляцію.
            threads.push(spawn("luna-preview", move || {
                while !stop.load(Ordering::Relaxed) {
                    let frame = {
                        let guard = slot.frame.lock().unwrap_or_else(PoisonError::into_inner);
                        let (mut guard, _) = slot
                            .wake
                            .wait_timeout_while(guard, POLL, |f| {
                                f.is_none() && !stop.load(Ordering::Relaxed)
                            })
                            .unwrap_or_else(PoisonError::into_inner);
                        guard.take()
                    };
                    if let Some(image) = frame.as_ref().and_then(preview::render) {
                        preview(image);
                    }
                }
            }));
        }
        if let Some(rx) = audio {
            let (stop, stats) = (stop.clone(), stats.clone());
            threads.push(spawn("luna-audio-pump", move || {
                while let Some(chunk) = next(&rx, &stop) {
                    sink.audio(&chunk);
                    stats.audio_chunks.fetch_add(1, Ordering::Relaxed);
                }
            }));
        }
        Self {
            stop,
            preview: slot,
            threads,
            stats,
        }
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.preview.wake.notify_all();
    }

    /// Зупиняє й чекає потоки читання (не довше за один інтервал опитування).
    pub fn join(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.request_stop();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Потоки читання не переживають свою демонстрацію, навіть якщо її не закрили явно.
impl Drop for Pump {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .expect("не вдалося створити потік читання медіа")
}

/// Наступний елемент, або `None`, коли треба зупинитись (запит або кінець потоку).
fn next<T>(rx: &Receiver<T>, stop: &AtomicBool) -> Option<T> {
    loop {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match rx.recv_timeout(POLL) {
            Ok(v) => return Some(v),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
}
