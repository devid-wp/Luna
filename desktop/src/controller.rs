//! Керування життєвим циклом заняття для GUI.
//!
//! Усі виклики з UI-потоку неблокуючі: важка робота виконується на Tokio runtime,
//! а результат повертається в UI через `upgrade_in_event_loop`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::connection::{Connection, NetworkSessionConfig, Verified, page_address, student_url};
use luna_core::{Browser, DeviceType, OperatingSystem, Participant, Session, SessionEvent};
use luna_network::DhcpService;
use tokio::sync::Notify;

use luna_media::MediaHub;
use luna_network::{NetworkConfig, NetworkError, NetworkEvent, NetworkManager, NetworkSession};
use luna_server::{DEFAULT_PORT, ServerError, ServerHandle};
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
    session: Session,
    check: Arc<Notify>,
    watcher: JoinHandle<()>,
    /// Власна мережа заняття, якщо її створила Luna. Вимикається після сервера.
    hotspot: Option<NetworkSession>,
}

#[derive(Clone)]
pub struct Controller {
    runtime: Handle,
    window: Weak<MainWindow>,
    state: Arc<Mutex<State>>,
    hub: MediaHub,
    network: NetworkManager,
    consent: Arc<Mutex<Option<(String, String)>>>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
    closing: Arc<std::sync::atomic::AtomicBool>,
}

impl Controller {
    pub fn new(
        runtime: Handle,
        window: Weak<MainWindow>,
        hub: MediaHub,
        network: NetworkManager,
    ) -> Self {
        Self {
            runtime,
            window,
            hub,
            network,
            state: Arc::new(Mutex::new(State::Idle)),
            consent: Arc::default(),
            cancelled: Arc::default(),
            closing: Arc::default(),
        }
    }

    /// `Idle → Starting`; `false`, якщо заняття вже запускається чи працює.
    fn begin_start(&self) -> bool {
        let mut state = self.state();
        if self.closing.load(std::sync::atomic::Ordering::Acquire) || !matches!(*state, State::Idle)
        {
            return false;
        }
        self.cancelled
            .store(false, std::sync::atomic::Ordering::Release);
        *state = State::Starting;
        true
    }

    /// Створює заняття в наявній мережі й запускає сервер.
    pub fn create_session(&self, selected: Option<String>) {
        if !self.begin_start() {
            return;
        }
        self.update_ui(|ui| {
            ui.set_busy(true);
            ui.set_error_text(SharedString::new());
            ui.set_net_stage(SharedString::new());
        });
        let this = self.clone();
        self.runtime
            .spawn(async move { this.launch(None, None, selected).await });
    }

    /// «Створити мережу»: перевіряє адаптер і дозволи. Якщо адаптер зараз
    /// підключено до іншої мережі — спершу просить підтвердження.
    pub fn create_network(&self) {
        if !self.begin_start() {
            return;
        }
        *self.consent.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.net_progress(texts::NET_CHECKING);
        let this = self.clone();
        self.runtime.spawn(async move {
            let probe = this.network.check().await;
            *this.state() = State::Idle;
            if this.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                this.net_failed(&NetworkError::Cancelled);
                return;
            }
            match probe {
                Err(error) => this.net_failed(&error),
                Ok(probe) => match probe.current {
                    Some(current) => {
                        let text = texts::net_confirm(&current);
                        *this.consent.lock().unwrap_or_else(PoisonError::into_inner) =
                            Some((probe.interface, current));
                        let admin = probe.needs_admin;
                        this.update_ui(move |ui| {
                            ui.set_busy(false);
                            ui.set_net_stage("confirm".into());
                            ui.set_net_title(SharedString::new());
                            ui.set_net_text(text.into());
                            ui.set_net_admin_hint(admin);
                        });
                    }
                    None => this.start_network(),
                },
            }
        });
    }

    /// Створює мережу заняття (після перевірки й, за потреби, підтвердження).
    pub fn start_network(&self) {
        if !self.begin_start() {
            return;
        }
        self.net_progress(texts::NET_CREATING);
        let this = self.clone();
        self.runtime.spawn(async move {
            // Новий випадковий пароль для кожної мережі заняття.
            let mut config = match NetworkConfig::for_new_session() {
                Ok(config) => config,
                Err(error) => {
                    tracing::error!(%error, "Не вдалося створити пароль мережі");
                    *this.state() = State::Idle;
                    this.net_failed(&error);
                    return;
                }
            };
            config.consent = this
                .consent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if this.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                *this.state() = State::Idle;
                this.net_failed(&NetworkError::Cancelled);
                return;
            }
            let password = config.password.clone();
            tracing::info!(ssid=%config.ssid,"Запуск точки доступу");
            let events = this.network.subscribe();
            match this.network.start(config).await {
                Ok(network) => {
                    tracing::info!(info=?network.info(),"Точка доступу та DHCP готові, UDP 67/68");
                    this.launch(Some(network), Some(password), None).await;
                    this.watch_network(events);
                }
                Err(error) => {
                    tracing::warn!(%error, "мережу заняття не створено");
                    *this.state() = State::Idle;
                    this.net_failed(&error);
                }
            }
        });
    }

    pub fn cancel_start(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        self.network.cancel_start();
    }

    fn net_progress(&self, text: &'static str) {
        self.update_ui(move |ui| {
            ui.set_busy(true);
            ui.set_error_text(SharedString::new());
            ui.set_net_stage("working".into());
            ui.set_net_title(text.into());
            ui.set_net_text(SharedString::new());
        });
    }

    /// Якщо мережа заняття зникла (адаптер вимкнули, помічник завершився) —
    /// заняття завершується з поясненням, а не «висить» без мережі.
    fn watch_network(&self, mut events: tokio::sync::broadcast::Receiver<NetworkEvent>) {
        let this = self.clone();
        self.runtime.spawn(async move {
            let mut leases = std::collections::HashSet::new();
            loop {
                match events.recv().await {
                    Ok(NetworkEvent::Lost) => {
                        tracing::warn!("мережа заняття зникла");
                        this.end_session_with(Some(texts::NET_LOST));
                        return;
                    }
                    Ok(NetworkEvent::ClientConnected(ip)) => {
                        tracing::info!(%ip, "DHCP надіслав ACK для пристрою");
                        leases.insert(ip);
                        let count = leases.len();
                        this.update_ui(move |ui| {
                            ui.set_net_clients(format!("Оренд DHCP · {count}").into())
                        });
                    }
                    Ok(NetworkEvent::ClientLeft(ip)) => {
                        leases.remove(&ip);
                        let count = leases.len();
                        this.update_ui(move |ui| {
                            ui.set_net_clients(format!("Оренд DHCP · {count}").into())
                        });
                    }
                    Ok(NetworkEvent::ClientCount(count)) => {
                        this.update_ui(move |ui| {
                            ui.set_net_clients(format!("Пристроїв Wi-Fi · {count}").into())
                        });
                    }
                    Ok(NetworkEvent::State(luna_network::NetworkState::Stopped)) => return,
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "Пропущено мережеві події");
                    }
                    Err(_) => return,
                }
            }
        });
    }

    fn net_failed(&self, error: &NetworkError) {
        let (title, text) = texts::net_error(error);
        self.update_ui(move |ui| {
            ui.set_busy(false);
            ui.set_net_stage("error".into());
            ui.set_net_title(title.into());
            ui.set_net_text(text.into());
        });
    }

    /// Запускає сервер заняття (у стані `Starting`). Успіх показується лише тоді,
    /// коли працюють і мережа (якщо її створено), і сервер.
    /// `password` — пароль мережі для показу вчителю (не журналюється й не йде учням).
    async fn launch(
        &self,
        hotspot: Option<NetworkSession>,
        password: Option<zeroize::Zeroizing<String>>,
        selected: Option<String>,
    ) {
        let session = Session::new();
        self.hub.attach(&session);
        let ap = hotspot.as_ref().map(|h| h.info().clone());
        let dhcp = if ap.is_some() {
            self.network.dhcp()
        } else {
            DhcpService::ExistingLan
        };
        let connection = Connection { ap, selected, dhcp };
        match connection.start(session.clone(), DEFAULT_PORT).await {
            Ok((server, verified)) => {
                let ap_description = if let Some(info) = connection.ap.as_ref() {
                    format!("{} · точку доступу підтримано", info.interface)
                } else {
                    "Перевіряємо можливість створення точки доступу…".to_owned()
                };
                if self.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    server.shutdown().await;
                    if let Some(ap) = hotspot
                        && let Err(error) = ap.stop().await
                    {
                        tracing::error!(%error,"Помилка скасування");
                    }
                    self.hub.detach();
                    *self.state() = State::Idle;
                    self.net_failed(&NetworkError::Cancelled);
                    return;
                }
                let addr = verified.addr();
                // Медіа (ICE) і сервер беруть адресу з тієї самої конфігурації.
                self.hub.set_lan(Some(verified.config.ip()));
                let url = student_url(addr, &session);
                let check = Arc::new(Notify::new());
                let code = short_code(&session);
                let code_for_probe = code.clone();
                // Без токена: у журнал потрапляє лише адреса сторінки.
                tracing::info!(address = %page_address(addr), "заняття створено");
                let network = hotspot
                    .as_ref()
                    .zip(password)
                    .map(|(h, password)| (h.info().ssid.clone(), password));
                let lan_only = connection.ap.is_none();
                let watcher = tokio::spawn(watch_session(
                    session.clone(),
                    server,
                    connection,
                    verified.config.clone(),
                    self.hub.clone(),
                    check.clone(),
                    self.window.clone(),
                ));
                *self.state() = State::Active(Active {
                    session,
                    check,
                    watcher,
                    hotspot,
                });
                let qr_buffer = url.as_deref().and_then(qr::render);
                let wifi_qr = network.as_ref().and_then(|(ssid, password)| {
                    qr::render(&luna_network::wifi_qr::payload(ssid, password))
                });
                self.update_ui(move |ui| {
                    ui.set_network_status(verified.status().into());
                    ui.set_ap_description(ap_description.into());
                    ui.set_net_clients(match dhcp {
                        DhcpService::Luna => "Оренд DHCP · 0".into(),
                        DhcpService::System => "Перевірка клієнтів Wi-Fi…".into(),
                        DhcpService::ExistingLan => SharedString::new(),
                    });
                    ui.set_network_error(SharedString::new());
                    apply_address(ui, url.as_deref(), qr_buffer);
                    match network {
                        Some((ssid, password)) => {
                            ui.set_net_ssid(ssid.into());
                            ui.set_net_password(password.as_str().into());
                            ui.set_wifi_qr(
                                wifi_qr.map(slint::Image::from_rgba8).unwrap_or_default(),
                            );
                            ui.set_net_show_password(false);
                            ui.set_hotspot(true);
                        }
                        None => ui.set_hotspot(false),
                    }
                    ui.set_net_stage(SharedString::new());
                    ui.set_session_code(code.into());
                    ui.set_count(0);
                    ui.set_participants(empty_model());
                    ui.set_qr_large(false);
                    ui.set_active(true);
                    ui.set_busy(false);
                });
                if lan_only {
                    let this = self.clone();
                    self.runtime.spawn(async move {
                        let description = match this.network.check().await {
                            Ok(caps) => {
                                format!("{} · створення точки доступу підтримано", caps.interface)
                            }
                            Err(error) => {
                                let (title, hint) = texts::net_error(&error);
                                format!("{title}. {hint}")
                            }
                        };
                        this.update_ui(move |ui| {
                            if ui.get_session_code() == code_for_probe.as_str() {
                                ui.set_ap_description(description.into());
                            }
                        });
                    });
                }
            }
            Err(error) => {
                tracing::error!(?error, "не вдалося створити заняття");
                self.hub.detach();
                let restored = match hotspot {
                    Some(h) => stop_ap(h).await,
                    None => None,
                };
                *self.state() = State::Idle;
                self.update_ui(move |ui| {
                    ui.set_busy(false);
                    ui.set_net_stage(SharedString::new());
                    ui.set_error_text(
                        format!(
                            "{} {error} {}",
                            texts::SESSION_START_FAILED,
                            texts::net_restored(restored)
                        )
                        .trim_end()
                        .into(),
                    );
                });
            }
        }
    }

    pub fn check_connection(&self) {
        if let State::Active(active) = &*self.state() {
            active.check.notify_one();
        }
    }

    /// Завершує поточне заняття.
    pub fn end_session(&self) {
        self.end_session_with(None);
    }

    fn end_session_with(&self, reason: Option<&'static str>) {
        let this = self.clone();
        let Some(active) = self.take_active() else {
            return;
        };
        let had_network = active.hotspot.is_some();
        self.update_ui(move |ui| {
            ui.set_busy(true);
            ui.set_has_address(false);
            ui.set_qr_large(false);
            ui.set_url(SharedString::new());
            ui.set_qr(slint::Image::default());
            if reason.is_some() {
                ui.invoke_reset_share();
            }
            if had_network {
                ui.set_net_title(texts::NET_STOPPING.into());
            }
        });
        self.runtime.spawn(async move {
            let restored = stop(active).await;
            this.hub.detach();
            *this.state() = State::Idle;
            this.update_ui(move |ui| {
                let summary = texts::net_restored(restored);
                let text = match reason {
                    Some(reason) => format!("{reason} {summary}").trim_end().to_owned(),
                    None => summary.to_owned(),
                };
                ui.set_error_text(text.into());
                ui.set_hotspot(false);
                ui.set_net_password(SharedString::new());
                ui.set_wifi_qr(slint::Image::default());
                ui.set_net_title(SharedString::new());
                ui.set_url(SharedString::new());
                ui.set_has_address(false);
                ui.set_net_ssid(SharedString::new());
                ui.set_diagnostics(false);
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
        self.closing
            .store(true, std::sync::atomic::Ordering::Release);
        self.cancel_start();
        if let Some(active) = self.take_active() {
            self.runtime.block_on(stop(active));
            self.hub.detach();
        }
        if let Err(error) = self.runtime.block_on(luna_network::wait_for_cleanup()) {
            tracing::error!(%error,"Не вдалося дочекатися очищення мережі");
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

async fn stop_ap(ap: NetworkSession) -> Option<bool> {
    match ap.stop().await {
        Ok(restored) => restored,
        Err(error) => {
            tracing::error!(%error,"Не підтверджено відновлення мережі");
            Some(false)
        }
    }
}

/// Зупиняє сервер, потім власну мережу (якщо була). Повертає, чи відновлено
/// попереднє підключення Wi-Fi (`None` — відновлювати не було чого).
async fn stop(active: Active) -> Option<bool> {
    active.session.end();
    // Спостерігач завершується сам після `SessionEvent::Ended`; страхуємось від зависання.
    let mut watcher = active.watcher;
    if tokio::time::timeout(Duration::from_secs(8), &mut watcher)
        .await
        .is_err()
    {
        watcher.abort();
    }
    match active.hotspot {
        Some(hotspot) => stop_ap(hotspot).await,
        None => None,
    }
}

/// Як часто перевіряємо, чи не змінилась LAN-адреса (інша Wi-Fi мережа, DHCP тощо).
const ADDRESS_CHECK_INTERVAL: Duration = Duration::from_secs(3);

/// Передає зміни списку учасників і адреси заняття у GUI.
async fn watch_session(
    session: Session,
    server: ServerHandle,
    connection: Connection,
    config: NetworkSessionConfig,
    hub: MediaHub,
    check: Arc<Notify>,
    window: Weak<MainWindow>,
) {
    let mut port = config.port;
    let mut previous = Some(config.addr());
    // Listener і конфігурація адреси, на якій він слухає, — завжди разом.
    let mut listener = Some((server, config));
    let mut events = session.subscribe();
    let mut errors = session.network_errors();
    let mut address_tick = tokio::time::interval(ADDRESS_CHECK_INTERVAL);
    address_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    address_tick.tick().await; // перший тик спрацьовує одразу
    push_participants(&session, &window);
    while !session.is_ended() {
        tokio::select! {
            event = events.recv() => match event {
                Ok(SessionEvent::Ended) | Err(RecvError::Closed) => break,
                Ok(SessionEvent::ShareChanged(_)) => continue,
                Ok(SessionEvent::ParticipantJoined(_) | SessionEvent::ParticipantLeft(_))
                | Err(RecvError::Lagged(_)) => {push_participants(&session, &window); continue;},
            },
            changed = errors.changed() => {
                if changed.is_err() {break;}
                if let Some(message) = *errors.borrow_and_update()
                    && window.upgrade_in_event_loop(move |ui| ui.set_network_error(message.into())).is_err() {break;}
                continue;
            }
            _ = address_tick.tick() => {},
            _ = check.notified() => {},
        }
        let checked = match &listener {
            Some((_, config)) => connection.verify(config).await,
            None => Err(ServerError::NoAddress),
        };
        let result = match checked {
            Ok(verified) => Ok(verified),
            Err(error) => {
                // Адреса змінилась, зникла або сторінка не відповідає: старий listener
                // закривається, новий відкривається лише на перевіреній адресі.
                if let Some((server, config)) = listener.take() {
                    tracing::info!(?error, addr = %config.addr(), "Закриваю listener адреси заняття");
                    server.stop_transport().await;
                }
                connection
                    .start(session.clone(), port)
                    .await
                    .map(|(server, verified)| {
                        port = verified.config.port;
                        tracing::info!(addr = %verified.addr(), "Listener відкрито на перевіреній адресі");
                        listener = Some((server, verified.config.clone()));
                        verified
                    })
            }
        };
        if session.is_ended() {
            break;
        }
        let current = result.as_ref().ok().map(Verified::addr);
        hub.set_lan(result.as_ref().ok().map(|v| v.config.ip()));
        let changed = current != previous;
        previous = current;
        let url = current.and_then(|addr| student_url(addr, &session));
        let buffer = if changed {
            url.as_deref().and_then(qr::render)
        } else {
            None
        };
        if let Err(error) = &result {
            tracing::warn!(?error, "Перевірка мережі не пройшла");
        }
        if window
            .upgrade_in_event_loop(move |ui| {
                match result {
                    Ok(verified) => ui.set_network_status(verified.status().into()),
                    Err(error) => {
                        ui.set_network_status("HTTP недоступний".into());
                        ui.set_network_error(error.to_string().into());
                    }
                }
                if changed {
                    apply_address(&ui, url.as_deref(), buffer);
                }
            })
            .is_err()
        {
            break;
        }
    }
    if let Some((server, _)) = listener {
        server.shutdown().await;
    }
}

/// Оновлює адресу й QR-код разом, щоб вони завжди збігались.
fn apply_address(
    ui: &MainWindow,
    url: Option<&str>,
    qr_buffer: Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>>,
) {
    // Посилання містить токен заняття — у журнал лише адреса сторінки.
    let address = url.map(|u| u.split('#').next().unwrap_or_default());
    tracing::info!(
        ?address,
        qr = qr_buffer.is_some(),
        "Оновлення адреси та QR заняття"
    );
    ui.set_url(url.unwrap_or(texts::NO_ADDRESS).into());
    ui.set_has_address(url.is_some() && qr_buffer.is_some());
    if url.is_none() {
        ui.set_qr_large(false);
    }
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
