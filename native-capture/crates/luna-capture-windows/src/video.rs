//! Видео: Windows Graphics Capture + Direct3D 11.
//!
//! Весь WinRT/D3D живёт в одном выделенном потоке `luna-wgc` (MTA): он создаёт
//! объекты, ждёт сигнал остановки и сам же освобождает их в правильном порядке.
//! Кадры приходят в `FrameArrived` на потоке free-threaded пула WGC; обработчик
//! не блокируется на потребителе (`try_send`, при переполнении — сброс и счётчик).

use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use luna_capture_api::{
    CaptureError, CursorMode, PixelFormat, Result, SourceKind, StatusEvent, StreamKind, Timestamp,
    TimestampQuality, VideoFrame, VideoRequest, VideoSourceInfo,
};
use luna_capture_api::{FrameData, SourceFilter};
use tracing::{debug, warn};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCapturePicker, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows::core::{Interface, factory};

use crate::backend::{WindowsOptions, WindowsTarget};
use crate::clock::now_ns;
use crate::convert::{hns_to_ns, needs_recreate, plausible_native_pts};

const VIDEO_QUEUE: usize = 4;
const POOL_BUFFERS: i32 = 2;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

pub(crate) struct Started {
    pub info: VideoSourceInfo,
    pub rx: Receiver<VideoFrame>,
    pub worker: VideoWorker,
}

pub(crate) struct VideoWorker {
    stop: Option<Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl VideoWorker {
    pub fn stop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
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

fn be<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> CaptureError + '_ {
    move |e| CaptureError::Backend(format!("{what}: {e}"))
}

struct ComGuard;
impl ComGuard {
    fn init_mta() -> Self {
        // S_FALSE (уже инициализирован) и RPC_E_CHANGED_MODE нам безразличны:
        // WinRT-объекты free-threaded.
        // SAFETY: вызов без указателей.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: парный к CoInitializeEx на этом же потоке.
        unsafe { CoUninitialize() };
    }
}

/// Состояние, которым владеет обработчик кадров.
struct State {
    winrt_device: IDirect3DDevice,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    pool_size: (u32, u32),
    seq: u64,
    dropped: u64,
    non_native: u64,
    tx: SyncSender<VideoFrame>,
    status: Sender<StatusEvent>,
}

// SAFETY: D3D11-устройство создано с включённой multithread-защитой, а контекст и
// staging-текстура используются только под `Mutex<State>`; WinRT-объекты
// (`IDirect3DDevice`) агильны. Без этого `TypedEventHandler` не принимает замыкание.
unsafe impl Send for State {}

pub(crate) fn start(
    options: &WindowsOptions,
    req: &VideoRequest,
    status: Sender<StatusEvent>,
) -> Result<Started> {
    let target = options.target;
    let cursor = req.cursor;
    let filter = req.sources;
    if matches!(target, WindowsTarget::Picker { .. }) && !(filter.monitors || filter.windows) {
        return Err(CaptureError::Unsupported("пустой SourceFilter".into()));
    }
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(VideoSourceInfo, Receiver<VideoFrame>)>>();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let join = thread::Builder::new()
        .name("luna-wgc".into())
        .spawn(move || {
            let _com = ComGuard::init_mta();
            match setup(target, cursor, filter, status.clone()) {
                Ok(mut run) => {
                    let rx = run.rx.take().expect("rx задан в setup");
                    let _ = ready_tx.send(Ok((run.info.clone(), rx)));
                    // Ждём остановки; затем явное освобождение в порядке: обработчик →
                    // сессия → пул → (остальное по Drop).
                    let _ = stop_rx.recv();
                    run.teardown();
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(be("поток luna-wgc"))?;
    match ready_rx.recv() {
        Ok(Ok((info, rx))) => Ok(Started {
            info,
            rx,
            worker: VideoWorker {
                stop: Some(stop_tx),
                join: Some(join),
            },
        }),
        Ok(Err(e)) => {
            let _ = join.join();
            Err(e)
        }
        Err(_) => Err(CaptureError::Backend("поток luna-wgc завершился".into())),
    }
}

struct Running {
    info: VideoSourceInfo,
    rx: Option<Receiver<VideoFrame>>,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_token: i64,
    closed_token: i64,
}

impl Running {
    fn teardown(self) {
        let _ = self.pool.RemoveFrameArrived(self.frame_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn create_item(
    target: WindowsTarget,
    filter: SourceFilter,
) -> Result<(GraphicsCaptureItem, SourceKind)> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(be("IGraphicsCaptureItemInterop"))?;
    match target {
        WindowsTarget::PrimaryMonitor => {
            // SAFETY: точка (0,0) с флагом PRIMARY всегда даёт валидный монитор.
            let m = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
            // SAFETY: m получен выше.
            let item = unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(m) }
                .map_err(be("CreateForMonitor"))?;
            Ok((item, SourceKind::Monitor))
        }
        WindowsTarget::Monitor(h) => {
            // SAFETY: валидность дескриптора — ответственность вызывающего; ошибка вернётся как Err.
            let item =
                unsafe { interop.CreateForMonitor::<GraphicsCaptureItem>(HMONITOR(h as *mut _)) }
                    .map_err(be("CreateForMonitor"))?;
            Ok((item, SourceKind::Monitor))
        }
        WindowsTarget::Window(h) => {
            // SAFETY: см. выше.
            let item = unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(HWND(h as *mut _)) }
                .map_err(be("CreateForWindow"))?;
            Ok((item, SourceKind::Window))
        }
        WindowsTarget::Picker { owner } => {
            if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                return Err(CaptureError::Unsupported(
                    "Windows Graphics Capture недоступен (нужна Windows 10 1903+)".into(),
                ));
            }
            let picker = GraphicsCapturePicker::new().map_err(be("GraphicsCapturePicker"))?;
            let init: IInitializeWithWindow = picker.cast().map_err(be("IInitializeWithWindow"))?;
            // SAFETY: owner — HWND окна приложения (контракт WindowsTarget::Picker).
            unsafe { init.Initialize(HWND(owner as *mut _)) }.map_err(be("Initialize(owner)"))?;
            let _ = filter; // GraphicsCapturePicker сам предлагает и окна, и мониторы
            let item = picker
                .PickSingleItemAsync()
                .map_err(be("PickSingleItemAsync"))?
                .join()
                .map_err(|e| {
                    // null-результат библиотека отдаёт как ошибку: различить отмену
                    // и сбой по коду нельзя, поэтому логируем исходную причину.
                    warn!("выбор источника не вернул элемент: {e}");
                    CaptureError::Cancelled
                })?;
            Ok((item, SourceKind::Unknown))
        }
    }
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    let mut device = None;
    let mut context = None;
    // SAFETY: выходные указатели валидны на время вызова.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(be("D3D11CreateDevice"))?;
    let device =
        device.ok_or_else(|| CaptureError::Backend("D3D11CreateDevice: нет устройства".into()))?;
    let context =
        context.ok_or_else(|| CaptureError::Backend("D3D11CreateDevice: нет контекста".into()))?;
    // Контекст используется из потока обработчика WGC и (при Recreate) из нашего —
    // защита от гонок на уровне D3D.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        // SAFETY: вызов без указателей.
        let _ = unsafe { mt.SetMultithreadProtected(true) };
    }
    let dxgi: IDXGIDevice = device.cast().map_err(be("IDXGIDevice"))?;
    // SAFETY: dxgi — валидное устройство.
    let winrt = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(be("CreateDirect3D11DeviceFromDXGIDevice"))?
        .cast::<IDirect3DDevice>()
        .map_err(be("IDirect3DDevice"))?;
    Ok((device, context, winrt))
}

fn setup(
    target: WindowsTarget,
    cursor: CursorMode,
    filter: SourceFilter,
    status: Sender<StatusEvent>,
) -> Result<Running> {
    let (item, kind) = create_item(target, filter)?;
    let size = item.Size().map_err(be("item.Size"))?;
    let (w, h) = (size.Width.max(1) as u32, size.Height.max(1) as u32);
    let (device, context, winrt_device) = create_device()?;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        FORMAT,
        POOL_BUFFERS,
        SizeInt32 {
            Width: w as i32,
            Height: h as i32,
        },
    )
    .map_err(be("CreateFreeThreaded"))?;

    let (tx, rx) = mpsc::sync_channel::<VideoFrame>(VIDEO_QUEUE);
    let state = Arc::new(Mutex::new(State {
        winrt_device,
        context,
        device,
        staging: None,
        pool_size: (w, h),
        seq: 0,
        dropped: 0,
        non_native: 0,
        tx,
        status: status.clone(),
    }));

    let st = Arc::clone(&state);
    let frame_token = pool
        .FrameArrived(&TypedEventHandler::new(
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                if let Some(pool) = pool.as_ref() {
                    on_frames(pool, &st);
                }
                Ok(())
            },
        ))
        .map_err(be("FrameArrived"))?;

    let st_status = status.clone();
    let closed_token = item
        .Closed(&TypedEventHandler::new(move |_, _| {
            let _ = st_status.send(StatusEvent::Ended {
                stream: StreamKind::Video,
                reason: "источник захвата закрыт (окно закрыто или монитор отключён)".into(),
            });
            Ok(())
        }))
        .map_err(be("Closed"))?;

    let session = pool
        .CreateCaptureSession(&item)
        .map_err(be("CreateCaptureSession"))?;
    // Свойства новее Windows 10 1903: на старых системах ошибка — не повод отказаться.
    if let Err(e) = session.SetIsCursorCaptureEnabled(cursor == CursorMode::Embedded) {
        debug!("SetIsCursorCaptureEnabled недоступен: {e}");
    }
    session.StartCapture().map_err(be("StartCapture"))?;

    Ok(Running {
        info: VideoSourceInfo {
            kind,
            size: Some((w, h)),
        },
        rx: Some(rx),
        item,
        pool,
        session,
        frame_token,
        closed_token,
    })
}

fn on_frames(pool: &Direct3D11CaptureFramePool, state: &Arc<Mutex<State>>) {
    let mut st = match state.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    // Забираем все накопленные кадры: событие не гарантирует «один кадр на вызов».
    while let Ok(frame) = pool.TryGetNextFrame() {
        let arrival = now_ns();
        if let Err(e) = process(pool, &mut st, &frame, arrival) {
            warn!("кадр пропущен: {e}");
        }
    }
}

fn process(
    pool: &Direct3D11CaptureFramePool,
    st: &mut State,
    frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    arrival: i64,
) -> windows::core::Result<()> {
    // Нативная метка WGC: время кадра относительно загрузки системы, 100 нс.
    // Принадлежность к QPC-шкале не гарантируется документацией — проверяем на
    // правдоподобие и честно понижаем качество, если не сошлось.
    let native = hns_to_ns(frame.SystemRelativeTime()?.duration);
    let pts = if plausible_native_pts(native, arrival) {
        Timestamp {
            pts_ns: native,
            quality: TimestampQuality::Native,
        }
    } else {
        st.non_native += 1;
        if st.non_native == 1 {
            warn!(
                "SystemRelativeTime ({native} нс) вне окна правдоподобия QPC ({arrival} нс): используем Arrival"
            );
        }
        Timestamp {
            pts_ns: arrival,
            quality: TimestampQuality::Arrival,
        }
    };

    let content = frame.ContentSize()?;
    let (cw, ch) = (content.Width.max(0) as u32, content.Height.max(0) as u32);
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    // SAFETY: поверхность кадра — ID3D11Texture2D устройства, создавшего пул.
    let tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: desc — валидный выходной указатель.
    unsafe { tex.GetDesc(&mut desc) };
    // Копируем только область содержимого (при уменьшении окна пул ещё старого размера).
    let w = if cw == 0 {
        desc.Width
    } else {
        cw.min(desc.Width)
    };
    let h = if ch == 0 {
        desc.Height
    } else {
        ch.min(desc.Height)
    };

    let reuse = matches!(&st.staging, Some((_, sw, sh)) if *sw == w && *sh == h);
    if !reuse {
        let sdesc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut t = None;
        // SAFETY: sdesc и выходной указатель валидны.
        unsafe { st.device.CreateTexture2D(&sdesc, None, Some(&mut t))? };
        st.staging = t.map(|t| (t, w, h));
    }
    let staging = st.staging.as_ref().map(|(t, _, _)| t.clone());
    let Some(staging) = staging else {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_FAIL,
        ));
    };
    let region = D3D11_BOX {
        left: 0,
        top: 0,
        front: 0,
        right: w,
        bottom: h,
        back: 1,
    };
    // SAFETY: обе текстуры принадлежат одному устройству; region в пределах источника (w,h ≤ desc).
    unsafe {
        st.context
            .CopySubresourceRegion(&staging, 0, 0, 0, 0, &tex, 0, Some(&region));
    }
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: staging создана с CPU_ACCESS_READ.
    unsafe {
        st.context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?
    };
    let row = w as usize * 4;
    let pitch = mapped.RowPitch as usize;
    let mut data = vec![0u8; row * h as usize];
    for y in 0..h as usize {
        // SAFETY: Map гарантирует h строк по RowPitch байт; row ≤ pitch.
        let src =
            unsafe { std::slice::from_raw_parts((mapped.pData as *const u8).add(y * pitch), row) };
        data[y * row..(y + 1) * row].copy_from_slice(src);
    }
    // SAFETY: парный к Map.
    unsafe { st.context.Unmap(&staging, 0) };

    let vf = VideoFrame {
        pts,
        seq: st.seq,
        width: w,
        height: h,
        stride: row as u32,
        format: PixelFormat::Bgra,
        data: FrameData::Cpu(data),
    };
    st.seq += 1;
    match st.tx.try_send(vf) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            st.dropped += 1;
            let _ = st.status.send(StatusEvent::Dropped {
                stream: StreamKind::Video,
                count: st.dropped,
            });
        }
        Err(TrySendError::Disconnected(_)) => {}
    }

    // Размер содержимого изменился (resize окна, смена режима монитора): пул
    // пересоздаётся под новый размер; текущий кадр уже отдан.
    if needs_recreate(st.pool_size, (cw, ch)) {
        pool.Recreate(
            &st.winrt_device,
            FORMAT,
            POOL_BUFFERS,
            SizeInt32 {
                Width: cw as i32,
                Height: ch as i32,
            },
        )?;
        st.pool_size = (cw, ch);
        debug!("пул кадров пересоздан: {cw}×{ch}");
    }
    Ok(())
}
