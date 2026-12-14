//! Спільний вибір адрес для URL та ICE. Доступність HTTP перевіряє контролер.
use crate::{
    NetworkError, NetworkInfo,
    addressing::{self, Ipv4Net},
};
use std::net::Ipv4Addr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub network: Ipv4Net,
    pub wifi: bool,
}

pub struct InterfaceManager;
impl InterfaceManager {
    pub fn active() -> Result<Vec<Interface>, NetworkError> {
        addressing::interfaces().map_err(|e| NetworkError::ServiceUnavailable(e.to_string()))
    }
}

pub struct NetworkDiscovery;
impl NetworkDiscovery {
    pub fn candidates(
        ap: Option<&NetworkInfo>,
        selected: Option<&str>,
    ) -> Result<Vec<Interface>, NetworkError> {
        Self::rank(InterfaceManager::active()?, ap, selected)
    }

    fn rank(
        mut interfaces: Vec<Interface>,
        ap: Option<&NetworkInfo>,
        selected: Option<&str>,
    ) -> Result<Vec<Interface>, NetworkError> {
        interfaces.retain(|i| {
            let ip = i.network.ip;
            if ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.is_broadcast()
                || i.network.prefix > 30
            {
                return false;
            }
            if let Some(ap) = ap {
                return i.name == ap.interface && ip == ap.address;
            }
            // Явний вибір учителя — лише цей інтерфейс: сторінка не публікується
            // через інші, навіть якщо вибраний зараз недоступний.
            if let Some(selected) = selected {
                return i.name == selected;
            }
            let name = i.name.to_ascii_lowercase();
            ![
                "docker",
                "veth",
                "virbr",
                "br-",
                "vmnet",
                "vboxnet",
                "tun",
                "utun",
                "tap",
                "tailscale",
                "wg",
                "vethernet",
                "zerotier",
            ]
            .iter()
            .any(|p| name.starts_with(p))
        });
        interfaces.sort_by_key(|i| (!i.network.ip.is_private(), !i.wifi));
        if interfaces.is_empty() {
            return Err(NetworkError::NetworkLost);
        }
        Ok(interfaces)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DhcpService {
    Luna,
    System,
    ExistingLan,
}

pub struct AddressManager;
impl AddressManager {
    pub fn allocate() -> Result<Ipv4Addr, NetworkError> {
        let used = InterfaceManager::active()?
            .into_iter()
            .map(|i| (i.name, i.network))
            .collect::<Vec<_>>();
        #[cfg(target_os = "linux")]
        let mut used = used;
        #[cfg(target_os = "linux")]
        for route in crate::linux::netlink::routes()
            .map_err(|e| NetworkError::AddressConfigurationFailed(e.to_string()))?
        {
            used.push(("маршрут".into(), route));
        }
        addressing::choose(&used, None).ok_or(NetworkError::AddressConflict)
    }
}

#[derive(Debug, Clone)]
pub struct NetworkDiagnostics {
    pub platform: &'static str,
    pub interface: String,
    pub ip: Ipv4Addr,
    pub dhcp: DhcpService,
}

impl NetworkDiagnostics {
    pub fn new(interface: &Interface, dhcp: DhcpService) -> Self {
        Self {
            platform: std::env::consts::OS,
            interface: interface.name.clone(),
            ip: interface.network.ip,
            dhcp,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(name: &str, last: u8) -> Interface {
        Interface {
            name: name.into(),
            network: Ipv4Net {
                ip: Ipv4Addr::new(10, 0, 0, last),
                prefix: 24,
            },
            wifi: name == "wifi",
        }
    }
    #[test]
    fn selected_and_ap_take_priority_and_loss_is_explicit() {
        let list = vec![item("eth", 1), item("wifi", 2), item("docker0", 3)];
        let ap = NetworkInfo {
            interface: "wifi".into(),
            address: list[1].network.ip,
            ssid: "Luna".into(),
        };
        assert_eq!(
            NetworkDiscovery::rank(list.clone(), None, None).unwrap()[0].name,
            "wifi"
        );
        assert_eq!(
            NetworkDiscovery::rank(list.clone(), None, Some("eth")).unwrap(),
            vec![item("eth", 1)]
        );
        assert_eq!(
            NetworkDiscovery::rank(list.clone(), None, Some("gone")),
            Err(NetworkError::NetworkLost)
        );
        assert_eq!(
            NetworkDiscovery::rank(list, Some(&ap), Some("eth")).unwrap(),
            vec![item("wifi", 2)]
        );
        assert_eq!(
            NetworkDiscovery::rank(vec![item("wifi", 9), item("eth", 2)], Some(&ap), None),
            Err(NetworkError::NetworkLost)
        );
    }
    #[test]
    fn rejects_loopback_and_tunnels() {
        let mut local = item("lo", 1);
        local.network.ip = Ipv4Addr::LOCALHOST;
        assert!(NetworkDiscovery::rank(vec![local, item("tailscale0", 2)], None, None).is_err());
    }
}
