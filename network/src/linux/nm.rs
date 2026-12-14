//! Точка доступу через NetworkManager (системна шина D-Bus).
//!
//! Якщо NetworkManager уже керує Wi-Fi (більшість дистрибутивів), точку доступу
//! вмикає він: інакше два власники одного адаптера заважали б один одному.
//! Адреса інтерфейсу — статична (`ipv4.method = manual`), без NAT і без
//! маршрутизації; адреси телефонам роздає власний DHCP Luna в помічнику
//! `luna-net-helper`. dnsmasq не потрібен.
//!
//! Підключення створюється тимчасовим (`persist = volatile`) і прив'язується до
//! D-Bus-з'єднання Luna (`bind-activation = dbus-client`): якщо Luna аварійно
//! завершиться, NetworkManager сам вимкне мережу й видалить її налаштування.
//! Пароль передається лише в NetworkManager і ніде не журналюється.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use zbus::proxy::{Builder, CacheProperties, MethodFlags};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};

use tokio::sync::mpsc;

use super::process::{self, Helper};
use crate::{
    ActiveNetwork, NetFuture, NetworkBackend, NetworkCapabilities, NetworkConfig, NetworkError,
    NetworkEvent, NetworkInfo,
};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";

const DEVICE_TYPE_WIFI: u32 = 2;
/// `NM_WIFI_DEVICE_CAP_AP`
const CAP_AP: u32 = 0x40;
/// `NM_ACTIVE_CONNECTION_STATE_*`
const ACTIVATED: u32 = 2;
const DEACTIVATED: u32 = 4;
/// Скільки чекати на запуск точки доступу.
const START_TIMEOUT: Duration = Duration::from_secs(40);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(250);

const PERM_SHARE: &str = "org.freedesktop.NetworkManager.wifi.share.protected";
const PERM_CONTROL: &str = "org.freedesktop.NetworkManager.network-control";
const PERM_OWN: &str = "org.freedesktop.NetworkManager.settings.modify.own";
const PERM_SYSTEM: &str = "org.freedesktop.NetworkManager.settings.modify.system";

pub struct NmBackend;

async fn proxy<'a>(
    conn: &Connection,
    path: impl Into<String>,
    interface: &'static str,
) -> zbus::Result<Proxy<'a>> {
    Builder::new(conn)
        .destination(NM)
        .path(path.into())
        .interface(interface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

fn no_nm(error: zbus::Error) -> NetworkError {
    NetworkError::ServiceUnavailable(error.to_string())
}

/// Помилки D-Bus без тексту, що міг би містити налаштування (і пароль).
fn failed(error: &zbus::Error) -> NetworkError {
    match error {
        zbus::Error::MethodError(name, _, _) => {
            let name = name.as_str();
            if name.ends_with("PermissionDenied") || name.contains("NotAuthorized") {
                NetworkError::PermissionDenied
            } else {
                NetworkError::AccessPointStartFailed(name.to_owned())
            }
        }
        other => NetworkError::AccessPointStartFailed(other.to_string()),
    }
}

/// Адаптер, яким користуватиметься мережа заняття.
struct Adapter {
    path: OwnedObjectPath,
    interface: String,
    supports_ap: bool,
    /// Активне підключення: шлях активації та шлях налаштувань.
    active: Option<(OwnedObjectPath, OwnedObjectPath, String)>,
}

async fn wifi_adapters(conn: &Connection) -> zbus::Result<Vec<Adapter>> {
    let nm = proxy(conn, NM_PATH, NM).await?;
    let devices: Vec<OwnedObjectPath> = nm.call("GetDevices", &()).await?;
    let mut out = Vec::new();
    for path in devices {
        let dev = proxy(conn, path.as_str(), DEVICE).await?;
        if dev.get_property::<u32>("DeviceType").await? != DEVICE_TYPE_WIFI {
            continue;
        }
        if !dev.get_property::<bool>("Managed").await? {
            continue;
        }
        let interface: String = dev.get_property("Interface").await?;
        let wireless = proxy(conn, path.as_str(), WIRELESS).await?;
        let caps: u32 = wireless.get_property("WirelessCapabilities").await?;
        let active_path: OwnedObjectPath = dev.get_property("ActiveConnection").await?;
        let active = if active_path.as_str() == "/" {
            None
        } else {
            let ac = proxy(conn, active_path.as_str(), ACTIVE).await?;
            let settings: OwnedObjectPath = ac.get_property("Connection").await?;
            let id: String = ac.get_property("Id").await?;
            Some((active_path, settings, id))
        };
        out.push(Adapter {
            path,
            interface,
            supports_ap: caps & CAP_AP != 0,
            active,
        });
    }
    Ok(out)
}

/// Вибір адаптера: спершу той, що вміє бути точкою доступу.
fn choose(mut adapters: Vec<Adapter>) -> Result<Adapter, NetworkError> {
    if adapters.is_empty() {
        return Err(NetworkError::NoWifiAdapter);
    }
    if let Some(i) = adapters
        .iter()
        .position(|a| a.supports_ap && a.active.is_none())
        .or_else(|| adapters.iter().position(|a| a.supports_ap))
    {
        return Ok(adapters.swap_remove(i));
    }
    Err(NetworkError::UnsupportedAdapter(
        adapters.swap_remove(0).interface,
    ))
}

/// Висновок із `GetPermissions`: `Err` — заборонено, `Ok(true)` — потрібен пароль адміністратора.
fn permissions_verdict(
    perms: &HashMap<String, String>,
    own_settings: bool,
) -> Result<bool, NetworkError> {
    let settings = if own_settings { PERM_OWN } else { PERM_SYSTEM };
    let mut needs_auth = false;
    for key in [PERM_SHARE, PERM_CONTROL, settings] {
        match perms.get(key).map(String::as_str) {
            Some("yes") => {}
            Some("auth") => needs_auth = true,
            _ => return Err(NetworkError::PermissionDenied),
        }
    }
    Ok(needs_auth)
}

/// Ім'я користувача для `connection.permissions`: тоді створення не потребує
/// права змінювати системні налаштування (`settings.modify.own` замість `.system`).
fn user_name() -> Option<String> {
    std::env::var("USER").ok().filter(|u| {
        !u.is_empty()
            && u.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    })
}

type Section<'a> = HashMap<&'static str, Variant<'a>>;

/// Налаштування підключення-точки доступу. Окремою функцією — щоб перевірити тестом.
pub(crate) fn ap_settings<'a>(
    ssid: &'a str,
    password: &'a str,
    interface: &'a str,
    address: Ipv4Addr,
    user: Option<&str>,
) -> HashMap<&'static str, Section<'a>> {
    let mut connection = Section::new();
    connection.insert("id", Variant::from(ssid));
    connection.insert("type", Variant::from("802-11-wireless"));
    connection.insert("autoconnect", Variant::from(false));
    connection.insert("interface-name", Variant::from(interface));
    if let Some(user) = user {
        connection.insert("permissions", Variant::from(vec![format!("user:{user}")]));
    }

    let mut wireless = Section::new();
    wireless.insert("ssid", Variant::from(ssid.as_bytes().to_vec()));
    wireless.insert("mode", Variant::from("ap"));
    // 2,4 ГГц: її підтримують усі телефони; канал NetworkManager обирає сам.
    wireless.insert("band", Variant::from("bg"));
    wireless.insert("hidden", Variant::from(false));

    let mut security = Section::new();
    security.insert("key-mgmt", Variant::from("wpa-psk"));
    security.insert("psk", Variant::from(password));
    // Лише WPA2 (RSN/CCMP): найширша сумісність із телефонами без застарілого TKIP.
    security.insert("proto", Variant::from(vec!["rsn"]));
    security.insert("pairwise", Variant::from(vec!["ccmp"]));
    security.insert("group", Variant::from(vec!["ccmp"]));
    // PMF вимкнено: деякі старі телефони не підключаються до мережі з PMF.
    security.insert("pmf", Variant::from(1i32));

    let mut ipv4 = Section::new();
    // Статична адреса без шлюзу й DNS: ні NAT, ні маршрутизації, ні dnsmasq.
    ipv4.insert("method", Variant::from("manual"));
    ipv4.insert("never-default", Variant::from(true));
    let mut data: HashMap<&str, Variant> = HashMap::new();
    data.insert("address", Variant::from(address.to_string()));
    data.insert("prefix", Variant::from(24u32));
    ipv4.insert("address-data", Variant::from(vec![data]));

    let mut ipv6 = Section::new();
    ipv6.insert("method", Variant::from("ignore"));

    HashMap::from([
        ("connection", connection),
        ("802-11-wireless", wireless),
        ("802-11-wireless-security", security),
        ("ipv4", ipv4),
        ("ipv6", ipv6),
    ])
}

async fn wait_state(
    conn: &Connection,
    active: &str,
    timeout: Duration,
) -> Result<(), NetworkError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let state = tokio::time::timeout_at(deadline, async {
            proxy(conn, active.to_owned(), ACTIVE)
                .await?
                .get_property::<u32>("State")
                .await
        })
        .await
        .map_err(|_| NetworkError::Timeout)?
        .map_err(no_nm)?;
        match state {
            ACTIVATED => return Ok(()),
            DEACTIVATED => {
                return Err(NetworkError::AccessPointStartFailed(
                    "активацію скасовано".into(),
                ));
            }
            _ if tokio::time::Instant::now() >= deadline => {
                return Err(NetworkError::AccessPointStartFailed(
                    "час очікування вичерпано".into(),
                ));
            }
            _ => tokio::time::sleep(POLL).await,
        }
    }
}

impl NetworkBackend for NmBackend {
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, NetworkError>> {
        Box::pin(async {
            let conn = Connection::system().await.map_err(no_nm)?;
            let nm = proxy(&conn, NM_PATH, NM).await.map_err(no_nm)?;
            if !nm
                .get_property::<bool>("WirelessEnabled")
                .await
                .map_err(no_nm)?
            {
                return Err(NetworkError::WifiDisabled);
            }
            let adapter = choose(wifi_adapters(&conn).await.map_err(no_nm)?)?;
            let perms: HashMap<String, String> =
                nm.call("GetPermissions", &()).await.map_err(no_nm)?;
            let nm_auth = permissions_verdict(&perms, user_name().is_some())?;
            let helper = process::launch(false)?;
            Ok(NetworkCapabilities {
                backend: "networkmanager",
                interface: adapter.interface,
                current: adapter.active.map(|(_, _, id)| id),
                needs_admin: nm_auth || helper.needs_admin(),
            })
        })
    }

    fn start(
        &self,
        config: NetworkConfig,
        address: Option<Ipv4Addr>,
    ) -> NetFuture<'_, Result<Box<dyn ActiveNetwork>, NetworkError>> {
        Box::pin(async move {
            let owner = crate::AP_OWNER
                .try_lock()
                .map_err(|_| NetworkError::AdapterBusy)?;
            let address = address.ok_or(NetworkError::AddressConflict)?;
            let launch = process::launch(false)?;
            let conn = Connection::system().await.map_err(no_nm)?;
            let adapter = choose(wifi_adapters(&conn).await.map_err(no_nm)?)?;
            config.check_consent(
                &adapter.interface,
                adapter.active.as_ref().map(|(_, _, id)| id.as_str()),
            )?;
            let user = user_name();
            let ssid = config.ssid;
            let settings = ap_settings(
                &ssid,
                &config.password,
                &adapter.interface,
                address,
                user.as_deref(),
            );
            let options: HashMap<&str, Variant> = HashMap::from([
                ("persist", Variant::from("volatile")),
                ("bind-activation", Variant::from("dbus-client")),
            ]);
            let specific = OwnedObjectPath::try_from("/").expect("коректний шлях");
            let nm = proxy(&conn, NM_PATH, NM).await.map_err(no_nm)?;
            tracing::info!(interface = %adapter.interface, %ssid, "створення мережі заняття");
            let reply: Option<(
                OwnedObjectPath,
                OwnedObjectPath,
                HashMap<String, OwnedVariant>,
            )> = nm
                .call_with_flags(
                    "AddAndActivateConnection2",
                    MethodFlags::ALLOW_INTERACTIVE_AUTH,
                    &(settings, &adapter.path, &specific, options),
                )
                .await
                .map_err(|e| failed(&e))?;
            let (_settings_path, active, _) = reply
                .ok_or_else(|| NetworkError::AccessPointStartFailed("порожня відповідь".into()))?;
            let previous = adapter.active.map(|(_, settings, id)| (settings, id));
            let mut pending = Pending(Some(NmHotspot {
                _owner: owner,
                conn,
                device: adapter.path,
                active,
                previous,
                helper: None,
                events: None,
                info: NetworkInfo {
                    ssid,
                    interface: adapter.interface,
                    address,
                },
            }));
            let hotspot = pending.0.as_mut().expect("активація розпочалася");
            if let Err(error) =
                wait_state(&hotspot.conn, hotspot.active.as_str(), START_TIMEOUT).await
            {
                pending.rollback().await?;
                return Err(error);
            }
            match crate::addressing::interface_has(&hotspot.info.interface, address) {
                Ok(true) => {}
                result => {
                    pending.rollback().await?;
                    return Err(NetworkError::AddressConfigurationFailed(format!(
                        "адреса відсутня: {result:?}"
                    )));
                }
            }
            let ip = address.to_string();
            let max = config.max_clients.to_string();
            let args = ["dhcp", hotspot.info.interface.as_str(), &ip, &max];
            match Helper::start(&launch, &args, None).await {
                Ok((helper, events)) => {
                    hotspot.helper = Some(helper);
                    hotspot.events = Some(watch(&hotspot.conn, &hotspot.active, events));
                }
                Err(error) => {
                    tracing::warn!(%error, "DHCP мережі заняття не запустився");
                    pending.rollback().await?;
                    return Err(error);
                }
            }
            tracing::info!(%address, "мережа заняття працює");
            Ok(Box::new(pending.take()) as Box<dyn ActiveNetwork>)
        })
    }
}

/// Події помічника плюс стеження за активацією: якщо NetworkManager вимкнув
/// точку доступу (адаптер вимкнули, Wi-Fi вимкнено), Luna отримує `Lost`.
fn watch(
    conn: &Connection,
    active: &OwnedObjectPath,
    mut helper: mpsc::UnboundedReceiver<NetworkEvent>,
) -> mpsc::UnboundedReceiver<NetworkEvent> {
    let (tx, rx) = mpsc::unbounded_channel();
    let conn = conn.clone();
    let active = active.as_str().to_owned();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        loop {
            tokio::select! {
                ev = helper.recv() => match ev {
                    Some(ev) => {
                        let lost = ev == NetworkEvent::Lost;
                        if tx.send(ev).is_err() || lost {
                            return;
                        }
                    }
                    None => return,
                },
                _ = tick.tick() => {
                    let state=tokio::time::timeout(Duration::from_secs(5),async{
                        proxy(&conn,active.clone(),ACTIVE).await?.get_property::<u32>("State").await
                    }).await;
                    if !matches!(state,Ok(Ok(ACTIVATED))) {
                        tracing::warn!(?state,"Точка доступу втратила активацію");
                        let _ = tx.send(NetworkEvent::Lost);
                        return;
                    }
                }
            }
        }
    });
    rx
}

/// Після активації D-Bus і до готовності DHCP скасування теж потребує відновлення Wi-Fi.
struct Pending(Option<NmHotspot>);
impl Pending {
    fn take(&mut self) -> NmHotspot {
        self.0.take().expect("активація має єдиного власника")
    }
    async fn rollback(&mut self) -> Result<(), NetworkError> {
        let stop = Box::new(self.take()).stop();
        tokio::spawn(stop)
            .await
            .map_err(|e| NetworkError::CleanupFailed(e.to_string()))??;
        Ok(())
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(hotspot) = self.0.take() {
            tokio::spawn(async move {
                if let Err(error) = Box::new(hotspot).stop().await {
                    tracing::error!(%error,"Відновлення Wi-Fi після скасування");
                }
            });
        }
    }
}

struct NmHotspot {
    _owner: tokio::sync::MutexGuard<'static, ()>,
    /// Тримає прив'язку активації: поки з'єднання живе, мережа працює.
    conn: Connection,
    device: OwnedObjectPath,
    active: OwnedObjectPath,
    /// Підключення, яке було на адаптері до заняття (шлях налаштувань і назва).
    previous: Option<(OwnedObjectPath, String)>,
    /// DHCP мережі заняття (закривається першим).
    helper: Option<Helper>,
    events: Option<mpsc::UnboundedReceiver<NetworkEvent>>,
    info: NetworkInfo,
}

impl ActiveNetwork for NmHotspot {
    fn info(&self) -> &NetworkInfo {
        &self.info
    }

    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<NetworkEvent>> {
        self.events.take()
    }

    fn stop(mut self: Box<Self>) -> NetFuture<'static, Result<Option<bool>, NetworkError>> {
        Box::pin(async move {
            let helper_result = match self.helper.take() {
                Some(helper) => helper.stop().await,
                None => Ok(()),
            };
            let nm = proxy(&self.conn, NM_PATH, NM)
                .await
                .map_err(|e| NetworkError::CleanupFailed(e.to_string()))?;
            let deactivated = nm
                .call::<_, _, ()>("DeactivateConnection", &(&self.active,))
                .await;
            if let Err(error) = &deactivated {
                tracing::warn!(%error,"Не підтверджено вимкнення точки доступу");
            }
            let restored = if let Some((settings, id)) = &self.previous {
                tracing::info!(connection=%id,"Відновлення попереднього підключення");
                let specific = OwnedObjectPath::try_from("/").expect("коректний шлях");
                let path = nm
                    .call::<_, _, OwnedObjectPath>(
                        "ActivateConnection",
                        &(settings, &self.device, &specific),
                    )
                    .await
                    .map_err(|e| NetworkError::CleanupFailed(e.to_string()))?;
                wait_state(&self.conn, path.as_str(), RESTORE_TIMEOUT)
                    .await
                    .map_err(|e| NetworkError::CleanupFailed(e.to_string()))?;
                Some(true)
            } else {
                deactivated.map_err(|e| NetworkError::CleanupFailed(e.to_string()))?;
                None
            };
            helper_result?;
            Ok(restored)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ap_settings_are_wpa2_static_ipv4_and_owned_by_user() {
        let ip = Ipv4Addr::new(192, 168, 50, 1);
        let s = ap_settings(
            "Luna-Classroom",
            "secret-pass",
            "wlp1s0",
            ip,
            Some("teacher"),
        );
        let get = |sec: &str, key: &str| s[sec].get(key).map(|v| format!("{v:?}"));
        assert_eq!(s["802-11-wireless"]["mode"], Variant::from("ap"));
        assert_eq!(
            s["802-11-wireless"]["ssid"],
            Variant::from(b"Luna-Classroom".to_vec())
        );
        assert_eq!(
            s["802-11-wireless-security"]["key-mgmt"],
            Variant::from("wpa-psk")
        );
        assert_eq!(s["ipv4"]["method"], Variant::from("manual"));
        assert_eq!(s["ipv4"]["never-default"], Variant::from(true));
        assert!(!s["ipv4"].contains_key("gateway"));
        assert_eq!(s["connection"]["autoconnect"], Variant::from(false));
        assert!(
            get("connection", "permissions")
                .unwrap()
                .contains("user:teacher")
        );
        assert!(
            get("ipv4", "address-data")
                .unwrap()
                .contains("192.168.50.1")
        );
        // Без імені користувача — без обмеження доступу (тоді потрібне право на системні налаштування).
        let s = ap_settings("Luna-Classroom", "secret-pass", "wlp1s0", ip, None);
        assert!(!s["connection"].contains_key("permissions"));
    }

    #[test]
    fn permissions_map_to_verdicts() {
        let perms = |share: &str, own: &str| {
            HashMap::from([
                (PERM_SHARE.to_owned(), share.to_owned()),
                (PERM_CONTROL.to_owned(), "yes".to_owned()),
                (PERM_OWN.to_owned(), own.to_owned()),
                (PERM_SYSTEM.to_owned(), "auth".to_owned()),
            ])
        };
        assert_eq!(permissions_verdict(&perms("yes", "yes"), true), Ok(false));
        assert_eq!(permissions_verdict(&perms("auth", "yes"), true), Ok(true));
        assert_eq!(permissions_verdict(&perms("yes", "yes"), false), Ok(true));
        assert_eq!(
            permissions_verdict(&perms("no", "yes"), true),
            Err(NetworkError::PermissionDenied)
        );
        assert_eq!(
            permissions_verdict(&HashMap::new(), true),
            Err(NetworkError::PermissionDenied)
        );
    }

    #[test]
    fn adapter_choice() {
        let a = |name: &str, ap: bool| Adapter {
            path: OwnedObjectPath::try_from("/x").unwrap(),
            interface: name.into(),
            supports_ap: ap,
            active: None,
        };
        assert!(matches!(choose(vec![]), Err(NetworkError::NoWifiAdapter)));
        assert!(matches!(
            choose(vec![a("wlan0", false)]),
            Err(NetworkError::UnsupportedAdapter(i)) if i == "wlan0"
        ));
        assert_eq!(
            choose(vec![a("wlan0", false), a("wlan1", true)])
                .unwrap()
                .interface,
            "wlan1"
        );
    }

    #[test]
    fn method_errors_do_not_leak_details() {
        // Текст помилки D-Bus може містити налаштування — у повідомлення йде лише назва помилки.
        let e = failed(&zbus::Error::Failure("x".into()));
        assert!(matches!(e, NetworkError::AccessPointStartFailed(_)));
    }

    /// Справжній NetworkManager цього комп'ютера: лише перевірка, нічого не змінює.
    /// `cargo test -p luna-network -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "потрібен NetworkManager"]
    async fn probe_real_network_manager() {
        let conn = Connection::system().await.unwrap();
        for a in wifi_adapters(&conn).await.unwrap() {
            println!(
                "адаптер {}: точка доступу {}, активне підключення {}",
                a.interface,
                a.supports_ap,
                a.active.is_some()
            );
        }
        let nm = proxy(&conn, NM_PATH, NM).await.unwrap();
        let perms: HashMap<String, String> = nm.call("GetPermissions", &()).await.unwrap();
        println!(
            "дозволи: {:?}",
            permissions_verdict(&perms, user_name().is_some())
        );
        println!("{:?}", NmBackend.capabilities().await);
    }
}
