//! Точка доступу без NetworkManager: помічник із правами root запускає hostapd
//! (з комплекту Luna або системний), призначає адресу через rtnetlink і запускає
//! DHCP. Усе створене помічник прибирає під час зупинки або коли Luna зникає.

use std::net::Ipv4Addr;

use tokio::sync::mpsc;

use super::helper::find_hostapd;
use super::netlink;
use super::process::{self, Helper};
use crate::{
    ActiveNetwork, NetFuture, NetworkBackend, NetworkCapabilities, NetworkConfig, NetworkError,
    NetworkEvent, NetworkInfo, addressing,
};

pub struct DirectBackend;

/// Wi-Fi інтерфейс, адаптер якого вміє бути точкою доступу.
fn ap_interface() -> Result<String, NetworkError> {
    let wiphys =
        netlink::wiphys().map_err(|e| NetworkError::ServiceUnavailable(format!("nl80211: {e}")))?;
    let mut any_wifi = None;
    let mut occupied = false;
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .map_err(|e| NetworkError::AccessPointStartFailed(e.to_string()))?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|e| NetworkError::ServiceUnavailable(e.to_string()))?;
    names.sort();
    for name in names {
        let Some((mode, phy)) = netlink::interface_mode(&name)
            .map_err(|e| NetworkError::ServiceUnavailable(e.to_string()))?
        else {
            continue;
        };
        any_wifi.get_or_insert_with(|| name.clone());
        if wiphys.iter().any(|w| w.index == phy && w.supports_ap) {
            // Інтерфейс з IPv4-адресою зараз підключений до іншої мережі.
            let busy = addressing::interfaces()
                .map_err(|e| NetworkError::ServiceUnavailable(e.to_string()))?
                .iter()
                .any(|i| i.name == name);
            if busy
                || mode != netlink::NL80211_IFTYPE_STATION
                || netlink::has_carrier(&name)
                    .map_err(|e| NetworkError::ServiceUnavailable(e.to_string()))?
            {
                occupied = true;
                continue;
            }
            return Ok(name);
        }
    }
    if occupied {
        return Err(NetworkError::AdapterBusy);
    }
    Err(match any_wifi {
        Some(name) => NetworkError::UnsupportedAdapter(name),
        None => NetworkError::NoWifiAdapter,
    })
}

impl NetworkBackend for DirectBackend {
    fn capabilities(&self) -> NetFuture<'_, Result<NetworkCapabilities, NetworkError>> {
        Box::pin(async {
            let interface = ap_interface()?;
            if find_hostapd().is_none() {
                return Err(NetworkError::ComponentMissing("hostapd".into()));
            }
            let launch = process::launch(true)?;
            Ok(NetworkCapabilities {
                backend: "hostapd",
                current: None,
                interface,
                needs_admin: launch.needs_admin(),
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
            let interface = ap_interface()?;
            let launch = process::launch(true)?;
            let ip = address.to_string();
            let args = ["ap", interface.as_str(), &ip, &config.ssid];
            let (helper, events) = Helper::start(&launch, &args, Some(&config.password)).await?;
            Ok(Box::new(DirectNetwork {
                _owner: owner,
                helper: Some(helper),
                events: Some(events),
                info: NetworkInfo {
                    ssid: config.ssid,
                    interface,
                    address,
                },
            }) as Box<dyn ActiveNetwork>)
        })
    }
}

struct DirectNetwork {
    _owner: tokio::sync::MutexGuard<'static, ()>,
    helper: Option<Helper>,
    events: Option<mpsc::UnboundedReceiver<NetworkEvent>>,
    info: NetworkInfo,
}

impl ActiveNetwork for DirectNetwork {
    fn info(&self) -> &NetworkInfo {
        &self.info
    }

    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<NetworkEvent>> {
        self.events.take()
    }

    fn stop(mut self: Box<Self>) -> NetFuture<'static, Result<Option<bool>, NetworkError>> {
        Box::pin(async move {
            if let Some(h) = self.helper.take() {
                h.stop().await?;
            }
            // Попереднє підключення без NetworkManager відновлює служба, що ним керувала
            // (wpa_supplicant/iwd); Luna його не чіпала.
            Ok(None)
        })
    }
}
