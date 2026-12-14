//! Знімок активних адрес Windows через IP Helper.
use crate::{Interface, addressing::Ipv4Net};
use std::{io, net::Ipv4Addr, ptr};
use windows_sys::Win32::{
    Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR},
    NetworkManagement::{
        IpHelper::{GetAdaptersAddresses, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH},
        Ndis::IfOperStatusUp,
    },
    Networking::WinSock::{AF_INET, IpDadStatePreferred, SOCKADDR_IN},
};

pub fn interfaces() -> io::Result<Vec<Interface>> {
    let mut size = 15360u32;
    for _ in 0..3 {
        let mut buffer = vec![
            IP_ADAPTER_ADDRESSES_LH::default();
            (size as usize).div_ceil(size_of::<IP_ADAPTER_ADDRESSES_LH>())
        ];
        let mut cursor = buffer.as_mut_ptr();
        // SAFETY: вирівняний буфер містить щонайменше size байтів і живе до кінця обходу.
        let code =
            unsafe { GetAdaptersAddresses(AF_INET.into(), 0, ptr::null(), cursor, &mut size) };
        if code == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if code != NO_ERROR {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let mut list = Vec::new();
        // SAFETY: після успішного виклику списки й імена належать незмінному буферу.
        unsafe {
            while let Some(adapter) = cursor.as_ref() {
                cursor = adapter.Next;
                if adapter.OperStatus != IfOperStatusUp || adapter.FriendlyName.is_null() {
                    continue;
                }
                let name = windows::core::PCWSTR(adapter.FriendlyName)
                    .to_string()
                    .map_err(io::Error::other)?;
                let mut addr = adapter.FirstUnicastAddress;
                while let Some(unicast) = addr.as_ref() {
                    addr = unicast.Next;
                    if unicast.DadState != IpDadStatePreferred
                        || unicast.Address.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32
                    {
                        continue;
                    }
                    if let Some(sock) = unicast.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref()
                        && sock.sin_family == AF_INET
                    {
                        let ip = Ipv4Addr::from(sock.sin_addr.S_un.S_addr.to_ne_bytes());
                        list.push(Interface {
                            name: name.clone(),
                            wifi: adapter.IfType == IF_TYPE_IEEE80211,
                            network: Ipv4Net {
                                ip,
                                prefix: unicast.OnLinkPrefixLength,
                            },
                        });
                    }
                }
            }
        }
        return Ok(list);
    }
    Err(io::Error::other("Список адаптерів Windows змінюється"))
}
