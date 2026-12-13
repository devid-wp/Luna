use std::net::{IpAddr, Ipv4Addr};

/// Інтерфейси віртуальних мереж (контейнери, VM), які не підходять для підключення учнів.
const VIRTUAL_PREFIXES: &[&str] = &[
    "docker", "veth", "br-", "virbr", "vmnet", "vboxnet", "tun", "tap",
];

/// Визначає IPv4-адресу ноутбука в локальній мережі.
///
/// Віддає перевагу приватним адресам фізичних інтерфейсів.
pub fn lan_ipv4() -> Option<Ipv4Addr> {
    let interfaces = match local_ip_address::list_afinet_netifas() {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(%error, "не вдалося отримати список мережевих інтерфейсів");
            return None;
        }
    };
    let candidates = interfaces.into_iter().filter_map(|(name, ip)| match ip {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() => {
            Some((name, v4))
        }
        _ => None,
    });
    pick(candidates)
}

fn pick(candidates: impl Iterator<Item = (String, Ipv4Addr)>) -> Option<Ipv4Addr> {
    let mut fallback = None;
    for (name, ip) in candidates {
        let virtual_iface = VIRTUAL_PREFIXES.iter().any(|p| name.starts_with(p));
        if ip.is_private() && !virtual_iface {
            return Some(ip);
        }
        fallback.get_or_insert(ip);
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, ip: [u8; 4]) -> (String, Ipv4Addr) {
        (name.to_owned(), Ipv4Addr::from(ip))
    }

    #[test]
    fn prefers_physical_private_interface() {
        let list = vec![c("docker0", [172, 17, 0, 1]), c("wlan0", [192, 168, 1, 5])];
        assert_eq!(pick(list.into_iter()), Some(Ipv4Addr::new(192, 168, 1, 5)));
    }

    #[test]
    fn falls_back_to_any_address() {
        let list = vec![c("docker0", [172, 17, 0, 1])];
        assert_eq!(pick(list.into_iter()), Some(Ipv4Addr::new(172, 17, 0, 1)));
        assert_eq!(pick(std::iter::empty()), None);
    }
}
