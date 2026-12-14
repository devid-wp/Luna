//! Системний звук: WASAPI loopback типової render-кінцевої точки.
//!
//! Окремий потік `luna-wasapi` (MTA). Мітка пакета — QPC-позиція першого кадру
//! з `IAudioCaptureClient::GetBuffer` (одиниці 100 нс, домен QPC), якість
//! `Native`. Поправка на затримку пристрою виведення НЕ додається (немає вимірювань
//! на Windows); за потреби задається `WindowsOptions::audio_pts_offset_ns`.
//!
//! Мікрофон не використовується: активується лише `eRender`-кінцева точка з прапорцем
//! `AUDCLNT_STREAMFLAGS_LOOPBACK`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use luna_capture_api::{
    AudioChunk, AudioSourceInfo, CaptureError, Result, StatusEvent, StreamKind, Timestamp,
    TimestampQuality,
};
use tracing::{debug, warn};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient,
    IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PWSTR;

use crate::backend::WindowsOptions;
use crate::clock::now_ns;
use crate::convert::{SampleFormat, append_f32, hns_to_ns, plausible_native_pts};

const AUDIO_QUEUE: usize = 256;
/// Як часто перевіряти, чи не змінився типовий пристрій виведення.
const DEVICE_POLL: Duration = Duration::from_millis(500);
/// Розрив між кінцем попереднього пакета й початком наступного, починаючи з якого
/// ставимо `discontinuity` (loopback мовчить, поки нічого не грає).
const GAP_NS: i64 = 20_000_000;

pub(crate) struct Started {
    pub info: AudioSourceInfo,
    pub rx: Receiver<AudioChunk>,
    pub worker: AudioWorker,
}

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

fn be<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> CaptureError + '_ {
    move |e| CaptureError::Backend(format!("{what}: {e}"))
}

struct Fmt {
    rate: u32,
    channels: u16,
    sample: SampleFormat,
}

/// Відкрите з'єднання з однією кінцевою точкою.
struct Conn {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Option<HANDLE>,
    fmt: Fmt,
    device_id: String,
}

impl Drop for Conn {
    fn drop(&mut self) {
        // SAFETY: client коректний; Stop на вже зупиненому клієнті нешкідливий.
        let _ = unsafe { self.client.Stop() };
        if let Some(h) = self.event.take() {
            // SAFETY: дескриптор створено нами через CreateEventW, і закривається він один раз.
            let _ = unsafe { CloseHandle(h) };
        }
    }
}

fn device_id(dev: &IMMDevice) -> Result<String> {
    // SAFETY: GetId повертає рядок, виділений COM; звільняємо CoTaskMemFree.
    unsafe {
        let p: PWSTR = dev.GetId().map_err(be("IMMDevice::GetId"))?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s)
    }
}

fn default_render() -> Result<(IMMDeviceEnumerator, IMMDevice)> {
    // SAFETY: стандартна активація COM-класу.
    let en: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(be("MMDeviceEnumerator"))?;
    // SAFETY: en коректний.
    let dev = unsafe { en.GetDefaultAudioEndpoint(eRender, eConsole) }.map_err(|e| {
        // E_NOTFOUND: немає пристроїв виведення.
        if e.code().0 as u32 == 0x8007_0490 {
            CaptureError::NoAudioSink
        } else {
            CaptureError::Backend(format!("GetDefaultAudioEndpoint: {e}"))
        }
    })?;
    Ok((en, dev))
}

fn parse_format(p: *const WAVEFORMATEX) -> Result<Fmt> {
    // SAFETY: p — результат GetMixFormat, коректний до CoTaskMemFree; WAVEFORMATEX —
    // упакована структура, тому поля читаємо копіюванням (read_unaligned).
    unsafe {
        let wf = std::ptr::read_unaligned(p);
        let (tag, bits, rate, channels) = (
            wf.wFormatTag,
            wf.wBitsPerSample,
            wf.nSamplesPerSec,
            wf.nChannels,
        );
        let float = if u32::from(tag) == WAVE_FORMAT_EXTENSIBLE {
            let ext = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else {
            u32::from(tag) == WAVE_FORMAT_IEEE_FLOAT
        };
        let sample = SampleFormat::from_wave(bits, float).ok_or_else(|| {
            CaptureError::Unsupported(format!(
                "формат мікшування {bits} біт (float={float}) не підтримується"
            ))
        })?;
        Ok(Fmt {
            rate,
            channels,
            sample,
        })
    }
}

fn connect(dev: &IMMDevice) -> Result<Conn> {
    let id = device_id(dev)?;
    // SAFETY: dev коректний; Activate створює IAudioClient.
    let client: IAudioClient = unsafe { dev.Activate(CLSCTX_ALL, None) }.map_err(be("Activate"))?;
    // SAFETY: client коректний; формат звільняємо після Initialize.
    let wf = unsafe { client.GetMixFormat() }.map_err(be("GetMixFormat"))?;
    let fmt = parse_format(wf);
    let fmt = match fmt {
        Ok(f) => f,
        Err(e) => {
            // SAFETY: wf виділено COM.
            unsafe { CoTaskMemFree(Some(wf as *const _)) };
            return Err(e);
        }
    };

    // Спершу режим за подіями (Windows 10+). Якщо loopback+event не підтримується —
    // відкат на опитування; який режим спрацював, пишемо в журнал.
    let try_init = |flags| {
        // SAFETY: wf коректний до CoTaskMemFree нижче.
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                0, // тривалість буфера: типова для спільного режиму
                0,
                wf,
                None,
            )
        }
    };
    let mut event = None;
    let mut res = try_init(AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK);
    let mut client = client;
    if res.is_ok() {
        // SAFETY: параметри коректні.
        match unsafe { CreateEventW(None, false, false, None) } {
            Ok(h) => {
                // SAFETY: client ініціалізовано з EVENTCALLBACK.
                if let Err(e) = unsafe { client.SetEventHandle(h) } {
                    // SAFETY: h створено вище.
                    let _ = unsafe { CloseHandle(h) };
                    res = Err(e);
                } else {
                    event = Some(h);
                }
            }
            Err(e) => res = Err(e),
        }
    }
    if res.is_err() {
        debug!("loopback+event недоступний ({res:?}), відкат на опитування");
        // Ініціалізований клієнт повторно не ініціалізується — беремо новий.
        // SAFETY: див. вище.
        client = unsafe { dev.Activate(CLSCTX_ALL, None) }.map_err(be("Activate"))?;
        res = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                2_000_000, // 200 мс
                0,
                wf,
                None,
            )
        };
    }
    // SAFETY: wf виділено COM, і він більше не потрібен.
    unsafe { CoTaskMemFree(Some(wf as *const _)) };
    res.map_err(be("IAudioClient::Initialize (loopback)"))?;

    // SAFETY: client ініціалізовано.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(be("GetService"))?;
    // SAFETY: client ініціалізовано.
    unsafe { client.Start() }.map_err(be("IAudioClient::Start"))?;
    Ok(Conn {
        client,
        capture,
        event,
        fmt,
        device_id: id,
    })
}

pub(crate) fn start(options: &WindowsOptions, status: Sender<StatusEvent>) -> Result<Started> {
    let offset = options.audio_pts_offset_ns;
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<AudioChunk>(AUDIO_QUEUE);
    let (ready_tx, ready_rx) = mpsc::channel::<Result<AudioSourceInfo>>();
    let stop2 = Arc::clone(&stop);
    let join = thread::Builder::new()
        .name("luna-wasapi".into())
        .spawn(move || {
            // SAFETY: виклик без вказівників; парний CoUninitialize нижче.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let first = default_render().and_then(|(_, dev)| connect(&dev));
            match first {
                Ok(conn) => {
                    let info = AudioSourceInfo {
                        node_name: conn.device_id.clone(),
                        description: format!("WASAPI loopback: {}", conn.device_id),
                        sample_rate: conn.fmt.rate,
                        channels: conn.fmt.channels,
                        output_latency_ns: None,
                    };
                    let _ = ready_tx.send(Ok(info));
                    run(conn, offset, &stop2, &tx, &status);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            // SAFETY: парний до CoInitializeEx на цьому потоці.
            unsafe { CoUninitialize() };
        })
        .map_err(be("потік luna-wasapi"))?;
    match ready_rx.recv() {
        Ok(Ok(info)) => Ok(Started {
            info,
            rx,
            worker: AudioWorker {
                stop,
                join: Some(join),
            },
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => Err(CaptureError::Backend("потік luna-wasapi завершився".into())),
    }
}

enum Pump {
    Ok,
    /// Пристрій зник/змінився — потрібне перепідключення.
    Reconnect,
    Fatal(String),
}

struct Emit<'a> {
    offset: i64,
    seq: u64,
    dropped: u64,
    /// Кінець попереднього пакета (pts + тривалість), для виявлення розривів.
    expected_next: Option<i64>,
    force_discontinuity: bool,
    tx: &'a SyncSender<AudioChunk>,
    status: &'a Sender<StatusEvent>,
}

fn run(
    mut conn: Conn,
    offset: i64,
    stop: &AtomicBool,
    tx: &SyncSender<AudioChunk>,
    status: &Sender<StatusEvent>,
) {
    let mut em = Emit {
        offset,
        seq: 0,
        dropped: 0,
        expected_next: None,
        force_discontinuity: false,
        tx,
        status,
    };
    let mut last_poll = Instant::now();
    let mut reason = String::from("зупинено");
    while !stop.load(Ordering::Acquire) {
        match conn.event {
            // SAFETY: h — живий event-дескриптор з'єднання.
            Some(h) => {
                let _ = unsafe { WaitForSingleObject(h, 50) } == WAIT_OBJECT_0;
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
        let mut reconnect = false;
        match pump(&conn, &mut em) {
            Pump::Ok => {}
            Pump::Reconnect => reconnect = true,
            Pump::Fatal(m) => {
                reason = m;
                let _ = status.send(StatusEvent::Ended {
                    stream: StreamKind::Audio,
                    reason: reason.clone(),
                });
                return;
            }
        }
        if !reconnect && last_poll.elapsed() >= DEVICE_POLL {
            last_poll = Instant::now();
            // Зміна типового пристрою виведення: порівнюємо ідентифікатор.
            if let Ok((_, dev)) = default_render()
                && device_id(&dev).is_ok_and(|id| id != conn.device_id)
            {
                reconnect = true;
            }
        }
        if reconnect {
            match default_render().and_then(|(_, dev)| connect(&dev)) {
                Ok(c) => {
                    debug!("перепідключення loopback: {}", c.device_id);
                    if c.fmt.rate != conn.fmt.rate || c.fmt.channels != conn.fmt.channels {
                        // Формат потоку в контракті фіксується під час запуску: чанків
                        // іншого формату споживач не очікує.
                        let msg = format!(
                            "формат нового пристрою {} Гц/{} кан. відрізняється від початкового {} Гц/{} кан.",
                            c.fmt.rate, c.fmt.channels, conn.fmt.rate, conn.fmt.channels
                        );
                        warn!("{msg}");
                        let _ = status.send(StatusEvent::Ended {
                            stream: StreamKind::Audio,
                            reason: msg,
                        });
                        return;
                    }
                    conn = c;
                    em.force_discontinuity = true;
                }
                Err(e) => {
                    let _ = status.send(StatusEvent::Ended {
                        stream: StreamKind::Audio,
                        reason: format!("пристрій виведення недоступний: {e}"),
                    });
                    return;
                }
            }
        }
    }
    debug!("loopback: {reason}");
}

fn pump(conn: &Conn, em: &mut Emit<'_>) -> Pump {
    loop {
        // SAFETY: capture коректний, поки живий Conn.
        let avail = match unsafe { conn.capture.GetNextPacketSize() } {
            Ok(n) => n,
            Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => return Pump::Reconnect,
            Err(e) => return Pump::Fatal(format!("GetNextPacketSize: {e}")),
        };
        if avail == 0 {
            return Pump::Ok;
        }
        let mut data: *mut u8 = std::ptr::null_mut();
        let (mut frames, mut flags) = (0u32, 0u32);
        let (mut devpos, mut qpc) = (0u64, 0u64);
        // SAFETY: усі вказівники — коректні локальні.
        if let Err(e) = unsafe {
            conn.capture.GetBuffer(
                &mut data,
                &mut frames,
                &mut flags,
                Some(&mut devpos),
                Some(&mut qpc),
            )
        } {
            if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                return Pump::Reconnect;
            }
            return Pump::Fatal(format!("GetBuffer: {e}"));
        }
        let arrival = now_ns();
        let n = frames as usize * conn.fmt.channels as usize;
        let mut samples = Vec::with_capacity(n);
        if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
            samples.resize(n, 0.0);
        } else {
            // SAFETY: WASAPI гарантує frames*nBlockAlign коректних байтів до ReleaseBuffer.
            let bytes =
                unsafe { std::slice::from_raw_parts(data, n * conn.fmt.sample.bytes_per_sample()) };
            append_f32(bytes, conn.fmt.sample, &mut samples);
        }
        // SAFETY: парний до GetBuffer, кількість кадрів та сама.
        let _ = unsafe { conn.capture.ReleaseBuffer(frames) };

        let dur = frames as i64 * 1_000_000_000 / conn.fmt.rate.max(1) as i64;
        let native = hns_to_ns(qpc as i64);
        let timestamp_error = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0;
        let pts = if qpc != 0 && !timestamp_error && plausible_native_pts(native, arrival) {
            Timestamp {
                pts_ns: native + em.offset,
                quality: if em.offset == 0 {
                    TimestampQuality::Native
                } else {
                    TimestampQuality::Derived
                },
            }
        } else {
            // Момент вибирання пакета мінус його тривалість — найкраща оцінка без мітки.
            Timestamp {
                pts_ns: arrival - dur + em.offset,
                quality: TimestampQuality::Arrival,
            }
        };
        let gap = em.expected_next.is_some_and(|e| pts.pts_ns - e > GAP_NS);
        let discontinuity = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0
            || gap
            || std::mem::take(&mut em.force_discontinuity);
        em.expected_next = Some(pts.pts_ns + dur);

        let chunk = AudioChunk {
            pts,
            seq: em.seq,
            sample_rate: conn.fmt.rate,
            channels: conn.fmt.channels,
            frames,
            samples,
            discontinuity,
        };
        em.seq += 1;
        match em.tx.try_send(chunk) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                em.dropped += 1;
                let _ = em.status.send(StatusEvent::Dropped {
                    stream: StreamKind::Audio,
                    count: em.dropped,
                });
            }
            Err(TrySendError::Disconnected(_)) => return Pump::Ok,
        }
    }
}
