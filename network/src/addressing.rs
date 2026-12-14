//! Вибір підмережі заняття без конфліктів з уже активними мережами.

#[cfg(unix)]
use crate::Interface;
use std::net::Ipv4Addr;

/// Адреса інтерфейсу з довжиною префікса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Net {
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

impl Ipv4Net {
    pub fn mask(self) -> u32 {
        u32::MAX
            .checked_shl(32 - u32::from(self.prefix))
            .unwrap_or(0)
    }

    pub fn network(self) -> u32 {
        u32::from(self.ip) & self.mask()
    }

    /// Чи перетинаються дві мережі (одна містить іншу).
    pub fn overlaps(self, other: Ipv4Net) -> bool {
        let mask = self.mask() & other.mask();
        u32::from(self.ip) & mask == u32::from(other.ip) & mask
    }
}

/// Кандидати для мережі заняття (адреса вчителя, /24) у порядку переваги.
pub const CANDIDATES: &[Ipv4Addr] = &[
    Ipv4Addr::new(192, 168, 50, 1),
    Ipv4Addr::new(192, 168, 77, 1),
    Ipv4Addr::new(10, 77, 0, 1),
    Ipv4Addr::new(172, 29, 50, 1),
];

/// Перша підмережа-кандидат, що не перетинається з жодною з `existing`.
/// `own` — адреса, яка вже належить мережі заняття (її не вважаємо конфліктом).
pub fn choose(existing: &[(String, Ipv4Net)], own_iface: Option<&str>) -> Option<Ipv4Addr> {
    CANDIDATES.iter().copied().find(|c| {
        let net = Ipv4Net { ip: *c, prefix: 24 };
        !existing
            .iter()
            .filter(|(name, _)| Some(name.as_str()) != own_iface)
            .any(|(_, e)| !e.ip.is_loopback() && e.overlaps(net))
    })
}

/// IPv4-адреси всіх інтерфейсів (ім'я, адреса/префікс).
#[cfg(unix)]
pub fn interfaces() -> std::io::Result<Vec<Interface>> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs заповнює список, який звільняємо freeifaddrs нижче.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: вузол списку з getifaddrs, живий до freeifaddrs.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_flags & (libc::IFF_UP | libc::IFF_RUNNING) as u32
            != (libc::IFF_UP | libc::IFF_RUNNING) as u32
        {
            continue;
        }
        if ifa.ifa_addr.is_null() || ifa.ifa_netmask.is_null() {
            continue;
        }
        // SAFETY: sa_family читається з коректної sockaddr.
        if i32::from(unsafe { (*ifa.ifa_addr).sa_family }) != libc::AF_INET {
            continue;
        }
        // SAFETY: для AF_INET це sockaddr_in.
        let (addr, mask) = unsafe {
            let a = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let m = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
            (
                u32::from_be(a.sin_addr.s_addr),
                u32::from_be(m.sin_addr.s_addr),
            )
        };
        // SAFETY: ifa_name — C-рядок.
        let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        out.push(Interface {
            wifi: name.starts_with("wl"),
            name,
            network: Ipv4Net {
                ip: Ipv4Addr::from(addr),
                prefix: mask.count_ones() as u8,
            },
        });
    }
    // SAFETY: список отримано з getifaddrs.
    unsafe { libc::freeifaddrs(head) };
    Ok(out)
}

#[cfg(windows)]
pub use crate::windows_interfaces::interfaces;

pub fn interface_has(iface: &str, ip: Ipv4Addr) -> std::io::Result<bool> {
    Ok(interfaces()?
        .iter()
        .any(|i| i.name == iface && i.network.ip == ip))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(name: &str, ip: [u8; 4], prefix: u8) -> (String, Ipv4Net) {
        (
            name.into(),
            Ipv4Net {
                ip: Ipv4Addr::from(ip),
                prefix,
            },
        )
    }

    #[test]
    fn default_subnet_when_free() {
        let existing = [
            n("lo", [127, 0, 0, 1], 8),
            n("wlan0", [192, 168, 1, 23], 24),
        ];
        assert_eq!(
            choose(&existing, None),
            Some(Ipv4Addr::new(192, 168, 50, 1))
        );
    }

    #[test]
    fn conflicting_subnets_are_skipped() {
        // Школа вже використовує 192.168.50.0/24, а VPN — увесь 10.0.0.0/8.
        let existing = [
            n("eth0", [192, 168, 50, 7], 24),
            n("tun0", [10, 1, 2, 3], 8),
        ];
        assert_eq!(
            choose(&existing, None),
            Some(Ipv4Addr::new(192, 168, 77, 1))
        );
        // Широка мережа 192.168.0.0/16 перекриває обидва перші кандидати.
        let wide = [n("eth0", [192, 168, 3, 3], 16)];
        assert_eq!(choose(&wide, None), Some(Ipv4Addr::new(10, 77, 0, 1)));
        // Усе зайнято.
        let all = [
            n("a", [192, 168, 0, 1], 16),
            n("b", [10, 0, 0, 1], 8),
            n("c", [172, 16, 0, 1], 12),
        ];
        assert_eq!(choose(&all, None), None);
    }

    #[test]
    fn own_interface_is_not_a_conflict() {
        let existing = [n("wlp1s0", [192, 168, 50, 1], 24)];
        assert_eq!(
            choose(&existing, Some("wlp1s0")),
            Some(Ipv4Addr::new(192, 168, 50, 1))
        );
    }

    #[test]
    fn real_interfaces_are_listed() {
        assert!(
            interfaces()
                .unwrap()
                .iter()
                .any(|i| i.network.ip.is_loopback())
        );
    }
}
