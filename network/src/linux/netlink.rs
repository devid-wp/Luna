//! Мінімальний клієнт netlink (Linux): nl80211 (можливості Wi-Fi адаптера,
//! режим інтерфейсу) і rtnetlink (адреса й стан інтерфейсу).
//!
//! Запити до nl80211 на читання не потребують привілеїв. Зміна адрес і стану
//! інтерфейсу — лише в помічнику з `CAP_NET_ADMIN`.

use std::ffi::CString;
use std::io;
use std::net::Ipv4Addr;

const NETLINK_ROUTE: i32 = 0;
const NETLINK_GENERIC: i32 = 16;

const NLM_F_REQUEST: u16 = 1;
const NLM_F_ACK: u16 = 4;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLA_F_NESTED: u16 = 0x8000;

const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const NL80211_CMD_GET_WIPHY: u8 = 1;
const NL80211_CMD_GET_INTERFACE: u8 = 5;
const NL80211_ATTR_WIPHY: u16 = 1;
const NL80211_ATTR_WIPHY_NAME: u16 = 2;
const NL80211_ATTR_IFINDEX: u16 = 3;
const NL80211_ATTR_IFTYPE: u16 = 5;
const NL80211_ATTR_SUPPORTED_IFTYPES: u16 = 32;
const NL80211_ATTR_SPLIT_WIPHY_DUMP: u16 = 0xae;
pub const NL80211_IFTYPE_STATION: u32 = 2;
pub const NL80211_IFTYPE_AP: u32 = 3;

const RTM_NEWADDR: u16 = 20;
const RTM_DELADDR: u16 = 21;
const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_BROADCAST: u16 = 4;

struct Socket {
    fd: i32,
    seq: u32,
}

impl Socket {
    fn open(protocol: i32) -> io::Result<Self> {
        // SAFETY: звичайний системний виклик; дескриптор закривається в Drop.
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                protocol,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // Тайм-аут читання: зламаний драйвер не повинен «підвісити» Luna.
        let tv = libc::timeval {
            tv_sec: 3,
            tv_usec: 0,
        };
        // SAFETY: tv — коректна структура потрібного розміру.
        let socket = Self { fd, seq: 1 };
        if unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                (&tv as *const libc::timeval).cast(),
                std::mem::size_of::<libc::timeval>() as u32,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    fn send(&mut self, ty: u16, flags: u16, payload: &[u8]) -> io::Result<u32> {
        self.seq += 1;
        let mut msg = Vec::with_capacity(16 + payload.len());
        msg.extend_from_slice(&((16 + payload.len()) as u32).to_ne_bytes());
        msg.extend_from_slice(&ty.to_ne_bytes());
        msg.extend_from_slice(&(flags | NLM_F_REQUEST).to_ne_bytes());
        msg.extend_from_slice(&self.seq.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(payload);
        // SAFETY: адреса netlink ядра (нулі), буфер коректний.
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        let n = unsafe {
            libc::sendto(
                self.fd,
                msg.as_ptr().cast(),
                msg.len(),
                0,
                (&addr as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(self.seq)
    }

    /// Читає відповіді на запит `seq` до DONE/ACK; повертає (тип, тіло) кожного повідомлення.
    fn collect(&mut self, seq: u32, dump: bool) -> io::Result<Vec<(u16, Vec<u8>)>> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // SAFETY: буфер коректний і достатнього розміру.
            let n = unsafe { libc::recv(self.fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut b = &buf[..n as usize];
            while b.len() >= 16 {
                let len = u32::from_ne_bytes(b[0..4].try_into().unwrap()) as usize;
                let ty = u16::from_ne_bytes(b[4..6].try_into().unwrap());
                let mseq = u32::from_ne_bytes(b[8..12].try_into().unwrap());
                if len < 16 || len > b.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "пошкоджене повідомлення netlink",
                    ));
                }
                let body = &b[16..len];
                b = &b[align4(len).min(b.len())..];
                if mseq != seq {
                    continue;
                }
                match ty {
                    NLMSG_DONE => return Ok(out),
                    NLMSG_ERROR => {
                        let code = i32::from_ne_bytes(body[0..4].try_into().unwrap());
                        if code == 0 {
                            return Ok(out);
                        }
                        return Err(io::Error::from_raw_os_error(-code));
                    }
                    _ => {
                        out.push((ty, body.to_vec()));
                        if !dump {
                            return Ok(out);
                        }
                    }
                }
            }
        }
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // SAFETY: дескриптор належить цьому об'єкту.
        unsafe { libc::close(self.fd) };
    }
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn attr(out: &mut Vec<u8>, ty: u16, data: &[u8]) {
    out.extend_from_slice(&((4 + data.len()) as u16).to_ne_bytes());
    out.extend_from_slice(&ty.to_ne_bytes());
    out.extend_from_slice(data);
    out.resize(align4(out.len()), 0);
}

/// Розбирає атрибути netlink: (тип без прапорців, дані).
fn attrs(mut b: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    while b.len() >= 4 {
        let len = u16::from_ne_bytes([b[0], b[1]]) as usize;
        let ty = u16::from_ne_bytes([b[2], b[3]]) & !NLA_F_NESTED & 0x7fff;
        if len < 4 || len > b.len() {
            break;
        }
        out.push((ty, &b[4..len]));
        b = &b[align4(len).min(b.len())..];
    }
    out
}

fn u32_of(d: &[u8]) -> Option<u32> {
    d.get(..4)
        .map(|v| u32::from_ne_bytes(v.try_into().unwrap()))
}

fn genl(cmd: u8, body: &[u8]) -> Vec<u8> {
    let mut p = vec![cmd, 1, 0, 0];
    p.extend_from_slice(body);
    p
}

fn nl80211_family(s: &mut Socket) -> io::Result<u16> {
    let mut body = Vec::new();
    attr(&mut body, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
    let seq = s.send(GENL_ID_CTRL, 0, &genl(CTRL_CMD_GETFAMILY, &body))?;
    for (_, msg) in s.collect(seq, false)? {
        for (ty, d) in attrs(
            msg.get(4..)
                .ok_or_else(|| io::Error::other("Обрізано заголовок nl80211"))?,
        ) {
            if ty == CTRL_ATTR_FAMILY_ID && d.len() >= 2 {
                return Ok(u16::from_ne_bytes([d[0], d[1]]));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "nl80211 недоступний",
    ))
}

/// Можливості одного Wi-Fi адаптера (phy).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Wiphy {
    pub index: u32,
    pub name: String,
    pub supports_ap: bool,
}

/// Усі Wi-Fi адаптери системи з підтримкою режимів (запит без привілеїв).
pub fn wiphys() -> io::Result<Vec<Wiphy>> {
    let mut s = Socket::open(NETLINK_GENERIC)?;
    let family = nl80211_family(&mut s)?;
    let mut body = Vec::new();
    attr(&mut body, NL80211_ATTR_SPLIT_WIPHY_DUMP, &[]);
    let seq = s.send(family, NLM_F_DUMP, &genl(NL80211_CMD_GET_WIPHY, &body))?;
    let mut out: Vec<Wiphy> = Vec::new();
    for (_, msg) in s.collect(seq, true)? {
        let list = attrs(
            msg.get(4..)
                .ok_or_else(|| io::Error::other("Обрізано заголовок nl80211"))?,
        );
        let Some(index) = list
            .iter()
            .find(|(t, _)| *t == NL80211_ATTR_WIPHY)
            .and_then(|(_, d)| u32_of(d))
        else {
            continue;
        };
        // Розділений dump: атрибути одного адаптера приходять кількома повідомленнями.
        let pos = out
            .iter()
            .position(|w| w.index == index)
            .unwrap_or_else(|| {
                out.push(Wiphy {
                    index,
                    ..Default::default()
                });
                out.len() - 1
            });
        for (ty, d) in list {
            match ty {
                NL80211_ATTR_WIPHY_NAME => {
                    out[pos].name = String::from_utf8_lossy(d).trim_end_matches('\0').to_owned();
                }
                NL80211_ATTR_SUPPORTED_IFTYPES
                    if attrs(d)
                        .iter()
                        .any(|(t, _)| u32::from(*t) == NL80211_IFTYPE_AP) =>
                {
                    out[pos].supports_ap = true;
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Для вимкненого інтерфейсу ядро повертає EINVAL під час читання carrier.
pub fn has_carrier(name: &str) -> io::Result<bool> {
    match std::fs::read_to_string(format!("/sys/class/net/{name}/carrier")) {
        Ok(value) => Ok(value.trim() == "1"),
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Індекс мережевого інтерфейсу (0 — немає такого).
pub fn ifindex(iface: &str) -> u32 {
    let Ok(name) = CString::new(iface) else {
        return 0;
    };
    // SAFETY: коректний C-рядок.
    unsafe { libc::if_nametoindex(name.as_ptr()) }
}

/// Режим Wi-Fi інтерфейсу (`NL80211_IFTYPE_*`) і його адаптер; `None` — не Wi-Fi.
pub fn interface_mode(iface: &str) -> io::Result<Option<(u32, u32)>> {
    let index = ifindex(iface);
    if index == 0 {
        return Err(io::Error::new(io::ErrorKind::NotFound, "інтерфейсу немає"));
    }
    let mut s = Socket::open(NETLINK_GENERIC)?;
    let family = nl80211_family(&mut s)?;
    let mut body = Vec::new();
    attr(&mut body, NL80211_ATTR_IFINDEX, &index.to_ne_bytes());
    let seq = s.send(family, 0, &genl(NL80211_CMD_GET_INTERFACE, &body))?;
    let msgs = match s.collect(seq, false) {
        Ok(m) => m,
        // Не Wi-Fi (veth, Ethernet): nl80211 відповідає ENODEV/EINVAL.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::ENODEV | libc::EINVAL | libc::EOPNOTSUPP)
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    for (_, msg) in msgs {
        let list = attrs(
            msg.get(4..)
                .ok_or_else(|| io::Error::other("Обрізано заголовок nl80211"))?,
        );
        let get = |t| {
            list.iter()
                .find(|(ty, _)| *ty == t)
                .and_then(|(_, d)| u32_of(d))
        };
        if let (Some(mode), Some(phy)) = (get(NL80211_ATTR_IFTYPE), get(NL80211_ATTR_WIPHY)) {
            return Ok(Some((mode, phy)));
        }
    }
    Ok(None)
}

fn ifaddr_payload(index: u32, ip: Ipv4Addr, prefix: u8) -> Vec<u8> {
    let mut p = vec![libc::AF_INET as u8, prefix, 0, 0];
    p.extend_from_slice(&index.to_ne_bytes());
    attr(&mut p, IFA_LOCAL, &ip.octets());
    attr(&mut p, IFA_ADDRESS, &ip.octets());
    let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
    let bcast = u32::from(ip) | !mask;
    attr(&mut p, IFA_BROADCAST, &Ipv4Addr::from(bcast).octets());
    p
}

/// Додає адресу інтерфейсу (потрібен CAP_NET_ADMIN). `AlreadyExists`, якщо вона вже є.
pub fn add_address(iface: &str, ip: Ipv4Addr, prefix: u8) -> io::Result<()> {
    let index = ifindex(iface);
    let mut s = Socket::open(NETLINK_ROUTE)?;
    let seq = s.send(
        RTM_NEWADDR,
        NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        &ifaddr_payload(index, ip, prefix),
    )?;
    s.collect(seq, false).map(|_| ())
}

/// Прибирає адресу інтерфейсу (потрібен CAP_NET_ADMIN).
pub fn del_address(iface: &str, ip: Ipv4Addr, prefix: u8) -> io::Result<()> {
    let index = ifindex(iface);
    let mut s = Socket::open(NETLINK_ROUTE)?;
    let seq = s.send(RTM_DELADDR, NLM_F_ACK, &ifaddr_payload(index, ip, prefix))?;
    s.collect(seq, false).map(|_| ())
}

/// Маршрути IPv4 з усіх таблиць, крім типового маршруту.
pub fn routes() -> io::Result<Vec<crate::addressing::Ipv4Net>> {
    let mut socket = Socket::open(NETLINK_ROUTE)?;
    let mut query = [0u8; 12];
    query[0] = libc::AF_INET as u8;
    let seq = socket.send(libc::RTM_GETROUTE, NLM_F_DUMP, &query)?;
    let mut result = Vec::new();
    for (kind, body) in socket.collect(seq, true)? {
        if kind != libc::RTM_NEWROUTE || body.len() < 12 || body[1] == 0 {
            continue;
        }
        for (id, data) in attrs(&body[12..]) {
            if id == libc::RTA_DST && data.len() == 4 {
                result.push(crate::addressing::Ipv4Net {
                    ip: Ipv4Addr::new(data[0], data[1], data[2], data[3]),
                    prefix: body[1],
                });
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_roundtrip_with_padding() {
        let mut b = Vec::new();
        attr(&mut b, 7, b"abc");
        attr(&mut b, NLA_F_NESTED | 9, &[1, 2, 3, 4]);
        assert_eq!(b.len() % 4, 0);
        let a = attrs(&b);
        assert_eq!(a, vec![(7, &b"abc"[..]), (9, &[1, 2, 3, 4][..])]);
        // Обрізаний атрибут не панікує.
        assert_eq!(attrs(&b[..6]).len(), 0);
    }

    #[test]
    fn broadcast_address() {
        let p = ifaddr_payload(1, Ipv4Addr::new(192, 168, 50, 1), 24);
        let a = attrs(&p[8..]);
        assert_eq!(a[2], (IFA_BROADCAST, &[192, 168, 50, 255][..]));
    }

    /// Справжній запит до ядра цієї машини (без привілеїв, нічого не змінює).
    #[test]
    #[ignore = "потрібен Wi-Fi адаптер"]
    fn real_wiphys() {
        println!("{:?}", wiphys().unwrap());
        for e in std::fs::read_dir("/sys/class/net").unwrap() {
            let n = e.unwrap().file_name().into_string().unwrap();
            println!("{n}: {:?}", interface_mode(&n));
        }
    }
}
