//! Системний звук через PipeWire: монітор пристрою виведення (sink).
//!
//! Мікрофон виключено свідомо: після підключення потік **перевіряється за
//! графом** — його джерелом зобов'язаний бути вузол `Audio/Sink`. Інакше захоплення
//! зупиняється з [`CaptureError::AudioSourceMismatch`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use luna_capture_api::{
    AudioChunk, AudioSourceInfo, CaptureError, Result, StatusEvent, StreamKind, Timestamp,
    TimestampQuality,
};
use pipewire as pw;
use pw::{
    properties::properties,
    spa::{
        buffer::meta::{MetaHeader, MetaHeaderFlags},
        param::{
            ParamType,
            audio::{AudioFormat, AudioInfoRaw},
            format::{MediaSubtype, MediaType},
        },
        pod::Pod,
        utils::Direction,
    },
    stream::{StreamFlags, StreamRc, StreamState},
};

use crate::clock::{now_ns, plausible_native_pts};
use crate::graph::{GraphWatcher, be, connect_default, roundtrip};

/// Місткість черги чанків (~20 мс кожен → близько 5 с запасу).
pub(crate) const AUDIO_QUEUE: usize = 256;

pub(crate) struct AudioWorker {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AudioWorker {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn start(
    tx: SyncSender<AudioChunk>,
    status: Sender<StatusEvent>,
) -> Result<(AudioWorker, AudioSourceInfo)> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let stop_t = stop.clone();
    let join = thread::Builder::new()
        .name("luna-pw-audio".into())
        .spawn(move || {
            if let Err(e) = run(tx, status.clone(), stop_t, &ready_tx) {
                // Якщо помилка сталася до готовності — віддати її викликачеві.
                if ready_tx.send(Err(e)).is_err() {
                    let _ = status.send(StatusEvent::Ended {
                        stream: StreamKind::Audio,
                        reason: "збій аудіопотоку".into(),
                    });
                }
            }
        })
        .map_err(be)?;
    let mut worker = AudioWorker {
        stop,
        join: Some(join),
    };
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(info)) => Ok((worker, info)),
        Ok(Err(e)) => {
            worker.stop();
            Err(e)
        }
        Err(_) => {
            worker.stop();
            Err(CaptureError::Backend(
                "аудіопотік не запустився за 10 с".into(),
            ))
        }
    }
}

struct Shared {
    rate: Cell<u32>,
    channels: Cell<u32>,
    seq: Cell<u64>,
    dropped: Cell<u64>,
}

fn run(
    tx: SyncSender<AudioChunk>,
    status: Sender<StatusEvent>,
    stop: Arc<AtomicBool>,
    ready: &Sender<Result<AudioSourceInfo>>,
) -> Result<()> {
    let (main_loop, _ctx, core) = connect_default()?;
    let watcher = GraphWatcher::new(&core)?;
    roundtrip(&main_loop, &core, Duration::from_secs(3))?;
    if watcher.graph.borrow().sink_count() == 0 {
        return Err(CaptureError::NoAudioSink);
    }

    let stream = StreamRc::new(
        core.clone(),
        "luna-system-audio",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::APP_NAME => "Luna",
            // Просимо монітор пристрою виведення (а не джерело-мікрофон).
            *pw::keys::STREAM_CAPTURE_SINK => "true",
            // 1024 кадри @ 48 кГц ≈ 21 мс: компроміс між затримкою й навантаженням.
            *pw::keys::NODE_LATENCY => "1024/48000",
        },
    )
    .map_err(be)?;

    let shared = Rc::new(Shared {
        rate: Cell::new(0),
        channels: Cell::new(0),
        seq: Cell::new(0),
        dropped: Cell::new(0),
    });
    let state: Rc<RefCell<StreamState>> = Rc::new(RefCell::new(StreamState::Unconnected));
    let fmt = Rc::new(RefCell::new(AudioInfoRaw::new()));

    // Вузол-sink, чий монітор ми слухаємо; до перевірки джерела — None, і звук відкидається.
    let sink_id: Rc<Cell<Option<u32>>> = Rc::new(Cell::new(None));

    let _listener = {
        let (sh, st, fm, stm) = (shared.clone(), state.clone(), fmt.clone(), status.clone());
        let (graph, sink_cell) = (watcher.graph.clone(), sink_id.clone());
        stream
            .add_local_listener_with_user_data(())
            .state_changed(move |_, _, _, new| {
                *st.borrow_mut() = new;
            })
            .param_changed(move |_, _, id, param| {
                let Some(param) = param else { return };
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let Ok((mt, ms)) = pw::spa::param::format_utils::parse_format(param) else {
                    return;
                };
                if mt != MediaType::Audio || ms != MediaSubtype::Raw {
                    return;
                }
                let mut info = fm.borrow_mut();
                if info.parse(param).is_ok() {
                    sh.rate.set(info.rate());
                    sh.channels.set(info.channels());
                }
            })
            .process(move |stream, _| {
                let arrival = now_ns();
                let (rate, ch) = (shared.rate.get(), shared.channels.get());
                let Some(mut buf) = stream.dequeue_buffer() else {
                    return;
                };
                if rate == 0 || ch == 0 {
                    return;
                }
                let header = buf
                    .find_meta::<MetaHeader>()
                    .map(|h| (h.pts(), h.flags(), h.seq()));
                let datas = buf.datas_mut();
                let Some(d) = datas.first_mut() else { return };
                let (off, size) = (d.chunk().offset() as usize, d.chunk().size() as usize);
                let Some(raw) = d.data() else { return };
                if size == 0 || off + size > raw.len() {
                    return;
                }
                let bytes = &raw[off..off + size];
                let frames = bytes.len() / (4 * ch as usize);
                if frames == 0 {
                    return;
                }
                let samples: Vec<f32> = bytes[..frames * ch as usize * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b))
                    .collect();

                let time = stream.time().ok();
                let ns_per_tick = |t: &pw::stream::Time| {
                    let r = t.rate();
                    r.num as f64 * 1e9 / r.denom.max(1) as f64
                };
                // 1) мітка з буфера, якщо вона правдоподібна;
                // 2) інакше з годинника потоку з компенсацією затримки захоплення;
                // 3) інакше — момент надходження.
                let pts = match header {
                    Some((p, _, _)) if plausible_native_pts(p, arrival) => Timestamp {
                        pts_ns: p,
                        quality: TimestampQuality::Native,
                    },
                    _ => match &time {
                        Some(t) if t.now() > 0 => {
                            let latency_ticks = t.delay() + frames as i64;
                            let ns = (latency_ticks as f64 * ns_per_tick(t)) as i64;
                            Timestamp {
                                pts_ns: t.now() - ns,
                                quality: TimestampQuality::Derived,
                            }
                        }
                        _ => Timestamp {
                            pts_ns: arrival - (frames as i64 * 1_000_000_000 / rate as i64),
                            quality: TimestampQuality::Arrival,
                        },
                    },
                };
                if tracing::enabled!(tracing::Level::TRACE) {
                    tracing::trace!(
                        arrival,
                        ?header,
                        frames,
                        now = time.as_ref().map(|t| t.now()),
                        delay = time.as_ref().map(|t| t.delay()),
                        ticks = time.as_ref().map(|t| t.ticks()),
                        queued = time.as_ref().map(|t| t.queued()),
                        "audio buffer"
                    );
                }

                let Some(sink) = sink_cell.get() else { return };
                // Момент відтворення звуку = час у графі + затримка пристрою виведення.
                let out_lat = graph
                    .borrow()
                    .sink_latency
                    .get(&sink)
                    .map(|l| l.total_ns(frames as u32, rate))
                    .unwrap_or(0);
                let pts = Timestamp {
                    pts_ns: pts.pts_ns + out_lat,
                    quality: pts.quality,
                };

                let seq = shared.seq.get();
                shared.seq.set(seq + 1);
                let chunk = AudioChunk {
                    pts,
                    seq,
                    sample_rate: rate,
                    channels: ch as u16,
                    frames: frames as u32,
                    samples,
                    discontinuity: header
                        .map(|(_, f, _)| f.contains(MetaHeaderFlags::DISCONT))
                        .unwrap_or(false),
                };
                match tx.try_send(chunk) {
                    Ok(()) => {
                        let n = shared.dropped.replace(0);
                        if n > 0 {
                            let _ = stm.send(StatusEvent::Dropped {
                                stream: StreamKind::Audio,
                                count: n,
                            });
                        }
                    }
                    Err(TrySendError::Full(_)) => shared.dropped.set(shared.dropped.get() + 1),
                    Err(TrySendError::Disconnected(_)) => {}
                }
            })
            .register()
            .map_err(be)?
    };

    // Просимо f32 (interleaved); частоту й канали обирає граф.
    let mut want = AudioInfoRaw::new();
    want.set_format(AudioFormat::F32LE);
    let obj = pw::spa::pod::Object {
        type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: want.into(),
    };
    let bytes = pw::spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pw::spa::pod::Value::Object(obj),
    )
    .map_err(be)?
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&bytes).ok_or_else(|| be("pod формату"))?];
    stream
        .connect(
            Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(be)?;

    // Чекаємо на Streaming.
    let lp = main_loop.loop_();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match &*state.borrow() {
            StreamState::Streaming => break,
            StreamState::Error(e) => return Err(CaptureError::Backend(format!("аудіопотік: {e}"))),
            _ => {}
        }
        if Instant::now() > deadline || stop.load(Ordering::Acquire) {
            return Err(CaptureError::Backend(
                "аудіопотік не перейшов у Streaming".into(),
            ));
        }
        lp.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
    }

    // Доказ джерела: хто пише в наш вузол?
    roundtrip(&main_loop, &core, Duration::from_secs(3))?;
    let my_node = stream.node_id();
    let info = {
        let g = watcher.graph.borrow();
        let producers = g.producers_of(my_node);
        match producers.as_slice() {
            [] => {
                return Err(CaptureError::AudioSourceMismatch(
                    "потік не підключено до жодного вузла".into(),
                ));
            }
            ps if ps.iter().all(|(_, n)| n.class == "Audio/Sink") => {
                let (sid, n) = &ps[0];
                sink_id.set(Some(*sid));
                let lat = g
                    .sink_latency
                    .get(sid)
                    .map(|l| l.total_ns(1024, shared_rate(&fmt).max(1)));
                AudioSourceInfo {
                    output_latency_ns: lat,
                    node_name: n.name.clone(),
                    description: n.description.clone(),
                    sample_rate: shared_rate(&fmt),
                    channels: fmt.borrow().channels() as u16,
                }
            }
            ps => {
                let found: Vec<String> = ps
                    .iter()
                    .map(|(_, n)| format!("{} [{}]", n.name, n.class))
                    .collect();
                return Err(CaptureError::AudioSourceMismatch(found.join(", ")));
            }
        }
    };
    let _ = ready.send(Ok(info));

    while !stop.load(Ordering::Acquire) {
        lp.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(50)));
        if let StreamState::Error(e) = &*state.borrow() {
            let _ = status.send(StatusEvent::Ended {
                stream: StreamKind::Audio,
                reason: e.clone(),
            });
            break;
        }
    }
    let _ = stream.disconnect();
    Ok(())
}

fn shared_rate(fmt: &Rc<RefCell<AudioInfoRaw>>) -> u32 {
    fmt.borrow().rate()
}
