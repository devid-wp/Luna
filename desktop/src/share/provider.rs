//! Платформений backend захоплення. UI й контролер працюють лише з
//! [`CaptureProvider`] і не знають, яка це ОС.

use std::sync::Arc;

use luna_capture_api::{Capabilities, CaptureBackend, CaptureRequest, CaptureSession, Result};

/// Контекст запуску, який збирає UI-потік.
#[derive(Debug, Clone, Copy, Default)]
pub struct StartContext {
    /// `HWND` вікна Luna: потрібен системному вибору джерела на Windows.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub owner_window: Option<isize>,
}

pub trait CaptureProvider: Send + Sync {
    /// Що backend заявляє як підтримане (не гарантує успіх на конкретній машині).
    fn capabilities(&self) -> Capabilities;
    /// Може блокуватися на системному діалозі вибору — викликати поза UI-потоком.
    fn start(&self, request: CaptureRequest, ctx: StartContext) -> Result<CaptureSession>;
}

/// Backend, якому не потрібен контекст (Linux).
#[cfg(target_os = "linux")]
struct Plain<B>(B);

#[cfg(target_os = "linux")]
impl<B: CaptureBackend> CaptureProvider for Plain<B> {
    fn capabilities(&self) -> Capabilities {
        self.0.info().capabilities
    }
    fn start(&self, request: CaptureRequest, _ctx: StartContext) -> Result<CaptureSession> {
        self.0.start(request)
    }
}

#[cfg(target_os = "linux")]
pub fn platform() -> Arc<dyn CaptureProvider> {
    Arc::new(Plain(luna_capture_linux::LinuxBackend::new()))
}

/// Windows: системний вибір (`GraphicsCapturePicker`) потребує вікна-власника.
/// Не запускалось на справжній Windows.
#[cfg(windows)]
struct WindowsProvider;

#[cfg(windows)]
impl CaptureProvider for WindowsProvider {
    fn capabilities(&self) -> Capabilities {
        luna_capture_windows::WindowsBackend::new()
            .info()
            .capabilities
    }
    fn start(&self, request: CaptureRequest, ctx: StartContext) -> Result<CaptureSession> {
        use luna_capture_windows::{WindowsBackend, WindowsOptions, WindowsTarget};
        let owner = ctx.owner_window.ok_or_else(|| {
            luna_capture_api::CaptureError::Backend(
                "немає вікна-власника для вибору джерела".into(),
            )
        })?;
        WindowsBackend::with_options(WindowsOptions {
            target: WindowsTarget::Picker { owner },
            ..WindowsOptions::default()
        })
        .start(request)
    }
}

#[cfg(windows)]
pub fn platform() -> Arc<dyn CaptureProvider> {
    Arc::new(WindowsProvider)
}

/// Платформа без backend'а (macOS, BSD…): захоплення недоступне, і UI це чесно показує.
#[cfg(not(any(target_os = "linux", windows)))]
struct Unsupported;

#[cfg(not(any(target_os = "linux", windows)))]
impl CaptureProvider for Unsupported {
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    fn start(&self, _request: CaptureRequest, _ctx: StartContext) -> Result<CaptureSession> {
        Err(luna_capture_api::CaptureError::Unsupported(
            "немає backend'а для цієї платформи".into(),
        ))
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn platform() -> Arc<dyn CaptureProvider> {
    Arc::new(Unsupported)
}

/// HWND вікна Luna для системного діалогу вибору (лише Windows).
#[cfg(windows)]
pub fn owner_window(ui: &crate::MainWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::ComponentHandle;
    let handle = ui.window().window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
pub fn owner_window(_ui: &crate::MainWindow) -> Option<isize> {
    None
}
