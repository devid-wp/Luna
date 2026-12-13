//! Видео из PipeWire-узла, выданного порталом. Метка кадра — `SPA_META_Header.pts`
//! (время от композитора в `CLOCK_MONOTONIC`); без неё — время прихода, с
//! пометкой качества `Arrival`.

use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use luna_capture_api::{
    CaptureError, FrameData, PixelFormat, Result, StatusEvent, StreamKind, Timestamp,
    TimestampQuality, VideoFrame,
};
use pipewire as pw;
use pw::spa::buffer::DataType;
use pw::spa::pod::{ChoiceValue, Object, Property, PropertyFlags, Value};
use pw::spa::sys as spa_sys;
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Id};
use pw::{
    context::ContextRc,
    main_loop::MainLoopRc,
    properties::properties,
    spa::{
        buffer::meta::{MetaHeader, MetaHeaderFlags},
        param::{
            ParamType,
            format::{FormatProperties, MediaSubtype, MediaType},
            video::{VideoFormat, VideoInfoRaw},
        },
        pod::{Pod, serialize::PodSerializer},
        utils::{Direction, Fraction, Rectangle, SpaTypes},
    },
    stream::{StreamFlags, StreamRc, StreamState},
};

use crate::clock::{now_ns, plausible_native_pts};
use crate::dmabuf::{ALL_MODES, CopyMode, copy_pixels, mode_from_env};
use crate::graph::be;

/// Ёмкость очереди кадров: больше смысла нет — кодировщик либо успевает, либо нет.
pub(crate) const VIDEO_QUEUE: usize = 4;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Negotiated {
    pub width: u32,
    pub height: u32,
}

pub(crate) struct VideoWorker {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl VideoWorker {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for VideoWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn start(
    fd: OwnedFd,
    node_id: u32,
    tx: SyncSender<VideoFrame>,
    status: Sender<StatusEvent>,
) -> Result<(VideoWorker, Negotiated)> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let stop_t = stop.clone();
    let join = thread::Builder::new()
        .name("luna-pw-video".into())
        .spawn(move || {
            if let Err(e) = run(fd, node_id, tx, status.clone(), stop_t, &ready_tx)
                && ready_tx.send(Err(e)).is_err()
            {
                let _ = status.send(StatusEvent::Ended {
                    stream: StreamKind::Video,
                    reason: "сбой видеопотока".into(),
                });
            }
        })
        .map_err(be)?;
    let mut worker = VideoWorker {
        stop,
        join: Some(join),
    };
    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(n)) => Ok((worker, n)),
        Ok(Err(e)) => {
            worker.stop();
            Err(e)
        }
        Err(_) => {
            worker.stop();
            Err(CaptureError::Backend(
                "видеопоток не договорился о формате за 10 с".into(),
            ))
        }
    }
}

fn map_format(f: VideoFormat) -> Option<PixelFormat> {
    Some(match f {
        VideoFormat::BGRx => PixelFormat::Bgrx,
        VideoFormat::BGRA => PixelFormat::Bgra,
        VideoFormat::RGBx => PixelFormat::Rgbx,
        VideoFormat::RGBA => PixelFormat::Rgba,
        _ => return None,
    })
}

struct Shared {
    info: RefCell<VideoInfoRaw>,
    seq: Cell<u64>,
    dropped: Cell<u64>,
    header_seen: Cell<bool>,
    copy_ns_sum: Cell<u64>,
    copy_ns_max: Cell<u64>,
    copied: Cell<u64>,
    callbacks: Cell<u64>,
    mode: (CopyMode, bool),
    mode_ns: RefCell<[(u64, u64); 4]>,
    zero_size: Cell<u64>,
    corrupted: Cell<u64>,
}

/// `DRM_FORMAT_MOD_LINEAR`: единственный модификатор, который безопасно читать с CPU.
const MOD_LINEAR: i64 = 0;

fn format_object(with_modifier: bool) -> Object {
    let mut props = vec![
        pw::spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pw::spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pw::spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        ),
    ];
    if with_modifier {
        // Предлагаем только LINEAR: композитор выделит dmabuf, который можно
        // отобразить в память CPU. Нелинейные (тайловые) модификаторы без
        // GPU-импорта прочитать нельзя.
        props.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: MOD_LINEAR,
                    alternatives: vec![MOD_LINEAR],
                },
            ))),
        });
    }
    props.push(pw::spa::pod::property!(
        FormatProperties::VideoSize,
        Choice,
        Range,
        Rectangle,
        Rectangle {
            width: 1920,
            height: 1080
        },
        Rectangle {
            width: 1,
            height: 1
        },
        Rectangle {
            width: 16384,
            height: 16384
        }
    ));
    props.push(pw::spa::pod::property!(
        FormatProperties::VideoFramerate,
        Choice,
        Range,
        Fraction,
        Fraction { num: 60, denom: 1 },
        Fraction { num: 0, denom: 1 },
        Fraction { num: 240, denom: 1 }
    ));
    Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: props,
    }
}

fn pod_bytes(obj: Object) -> Result<Vec<u8>> {
    Ok(
        PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
            .map_err(be)?
            .0
            .into_inner(),
    )
}

/// Ответ на согласованный формат: какие типы буферов принимаем + заголовок.
fn buffers_and_meta() -> Result<(Vec<u8>, Vec<u8>)> {
    let mask = (1i32 << DataType::DmaBuf.as_raw())
        | (1 << DataType::MemFd.as_raw())
        | (1 << DataType::MemPtr.as_raw());
    let buffers = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                spa_sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: 4,
                        min: 2,
                        max: 16,
                    },
                ))),
            ),
            Property::new(spa_sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            Property::new(spa_sys::SPA_PARAM_BUFFERS_dataType, Value::Int(mask)),
        ],
    };
    let meta = Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(
                spa_sys::SPA_PARAM_META_type,
                Value::Id(Id(spa_sys::SPA_META_Header)),
            ),
            Property::new(
                spa_sys::SPA_PARAM_META_size,
                Value::Int(std::mem::size_of::<spa_sys::spa_meta_header>() as i32),
            ),
        ],
    };
    Ok((pod_bytes(buffers)?, pod_bytes(meta)?))
}

fn run(
    fd: OwnedFd,
    node_id: u32,
    tx: SyncSender<VideoFrame>,
    status: Sender<StatusEvent>,
    stop: Arc<AtomicBool>,
    ready: &Sender<Result<Negotiated>>,
) -> Result<()> {
    pw::init();
    let main_loop = MainLoopRc::new(None).map_err(be)?;
    let ctx = ContextRc::new(&main_loop, None).map_err(be)?;
    let core = ctx.connect_fd_rc(fd, None).map_err(|e| {
        CaptureError::ServiceUnavailable(format!("подключение к PipeWire по fd портала: {e}"))
    })?;
    let stream = StreamRc::new(
        core,
        "luna-screen",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
            *pw::keys::APP_NAME => "Luna",
        },
    )
    .map_err(be)?;

    let shared = Rc::new(Shared {
        info: RefCell::new(VideoInfoRaw::default()),
        seq: Cell::new(0),
        dropped: Cell::new(0),
        header_seen: Cell::new(false),
        copy_ns_sum: Cell::new(0),
        copy_ns_max: Cell::new(0),
        copied: Cell::new(0),
        callbacks: Cell::new(0),
        mode: mode_from_env(),
        mode_ns: RefCell::new([(0, 0); 4]),
        zero_size: Cell::new(0),
        corrupted: Cell::new(0),
    });
    let state = Rc::new(RefCell::new(StreamState::Unconnected));
    let negotiated: Rc<Cell<Option<Negotiated>>> = Rc::new(Cell::new(None));

    let _listener = {
        let (sh_p, sh_f) = (shared.clone(), shared.clone());
        let (st, neg, stm) = (state.clone(), negotiated.clone(), status.clone());
        stream
            .add_local_listener_with_user_data(())
            .state_changed(move |_, _, _, new| {
                *st.borrow_mut() = new;
            })
            .param_changed(move |stream, _, id, param| {
                let Some(param) = param else { return };
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let Ok((mt, ms)) = pw::spa::param::format_utils::parse_format(param) else {
                    return;
                };
                if mt != MediaType::Video || ms != MediaSubtype::Raw {
                    return;
                }
                let mut info = sh_p.info.borrow_mut();
                if info.parse(param).is_err() {
                    return;
                }
                let sz = info.size();
                tracing::debug!(
                    format = ?info.format(), w = sz.width, h = sz.height, fr = ?info.framerate(),
                    modifier = info.modifier(), flags = ?info.flags(), "видеоформат согласован"
                );
                match buffers_and_meta() {
                    Ok((b, m)) => {
                        if let (Some(b), Some(m)) = (Pod::from_bytes(&b), Pod::from_bytes(&m))
                            && let Err(e) = stream.update_params(&mut [b, m])
                        {
                            tracing::warn!(error = %e, "не удалось задать параметры буферов");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "параметры буферов"),
                }
                neg.set(Some(Negotiated {
                    width: sz.width,
                    height: sz.height,
                }));
            })
            .process(move |stream, _| {
                let arrival = now_ns();
                let Some(mut buf) = stream.dequeue_buffer() else {
                    return;
                };
                let header = buf
                    .find_meta::<MetaHeader>()
                    .map(|h| (h.pts(), h.flags(), h.seq()));
                if header.is_some() {
                    sh_f.header_seen.set(true);
                }
                let Some(d) = buf.datas_mut().first_mut() else {
                    return;
                };
                let (off, size, stride_c) = {
                    let c = d.chunk();
                    (c.offset() as usize, c.size() as usize, c.stride())
                };
                sh_f.callbacks.set(sh_f.callbacks.get() + 1);
                if sh_f.callbacks.get() <= 3 {
                    let r = d.as_raw();
                    tracing::debug!(
                        ty = ?d.type_(), maxsize = r.maxsize, data_null = r.data.is_null(),
                        chunk_size = size, chunk_stride = stride_c, ?header, arrival, "буфер"
                    );
                }
                // size == 0 — композитор обновил только курсор/метаданные.
                if size == 0 {
                    sh_f.zero_size.set(sh_f.zero_size.get() + 1);
                    return;
                }
                if matches!(header, Some((_, f, _)) if f.contains(MetaHeaderFlags::CORRUPTED)) {
                    sh_f.corrupted.set(sh_f.corrupted.get() + 1);
                    return;
                }
                let info = sh_f.info.borrow();
                let Some(format) = map_format(info.format()) else {
                    return;
                };
                let (w, h) = (info.size().width, info.size().height);
                drop(info);
                let stride = if stride_c > 0 { stride_c as u32 } else { w * 4 };
                let need = stride as usize * h as usize;
                let ty = d.type_();

                // Метка времени — ДО копирования. 1) pts из заголовка, если композитор
                // его заполняет (niri 26.04 пишет 0); 2) момент входа в колбэк.
                // `pw_buffer.time` не используем: у niri он не обновляется покадрово.
                let pts = match header {
                    Some((p, _, _)) if plausible_native_pts(p, arrival) => Timestamp {
                        pts_ns: p,
                        quality: TimestampQuality::Native,
                    },
                    _ => Timestamp {
                        pts_ns: arrival,
                        quality: TimestampQuality::Arrival,
                    },
                };
                let seq = match header {
                    Some((_, _, s)) => s,
                    None => {
                        let s = sh_f.seq.get();
                        sh_f.seq.set(s + 1);
                        s
                    }
                };

                let (default_mode, bench) = sh_f.mode;
                let idx = if bench {
                    (sh_f.callbacks.get() % 4) as usize
                } else {
                    0
                };
                let mode = if bench { ALL_MODES[idx] } else { default_mode };
                let Some(c) = copy_pixels(d, ty, off, need, mode) else {
                    return;
                };
                {
                    let mut m = sh_f.mode_ns.borrow_mut();
                    m[idx].0 += c.copy_ns;
                    m[idx].1 += 1;
                }
                sh_f.copy_ns_sum.set(sh_f.copy_ns_sum.get() + c.copy_ns);
                sh_f.copy_ns_max.set(sh_f.copy_ns_max.get().max(c.copy_ns));
                sh_f.copied.set(sh_f.copied.get() + 1);

                let frame = VideoFrame {
                    pts,
                    seq,
                    width: w,
                    height: h,
                    stride,
                    format,
                    data: FrameData::Cpu(c.pixels),
                };
                match tx.try_send(frame) {
                    Ok(()) => {
                        let n = sh_f.dropped.replace(0);
                        if n > 0 {
                            let _ = stm.send(StatusEvent::Dropped {
                                stream: StreamKind::Video,
                                count: n,
                            });
                        }
                    }
                    Err(TrySendError::Full(_)) => sh_f.dropped.set(sh_f.dropped.get() + 1),
                    Err(TrySendError::Disconnected(_)) => {}
                }
            })
            .register()
            .map_err(be)?
    };

    // Сначала dmabuf(LINEAR), затем — обычная память без модификатора.
    let dmabuf_bytes = pod_bytes(format_object(true))?;
    let shm_bytes = pod_bytes(format_object(false))?;
    let mut params = [
        Pod::from_bytes(&dmabuf_bytes).ok_or_else(|| be("pod формата (dmabuf)"))?,
        Pod::from_bytes(&shm_bytes).ok_or_else(|| be("pod формата (shm)"))?,
    ];
    stream
        .connect(
            Direction::Input,
            Some(node_id),
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(be)?;

    let lp = main_loop.loop_();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut announced = false;
    while !stop.load(Ordering::Acquire) {
        lp.iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
        match &*state.borrow() {
            StreamState::Error(e) => {
                let e = e.clone();
                if announced {
                    let _ = status.send(StatusEvent::Ended {
                        stream: StreamKind::Video,
                        reason: e,
                    });
                    break;
                }
                return Err(CaptureError::Backend(format!("видеопоток: {e}")));
            }
            StreamState::Unconnected if announced => {
                let _ = status.send(StatusEvent::Ended {
                    stream: StreamKind::Video,
                    reason: "источник остановлен".into(),
                });
                break;
            }
            _ => {}
        }
        if !announced {
            if let Some(n) = negotiated.get() {
                let _ = ready.send(Ok(n));
                announced = true;
            } else if Instant::now() > deadline {
                return Err(CaptureError::Backend("формат видео не согласован".into()));
            }
        }
    }
    let _ = stream.disconnect();
    let n = shared.copied.get().max(1);
    tracing::debug!(
        callbacks = shared.callbacks.get(),
        copy_by_mode_avg_ms = ?shared.mode_ns.borrow().iter().zip(["memcpy", "stream", "par", "parstream"])
            .filter(|((_, n), _)| *n > 0)
            .map(|((ns, n), name)| format!("{name}={:.2}", *ns as f64 / *n as f64 / 1e6)).collect::<Vec<_>>(),
        zero_size = shared.zero_size.get(),
        corrupted = shared.corrupted.get(),
        frames = shared.copied.get(),
        copy_avg_us = shared.copy_ns_sum.get() / n / 1000,
        copy_max_us = shared.copy_ns_max.get() / 1000,
        header_meta_seen = shared.header_seen.get(),
        "итог видеопотока"
    );
    Ok(())
}
