//! Формат повідомлень DHCP (RFC 2131, опції — RFC 2132): розбір і складання.

use std::net::Ipv4Addr;

pub const SERVER_PORT: u16 = 67;
pub const CLIENT_PORT: u16 = 68;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
/// Фіксована частина BOOTP до «магічного числа».
const FIXED: usize = 236;
/// Мінімальна довжина відповіді (деякі старі клієнти відкидають коротші за BOOTP).
const MIN_REPLY: usize = 300;

pub const OP_REQUEST: u8 = 1;
pub const OP_REPLY: u8 = 2;
/// Прапорець «відповідай широкомовно».
pub const FLAG_BROADCAST: u16 = 0x8000;

pub mod opt {
    pub const PAD: u8 = 0;
    pub const SUBNET_MASK: u8 = 1;
    pub const REQUESTED_IP: u8 = 50;
    pub const LEASE_TIME: u8 = 51;
    pub const MESSAGE_TYPE: u8 = 53;
    pub const SERVER_ID: u8 = 54;
    pub const RENEWAL_T1: u8 = 58;
    pub const REBINDING_T2: u8 = 59;
    pub const CLIENT_ID: u8 = 61;
    pub const END: u8 = 255;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    Discover = 1,
    Offer = 2,
    Request = 3,
    Decline = 4,
    Ack = 5,
    Nak = 6,
    Release = 7,
    Inform = 8,
}

impl MessageType {
    fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::Discover,
            2 => Self::Offer,
            3 => Self::Request,
            4 => Self::Decline,
            5 => Self::Ack,
            6 => Self::Nak,
            7 => Self::Release,
            8 => Self::Inform,
            _ => return None,
        })
    }
}

/// Повідомлення DHCP. Опції зберігаються в порядку появи (`код`, `значення`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub op: u8,
    pub xid: u32,
    pub secs: u16,
    pub flags: u16,
    pub ciaddr: Ipv4Addr,
    pub yiaddr: Ipv4Addr,
    pub siaddr: Ipv4Addr,
    pub giaddr: Ipv4Addr,
    /// Апаратна адреса клієнта (для Ethernet/Wi-Fi — перші 6 байтів).
    pub chaddr: [u8; 16],
    pub hlen: u8,
    pub options: Vec<(u8, Vec<u8>)>,
}

fn ip_at(b: &[u8], at: usize) -> Ipv4Addr {
    Ipv4Addr::new(b[at], b[at + 1], b[at + 2], b[at + 3])
}

impl Message {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < FIXED + 4 || b[FIXED..FIXED + 4] != MAGIC {
            return None;
        }
        // htype 1 (Ethernet) — єдиний тип, який бачать Wi-Fi та Ethernet.
        if b[1] != 1 || b[2] > 16 {
            return None;
        }
        let mut chaddr = [0u8; 16];
        chaddr.copy_from_slice(&b[28..44]);
        let mut options = Vec::new();
        let mut i = FIXED + 4;
        while i < b.len() {
            match b[i] {
                opt::PAD => i += 1,
                opt::END => break,
                code => {
                    let len = *b.get(i + 1)? as usize;
                    let value = b.get(i + 2..i + 2 + len)?;
                    options.push((code, value.to_vec()));
                    i += 2 + len;
                }
            }
        }
        Some(Self {
            op: b[0],
            hlen: b[2],
            xid: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            secs: u16::from_be_bytes([b[8], b[9]]),
            flags: u16::from_be_bytes([b[10], b[11]]),
            ciaddr: ip_at(b, 12),
            yiaddr: ip_at(b, 16),
            siaddr: ip_at(b, 20),
            giaddr: ip_at(b, 24),
            chaddr,
            options,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![0u8; FIXED];
        b[0] = self.op;
        b[1] = 1;
        b[2] = self.hlen;
        b[4..8].copy_from_slice(&self.xid.to_be_bytes());
        b[8..10].copy_from_slice(&self.secs.to_be_bytes());
        b[10..12].copy_from_slice(&self.flags.to_be_bytes());
        b[12..16].copy_from_slice(&self.ciaddr.octets());
        b[16..20].copy_from_slice(&self.yiaddr.octets());
        b[20..24].copy_from_slice(&self.siaddr.octets());
        b[24..28].copy_from_slice(&self.giaddr.octets());
        b[28..44].copy_from_slice(&self.chaddr);
        b.extend_from_slice(&MAGIC);
        for (code, value) in &self.options {
            b.push(*code);
            b.push(value.len() as u8);
            b.extend_from_slice(value);
        }
        b.push(opt::END);
        if b.len() < MIN_REPLY {
            b.resize(MIN_REPLY, 0);
        }
        b
    }

    pub fn option(&self, code: u8) -> Option<&[u8]> {
        self.options
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, v)| v.as_slice())
    }

    pub fn message_type(&self) -> Option<MessageType> {
        self.option(opt::MESSAGE_TYPE)
            .filter(|v| v.len() == 1)
            .and_then(|v| MessageType::from_u8(v[0]))
    }

    pub fn ip_option(&self, code: u8) -> Option<Ipv4Addr> {
        self.option(code)
            .filter(|v| v.len() == 4)
            .map(|v| Ipv4Addr::new(v[0], v[1], v[2], v[3]))
    }

    /// Апаратна адреса (MAC) клієнта.
    pub fn mac(&self) -> [u8; 6] {
        let mut m = [0u8; 6];
        m.copy_from_slice(&self.chaddr[..6]);
        m
    }

    /// Ключ клієнта: опція 61 (Client Identifier), якщо є, інакше MAC.
    pub fn client_key(&self) -> Vec<u8> {
        match self.option(opt::CLIENT_ID) {
            Some(id) if !id.is_empty() => id.to_vec(),
            _ => {
                let mut k = vec![1];
                k.extend_from_slice(&self.mac());
                k
            }
        }
    }

    /// Порожня відповідь сервера на запит `req`.
    pub fn reply_to(req: &Message, kind: MessageType) -> Self {
        Self {
            op: OP_REPLY,
            xid: req.xid,
            secs: 0,
            flags: req.flags,
            ciaddr: Ipv4Addr::UNSPECIFIED,
            yiaddr: Ipv4Addr::UNSPECIFIED,
            siaddr: Ipv4Addr::UNSPECIFIED,
            giaddr: req.giaddr,
            chaddr: req.chaddr,
            hlen: req.hlen,
            options: vec![(opt::MESSAGE_TYPE, vec![kind as u8])],
        }
    }
}

#[cfg(test)]
pub(crate) fn request(kind: MessageType, mac: [u8; 6], xid: u32) -> Message {
    let mut chaddr = [0u8; 16];
    chaddr[..6].copy_from_slice(&mac);
    Message {
        op: OP_REQUEST,
        xid,
        secs: 0,
        flags: 0,
        ciaddr: Ipv4Addr::UNSPECIFIED,
        yiaddr: Ipv4Addr::UNSPECIFIED,
        siaddr: Ipv4Addr::UNSPECIFIED,
        giaddr: Ipv4Addr::UNSPECIFIED,
        chaddr,
        hlen: 6,
        options: vec![(opt::MESSAGE_TYPE, vec![kind as u8])],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_options() {
        let mut m = request(MessageType::Discover, [2, 0, 0, 0, 0, 7], 0xdead_beef);
        m.options.push((opt::REQUESTED_IP, vec![192, 168, 50, 9]));
        let bytes = m.to_bytes();
        assert!(bytes.len() >= MIN_REPLY);
        let back = Message::parse(&bytes).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.message_type(), Some(MessageType::Discover));
        assert_eq!(
            back.ip_option(opt::REQUESTED_IP),
            Some(Ipv4Addr::new(192, 168, 50, 9))
        );
        assert_eq!(back.mac(), [2, 0, 0, 0, 0, 7]);
    }

    #[test]
    fn garbage_is_rejected_not_panicking() {
        assert!(Message::parse(&[]).is_none());
        assert!(Message::parse(&[0u8; 239]).is_none());
        let mut b = request(MessageType::Discover, [1; 6], 1).to_bytes();
        // Опція, що виходить за межі пакета.
        let end = b.iter().rposition(|&x| x == opt::END).unwrap();
        b.truncate(end);
        b.extend_from_slice(&[opt::REQUESTED_IP, 200, 1]);
        assert!(Message::parse(&b).is_none());
        // Не Ethernet.
        let mut b = request(MessageType::Discover, [1; 6], 1).to_bytes();
        b[1] = 6;
        assert!(Message::parse(&b).is_none());
    }

    #[test]
    fn client_id_preferred_over_mac() {
        let mut m = request(MessageType::Discover, [9; 6], 1);
        assert_eq!(m.client_key(), vec![1, 9, 9, 9, 9, 9, 9]);
        m.options.push((opt::CLIENT_ID, vec![0xff, 1, 2]));
        assert_eq!(m.client_key(), vec![0xff, 1, 2]);
    }
}
