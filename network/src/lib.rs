//! Локальна Wi-Fi мережа заняття: комп'ютер учителя стає точкою доступу,
//! телефони учнів підключаються до неї без роутера й інтернету.
//!
//! * [`NetworkManager`] — життєвий цикл: одна мережа одночасно, стани, події;
//! * [`NetworkSession`] — працююча мережа (RAII: зупиняється й у `Drop`);
//! * [`NetworkBackend`] — платформений шар (Linux: NetworkManager або hostapd;
//!   Windows: Mobile Hotspot); інтерфейс Luna з ним напряму не працює;
//! * [`dhcp`] — власний DHCP-сервер; [`addressing`] — вибір підмережі без конфліктів.

mod discovery;
pub use discovery::{
    AddressManager, DhcpService, Interface, InterfaceManager, NetworkDiagnostics, NetworkDiscovery,
};
pub mod addressing;
pub mod dhcp;
pub mod password;
pub mod wifi_qr;
#[cfg(windows)]
mod windows_interfaces;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::helper;
#[cfg(windows)]
mod windows;

use std::future::Future;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{broadcast, mpsc};

/// Назва мережі заняття.
pub const DEFAULT_SSID: &str = "Luna-Classroom";

pub type NetFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Параметри мережі. Підмережу Luna обирає сама (без конфліктів).
#[derive(Clone, PartialEq, Eq)]
pub struct NetworkConfig {
    pub ssid: String,
    /// Випадковий пароль цього заняття (WPA2-PSK, [`password::generate`]).
    /// Ніколи не журналюється; пам'ять затирається, коли конфігурацію знищено.
    pub password: zeroize::Zeroizing<String>,
    pub max_clients: usize,
    /// Підтвердження стосується лише конкретного адаптера і підключення.
    pub consent: Option<(String, String)>,
}

impl NetworkConfig {
    /// Конфігурація нової мережі заняття з новим випадковим паролем.
    pub fn for_new_session() -> Result<Self, NetworkError> {
        let password = password::generate().map_err(|e| {
            NetworkError::ServiceUnavailable(format!("генератор випадкових чисел: {e}"))
        })?;
        Ok(Self {
            ssid: DEFAULT_SSID.to_owned(),
            password,
            max_clients: 60,
            consent: None,
        })
    }
}

impl std::fmt::Debug for NetworkConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkConfig")
            .field("ssid", &self.ssid)
            .field("password", &"<приховано>")
            .field("max_clients", &self.max_clients)
            .finish()
    }
}

/// Що вміє система (перевірка без змін).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCapabilities {
    /// Механізм: `networkmanager`, `hostapd`, `windows-hotspot`.
    pub backend: &'static str,
    /// Інтерфейс адаптера (наприклад, `wlp1s0`).
    pub interface: String,
    /// Активне зараз підключення адаптера: його буде перервано на час заняття.
    pub current: Option<String>,
    /// Чи попросить система пароль адміністратора.
    pub needs_admin: bool,
}

/// Готова мережа.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInfo {
    pub ssid: String,
    pub interface: String,
    /// Адреса комп'ютера вчителя в мережі заняття.
    pub address: Ipv4Addr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkState {
    Unavailable,
    Stopped,
    Checking,
    Preparing,
    Starting,
    Ready(NetworkInfo),
    Stopping,
    Error(NetworkError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkEvent {
    State(NetworkState),
    /// Пристрій отримав адресу від DHCP Luna.
    ClientConnected(Ipv4Addr),
    ClientLeft(Ipv4Addr),
    ClientCount(u32),
    /// Мережа зникла не з волі Luna (адаптер вимкнули, помічник завершився).
    Lost,
}

/// Чому мережу не створено. Тексти для вчителя формує інтерфейс.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetworkError {
    #[error("мережа вже працює")]
    AdapterBusy,
    #[error("служба мережі недоступна: {0}")]
    ServiceUnavailable(String),
    #[error("немає Wi-Fi адаптера")]
    NoWifiAdapter,
    #[error("Wi-Fi вимкнено")]
    WifiDisabled,
    #[error("адаптер {0} не підтримує режим точки доступу")]
    UnsupportedAdapter(String),
    #[error("потрібен дозвіл адміністратора")]
    PermissionDenied,
    #[error("усі підмережі-кандидати вже зайняті")]
    AddressConflict,
    #[error("не знайдено складника Luna: {0}")]
    ComponentMissing(String),
    /// Linux: системний помічник `/usr/libexec/luna/luna-net-helper` не встановлено
    /// або він не захищений від змін (не root, доступний для запису іншим).
    #[error("системний помічник мережі не встановлено або він небезпечний")]
    HelperNotInstalled,
    #[error("не вдалося створити мережу: {0}")]
    AccessPointStartFailed(String),
    #[error("ця платформа поки не підтримує створення мережі")]
    UnsupportedPlatform,
    #[error("не вдалося налаштувати адресу: {0}")]
    AddressConfigurationFailed(String),
    #[error("не вдалося запустити DHCP: {0}")]
    DhcpStartFailed(String),
    #[error("порт {0} недоступний")]
    PortUnavailable(u16),
    #[error("брандмауер заблокував підключення")]
    FirewallBlocked,
    #[error("втрачено мережевий інтерфейс")]
    NetworkLost,
    #[error("не вдалося відновити мережу: {0}")]
    CleanupFailed(String),
    #[error("час очікування вичерпано")]
    Timeout,
    #[error("запуск скасовано")]
    Cancelled,
}

/// Працююча мережа на боці backend'а.
pub trait ActiveNetwork: Send + Sync {
    fn info(&self) -> &NetworkInfo;
    /// Події від мережі (підключення пристроїв, втрата мережі). Забирається один раз.
    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<NetworkEvent>> {
        None
    }
    /// Зупиняє DHCP і точку доступу, відновлює попереднє підключення адаптера.
    /// Повертає, чи його відновлено (`None` — відновлювати не було чого).
    fn stop(self: Box<Self>) -> NetFuture<'static, Result<Option<bool>, NetworkError>>;
}

pub use AccessPointBackend as NetworkBackend;
pub trait AccessPointBackend: Send + Sync {
    fn dhcp(&self) -> DhcpService {
        DhcpService::Luna
    }

    /// Перевіряє адаптер і дозволи; нічого не змінює.
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, NetworkError>>;
    /// Створює мережу з адресою вчителя `address` (/24) або системною адресою. Повертається лише тоді,
    /// коли точка доступу працює, адресу призначено й DHCP відповідає.
    fn start(
        &self,
        config: NetworkConfig,
        address: Option<Ipv4Addr>,
    ) -> NetFuture<'_, Result<Box<dyn ActiveNetwork>, NetworkError>>;
}

// На час відкату конфігурації другий запуск на іншому менеджері також заборонено.
#[cfg(any(windows, target_os = "linux"))]
static AP_OWNER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Чекаємо завершення фонової роботи після скасування запуску під час закриття вікна.
pub async fn wait_for_cleanup() -> Result<(), NetworkError> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let _done = tokio::time::timeout(std::time::Duration::from_secs(65), AP_OWNER.lock())
            .await
            .map_err(|_| NetworkError::CleanupFailed("перевищено час відновлення мережі".into()))?;
    }
    Ok(())
}

/// Backend поточної платформи.
pub fn platform() -> Arc<dyn NetworkBackend> {
    #[cfg(target_os = "linux")]
    {
        linux::backend()
    }
    #[cfg(windows)]
    {
        Arc::new(windows::HotspotBackend)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        // macOS: публічного API для створення точки доступу немає.
        Arc::new(Unsupported)
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
struct Unsupported;

#[cfg(not(any(target_os = "linux", windows)))]
impl NetworkBackend for Unsupported {
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, NetworkError>> {
        Box::pin(async { Err(NetworkError::UnsupportedPlatform) })
    }
    fn start(
        &self,
        _: NetworkConfig,
        _: Option<Ipv4Addr>,
    ) -> NetFuture<'_, Result<Box<dyn ActiveNetwork>, NetworkError>> {
        Box::pin(async { Err(NetworkError::UnsupportedPlatform) })
    }
}

impl NetworkConfig {
    fn check_consent(&self, iface: &str, current: Option<&str>) -> Result<(), NetworkError> {
        if let Some(id) = current
            && !self
                .consent
                .as_ref()
                .is_some_and(|(name, connection)| name == iface && connection == id)
        {
            return Err(NetworkError::AdapterBusy);
        }
        Ok(())
    }
}

/// Повертає право запуску навіть після скасування майбутнього результату.
struct Claim(Option<NetworkManager>);
impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(m) = self.0.take() {
            m.release(NetworkState::Stopped);
        }
    }
}

async fn bounded<T>(
    work: impl Future<Output = Result<T, NetworkError>>,
    cancel: tokio::sync::oneshot::Receiver<()>,
    secs: u64,
) -> Result<T, NetworkError> {
    tokio::select! {
        biased;
        _=cancel=>Err(NetworkError::Cancelled),
        result=tokio::time::timeout(std::time::Duration::from_secs(secs),work)=>result.map_err(|_|NetworkError::Timeout)?,
    }
}

struct Shared {
    state: NetworkState,
    /// Чи є жива сесія або операція (друга паралельна мережа заборонена).
    busy: bool,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    generation: u64,
}

/// Керування мережею заняття: одна мережа одночасно, стани й події.
#[derive(Clone)]
pub struct NetworkManager {
    backend: Arc<dyn NetworkBackend>,
    shared: Arc<Mutex<Shared>>,
    events: broadcast::Sender<NetworkEvent>,
}

impl NetworkManager {
    pub fn new(backend: Arc<dyn NetworkBackend>) -> Self {
        Self {
            backend,
            shared: Arc::new(Mutex::new(Shared {
                state: NetworkState::Unavailable,
                busy: false,
                cancel: None,
                generation: 0,
            })),
            events: broadcast::channel(64).0,
        }
    }

    pub fn state(&self) -> NetworkState {
        self.lock().state.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<NetworkEvent> {
        self.events.subscribe()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, state: NetworkState) {
        tracing::info!(?state, "Стан мережі");
        self.lock().state = state.clone();
        let _ = self.events.send(NetworkEvent::State(state));
    }

    pub fn dhcp(&self) -> DhcpService {
        self.backend.dhcp()
    }

    pub fn cancel_start(&self) {
        let mut shared = self.lock();
        if let Some(cancel) = shared.cancel.take()
            && cancel.send(()).is_err()
        {
            tracing::debug!("Операція вже завершилась");
        }
    }

    fn claim(&self) -> Result<(Claim, tokio::sync::oneshot::Receiver<()>), NetworkError> {
        let mut s = self.lock();
        if s.busy {
            return Err(NetworkError::AdapterBusy);
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        s.busy = true;
        s.generation = s.generation.wrapping_add(1);
        s.cancel = Some(tx);
        Ok((Claim(Some(self.clone())), rx))
    }

    fn release(&self, state: NetworkState) {
        let mut s = self.lock();
        s.busy = false;
        s.cancel = None;
        s.state = state.clone();
        tracing::info!(?state, "Стан мережі");
        let _ = self.events.send(NetworkEvent::State(state));
    }

    pub async fn check(&self) -> Result<NetworkCapabilities, NetworkError> {
        let (mut claim, cancel) = self.claim()?;
        self.set(NetworkState::Checking);
        let result = bounded(self.backend.capabilities(), cancel, 15).await;
        self.release(match &result {
            Ok(_) => NetworkState::Stopped,
            Err(e) => NetworkState::Error(e.clone()),
        });
        claim.0 = None;
        result
    }

    pub async fn start(&self, config: NetworkConfig) -> Result<NetworkSession, NetworkError> {
        let (mut claim, cancel) = self.claim()?;
        let result = bounded(self.prepare(config), cancel, 160).await;
        match &result {
            Err(e) => self.release(NetworkState::Error(e.clone())),
            Ok(_) => self.lock().cancel = None,
        }
        claim.0 = None;
        result
    }

    async fn prepare(&self, config: NetworkConfig) -> Result<NetworkSession, NetworkError> {
        if !password::is_valid(&config.password) {
            return Err(NetworkError::AccessPointStartFailed(
                "некоректний пароль".into(),
            ));
        }
        self.set(NetworkState::Checking);
        let caps = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            self.backend.capabilities(),
        )
        .await
        .map_err(|_| NetworkError::Timeout)??;
        config.check_consent(&caps.interface, caps.current.as_deref())?;
        self.set(NetworkState::Preparing);
        let address = match self.dhcp() {
            DhcpService::Luna => Some(AddressManager::allocate()?),
            DhcpService::System => None,
            DhcpService::ExistingLan => return Err(NetworkError::UnsupportedPlatform),
        };
        tracing::info!(?address,interface=%caps.interface,backend=caps.backend,dhcp=?self.dhcp(),"Запуск мережі");
        self.set(NetworkState::Starting);
        let mut active = self.backend.start(config, address).await?;
        let info = active.info().clone();
        // Обробник може отримати першу подію відразу після запуску.
        self.set(NetworkState::Ready(info.clone()));
        if let Some(mut rx) = active.take_events() {
            let tx = self.events.clone();
            let shared = self.shared.clone();
            let generation = self.lock().generation;
            tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    // Після зупинки (штатне завершення помічника) подій уже не передаємо.
                    let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    let ready = guard.generation == generation
                        && matches!(guard.state, NetworkState::Ready(_));
                    if !ready {
                        return;
                    }
                    let _ = tx.send(ev);
                }
            });
        }
        Ok(NetworkSession {
            manager: self.clone(),
            active: Some(active),
            info,
        })
    }
}

/// Працююча мережа заняття. Зупиняйте явно ([`NetworkSession::stop`]); якщо
/// сесію просто покинути, мережа зупиниться у фоні, а в разі аварійного
/// завершення Luna її прибере система (див. backend'и).
pub struct NetworkSession {
    manager: NetworkManager,
    active: Option<Box<dyn ActiveNetwork>>,
    info: NetworkInfo,
}

impl NetworkSession {
    pub fn info(&self) -> &NetworkInfo {
        &self.info
    }

    /// Зупиняє мережу. Повертає, чи відновлено попереднє підключення адаптера.
    pub async fn stop(mut self) -> Result<Option<bool>, NetworkError> {
        let active = self.active.take().ok_or(NetworkError::NetworkLost)?;
        self.manager.set(NetworkState::Stopping);
        // Очищення має завершитися навіть після скасування виклику stop.
        tokio::spawn(cleanup(self.manager.clone(), active))
            .await
            .map_err(|e| NetworkError::CleanupFailed(e.to_string()))?
    }
}

async fn cleanup(
    manager: NetworkManager,
    active: Box<dyn ActiveNetwork>,
) -> Result<Option<bool>, NetworkError> {
    let _claim = Claim(Some(manager.clone()));
    let result = tokio::time::timeout(std::time::Duration::from_secs(60), active.stop())
        .await
        .unwrap_or_else(|_| Err(NetworkError::CleanupFailed("перевищено час зупинки".into())));
    if let Err(error) = &result {
        tracing::error!(%error,"Не вдалося завершити мережу");
    }
    result
}

impl Drop for NetworkSession {
    fn drop(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        let manager = self.manager.clone();
        manager.set(NetworkState::Stopping);
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(cleanup(manager, active));
            }
            Err(_) => {
                // Без рантайму асинхронно зупинити не можна: помічник і точка доступу
                // завершаться разом із процесом (закритий stdin / прив'язка до D-Bus).
                drop(active);
                manager.release(NetworkState::Error(NetworkError::CleanupFailed(
                    "відсутнє середовище виконання".into(),
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests;
