//! Керування життєвим циклом заняття для GUI.
//!
//! Усі виклики з UI-потоку неблокуючі: важка робота виконується на Tokio runtime,
//! а результат повертається в UI через `upgrade_in_event_loop`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use luna_core::{Browser, DeviceType, OperatingSystem, Participant, Session, SessionEvent};
use luna_media::MediaHub;
use luna_server::{DEFAULT_PORT, ServerHandle};
use slint::{ModelRc, SharedString, VecModel, Weak};
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

use crate::{MainWindow, ParticipantRow, qr, texts};

enum State {
    Idle,
    Starting,
    Active(Active),
    Stopping,
}

struct Active {
    server: ServerHandle,
    watcher: JoinHandle<()>,
}

#[derive(Clone)]
pub struct Controller {
    runtime: Handle,
    window: Weak<MainWindow>,
    state: Arc<Mutex<State>>,
    hub: MediaHub,
}

impl Controller {
    pub fn new(runtime: Handle, window: Weak<MainWindow>, hub: MediaHub) -> Self {
        Self {
            runtime,
            window,
            hub,
            state: Arc::new(Mutex::new(State::Idle)),
        }
    }

    /// Створює заняття й запускає сервер.
    pub fn create_session(&self) {
        {
            let mut state = self.state();
            if !matches!(*state, State::Idle) {
                return;
            }
            *state = State::Starting;
        }
        self.update_ui(|ui| {
            ui.set_busy(true);
            ui.set_error_text(SharedString::new());
        });

        let this = self.clone();
        self.runtime.spawn(async move {
            let session = Session::new();
            this.hub.attach(&session);
            match luna_server::start(session.clone(), DEFAULT_PORT).await {
                Ok(server) => {
                    let url = connection_url(&server);
                    let code = short_code(&session);
                    tracing::info!(%url, "заняття створено");
                    let port = server.addr().port();
                    let watcher = tokio::spawn(watch_session(
                        session,
                        port,
                        url.clone(),
                        this.window.clone(),
                    ));
                    *this.state() = State::Active(Active { server, watcher });
                    let qr_buffer = qr::render(&url);
                    this.update_ui(move |ui| {
                        apply_address(ui, &url, qr_buffer);
                        ui.set_session_code(code.into());
                        ui.set_count(0);
                        ui.set_participants(empty_model());
                        ui.set_qr_large(false);
                        ui.set_active(true);
                        ui.set_busy(false);
                    });
                }
                Err(error) => {
                    tracing::error!(%error, "не вдалося створити заняття");
                    this.hub.detach();
                    *this.state() = State::Idle;
                    this.update_ui(|ui| {
                        ui.set_busy(false);
                        ui.set_error_text(texts::SESSION_START_FAILED.into());
                    });
                }
            }
        });
    }

    /// Завершує поточне заняття.
    pub fn end_session(&self) {
        let this = self.clone();
        let Some(active) = self.take_active() else {
            return;
        };
        self.update_ui(|ui| ui.set_busy(true));
        self.runtime.spawn(async move {
            stop(active).await;
            this.hub.detach();
            *this.state() = State::Idle;
            this.update_ui(|ui| {
                ui.set_active(false);
                ui.set_qr_large(false);
                ui.set_qr(slint::Image::default());
                ui.set_busy(false);
                ui.set_participants(empty_model());
                ui.set_count(0);
            });
        });
    }

    /// Синхронне завершення при закритті вікна.
    pub fn shutdown(&self) {
        if let Some(active) = self.take_active() {
            self.runtime.block_on(stop(active));
            self.hub.detach();
        }
    }

    fn take_active(&self) -> Option<Active> {
        let mut state = self.state();
        match std::mem::replace(&mut *state, State::Stopping) {
            State::Active(active) => Some(active),
            other => {
                *state = other;
                None
            }
        }
    }

    fn update_ui(&self, f: impl FnOnce(&MainWindow) + Send + 'static) {
        if let Err(error) = self.window.upgrade_in_event_loop(move |ui| f(&ui)) {
            tracing::debug!(%error, "вікно вже закрито");
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn stop(active: Active) {
    active.server.shutdown().await;
    // Спостерігач завершується сам після `SessionEvent::Ended`; страхуємось від зависання.
    let mut watcher = active.watcher;
    if tokio::time::timeout(Duration::from_secs(1), &mut watcher)
        .await
        .is_err()
    {
        watcher.abort();
    }
}

/// Як часто перевіряємо, чи не змінилась LAN-адреса (інша Wi-Fi мережа, DHCP тощо).
const ADDRESS_CHECK_INTERVAL: Duration = Duration::from_secs(3);

/// Передає зміни списку учасників і адреси заняття у GUI.
async fn watch_session(session: Session, port: u16, mut url: String, window: Weak<MainWindow>) {
    let mut events = session.subscribe();
    let mut address_tick = tokio::time::interval(ADDRESS_CHECK_INTERVAL);
    address_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    address_tick.tick().await; // перший тик спрацьовує одразу
    push_participants(&session, &window);
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(SessionEvent::Ended) | Err(RecvError::Closed) => break,
                Ok(SessionEvent::ShareChanged(_)) => {}
                Ok(SessionEvent::ParticipantJoined(_) | SessionEvent::ParticipantLeft(_))
                | Err(RecvError::Lagged(_)) => push_participants(&session, &window),
            },
            _ = address_tick.tick() => {
                let current = url_for_port(port);
                if current != url {
                    tracing::info!(url = %current, "адреса заняття змінилась");
                    url = current.clone();
                    let buffer = qr::render(&current);
                    let result = window.upgrade_in_event_loop(move |ui| apply_address(&ui, &current, buffer));
                    if result.is_err() {
                        break;
                    }
                }
            }
        }
    }
}

/// Оновлює адресу й QR-код разом, щоб вони завжди збігались.
fn apply_address(
    ui: &MainWindow,
    url: &str,
    qr_buffer: Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>>,
) {
    ui.set_url(url.into());
    ui.set_copied(false);
    ui.set_qr(qr_buffer.map(slint::Image::from_rgba8).unwrap_or_default());
}

fn push_participants(session: &Session, window: &Weak<MainWindow>) {
    let rows = participant_rows(&session.participants());
    let count = i32::try_from(rows.len()).unwrap_or(i32::MAX);
    let result = window.upgrade_in_event_loop(move |ui| {
        ui.set_count(count);
        ui.set_participants(ModelRc::new(VecModel::from(rows)));
    });
    if let Err(error) = result {
        tracing::debug!(%error, "вікно вже закрито");
    }
}

/// Рядки для UI. UUID до інтерфейсу не потрапляє; якщо імена й пристрої збігаються
/// повністю, до імені додається порядковий номер «(2)».
fn participant_rows(participants: &[Participant]) -> Vec<ParticipantRow> {
    let keys: Vec<(String, String)> = participants
        .iter()
        .map(|p| (p.name.to_lowercase(), device_details(p)))
        .collect();
    participants
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let same = keys.iter().filter(|k| **k == keys[i]).count();
            let ordinal = keys[..=i].iter().filter(|k| **k == keys[i]).count();
            let name = if same > 1 {
                format!("{} ({ordinal})", p.name)
            } else {
                p.name.clone()
            };
            ParticipantRow {
                name: name.into(),
                device_type: device_type_key(p.device.device_type).into(),
                details: keys[i].1.clone().into(),
                connected: true, // учасник існує в занятті лише поки з'єднання живе
            }
        })
        .collect()
}

fn device_type_key(t: DeviceType) -> &'static str {
    match t {
        DeviceType::Phone => "phone",
        DeviceType::Tablet => "tablet",
        DeviceType::Desktop => "desktop",
        DeviceType::Unknown => "unknown",
    }
}

fn device_details(p: &Participant) -> String {
    let os = match p.device.operating_system {
        OperatingSystem::Windows => "Windows",
        OperatingSystem::MacOs => "macOS",
        OperatingSystem::Linux => "Linux",
        OperatingSystem::Android => "Android",
        OperatingSystem::Ios => "iOS",
        OperatingSystem::ChromeOs => "ChromeOS",
        OperatingSystem::Unknown => texts::OS_UNKNOWN,
    };
    let browser = match p.device.browser {
        Browser::Chrome => "Chrome",
        Browser::Firefox => "Firefox",
        Browser::Safari => "Safari",
        Browser::Edge => "Edge",
        Browser::Opera => "Opera",
        Browser::SamsungInternet => "Samsung Internet",
        Browser::Unknown => texts::BROWSER_UNKNOWN,
    };
    format!("{os} · {browser}")
}

fn empty_model() -> ModelRc<ParticipantRow> {
    ModelRc::new(VecModel::<ParticipantRow>::default())
}

fn connection_url(server: &ServerHandle) -> String {
    url_for_port(server.addr().port())
}

fn url_for_port(port: u16) -> String {
    match luna_server::lan_ipv4() {
        Some(ip) => format!("http://{ip}:{port}"),
        None => format!("http://localhost:{port}"),
    }
}

/// Короткий код заняття для відображення (перші 8 символів UUID).
fn short_code(session: &Session) -> String {
    session.id().to_string().chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use luna_core::DeviceInfo;
    use luna_core::ParticipantId;

    fn p(
        name: &str,
        device_type: DeviceType,
        os: OperatingSystem,
        browser: Browser,
    ) -> Participant {
        Participant {
            id: ParticipantId::new(),
            name: name.into(),
            device: DeviceInfo {
                device_type,
                operating_system: os,
                browser,
            },
        }
    }

    #[test]
    fn same_name_on_different_devices_is_not_numbered() {
        let rows = participant_rows(&[
            p(
                "Оля",
                DeviceType::Phone,
                OperatingSystem::Android,
                Browser::Chrome,
            ),
            p(
                "Оля",
                DeviceType::Desktop,
                OperatingSystem::Windows,
                Browser::Edge,
            ),
        ]);
        assert_eq!(rows[0].name, "Оля");
        assert_eq!(rows[1].name, "Оля");
        assert_eq!(rows[0].details, "Android · Chrome");
        assert_eq!(rows[1].device_type, "desktop");
    }

    #[test]
    fn identical_name_and_device_get_ordinals() {
        let a = || {
            p(
                "Оля",
                DeviceType::Phone,
                OperatingSystem::Android,
                Browser::Chrome,
            )
        };
        let rows = participant_rows(&[
            a(),
            p(
                "Іван",
                DeviceType::Unknown,
                OperatingSystem::Unknown,
                Browser::Unknown,
            ),
            a(),
        ]);
        assert_eq!(rows[0].name, "Оля (1)");
        assert_eq!(rows[1].name, "Іван");
        assert_eq!(rows[2].name, "Оля (2)");
        assert_eq!(rows[1].details, "Невідома ОС · Невідомий браузер");
        assert_eq!(rows[1].device_type, "unknown");
    }
}
