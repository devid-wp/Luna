//! Логіка DHCP-сервера без мережі: хто яку адресу отримує і що відповісти.
//! Час передається ззовні — так поведінку оренд можна перевірити тестами.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use super::message::{FLAG_BROADCAST, Message, MessageType, OP_REQUEST, opt};

/// Параметри адресації мережі заняття.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpConfig {
    /// Адреса комп'ютера вчителя (і ідентифікатор сервера DHCP).
    pub server_ip: Ipv4Addr,
    pub prefix: u8,
    pub pool_start: Ipv4Addr,
    pub pool_end: Ipv4Addr,
    pub lease: Duration,
    /// Скільки пристроїв можуть мати адресу одночасно.
    pub max_clients: usize,
}

impl DhcpConfig {
    /// Типова мережа `x.y.z.0/24`: учитель `.1`, учні `.10`–`.250`.
    pub fn for_subnet(server_ip: Ipv4Addr) -> Self {
        let [a, b, c, _] = server_ip.octets();
        Self {
            server_ip,
            prefix: 24,
            pool_start: Ipv4Addr::new(a, b, c, 10),
            pool_end: Ipv4Addr::new(a, b, c, 250),
            lease: Duration::from_secs(4 * 3600),
            max_clients: 200,
        }
    }

    pub fn netmask(&self) -> Ipv4Addr {
        Ipv4Addr::from(
            u32::MAX
                .checked_shl(32 - u32::from(self.prefix))
                .unwrap_or(0),
        )
    }

    fn in_pool(&self, ip: Ipv4Addr) -> bool {
        (u32::from(self.pool_start)..=u32::from(self.pool_end)).contains(&u32::from(ip))
            && ip != self.server_ip
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Запропоновано, ще не підтверджено (утримується недовго).
    Offered,
    Bound,
}

#[derive(Debug, Clone)]
struct Lease {
    ip: Ipv4Addr,
    state: State,
    expires: Instant,
    mac: [u8; 6],
}

/// Подія для журналу й інтерфейсу. MAC адреси не журналюються.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseEvent {
    Bound { ip: Ipv4Addr, mac: [u8; 6] },
    Released { ip: Ipv4Addr },
    PoolExhausted,
}

/// Скільки тримати запропоновану адресу, поки клієнт не підтвердить.
const OFFER_HOLD: Duration = Duration::from_secs(30);
/// Скільки не видавати адресу, від якої клієнт відмовився (DECLINE: адреса зайнята).
const DECLINE_HOLD: Duration = Duration::from_secs(600);

pub struct Leases {
    cfg: DhcpConfig,
    by_client: HashMap<Vec<u8>, Lease>,
    /// Остання адреса клієнта — щоб після перепідключення він отримав ту саму.
    remembered: HashMap<Vec<u8>, Ipv4Addr>,
    declined: HashMap<Ipv4Addr, Instant>,
}

impl Leases {
    pub fn new(cfg: DhcpConfig) -> Self {
        Self {
            cfg,
            by_client: HashMap::new(),
            remembered: HashMap::new(),
            declined: HashMap::new(),
        }
    }

    pub fn config(&self) -> &DhcpConfig {
        &self.cfg
    }

    /// Кількість дійсних (підтверджених) оренд.
    pub fn bound_count(&self, now: Instant) -> usize {
        self.by_client
            .values()
            .filter(|l| l.state == State::Bound && l.expires > now)
            .count()
    }

    pub(super) fn expire_bound(&mut self, now: Instant) -> Vec<Ipv4Addr> {
        let released = self
            .by_client
            .values()
            .filter(|l| l.state == State::Bound && l.expires <= now)
            .map(|l| l.ip)
            .collect();
        self.expire(now);
        released
    }

    fn expire(&mut self, now: Instant) {
        self.by_client.retain(|_, l| l.expires > now);
        self.declined.retain(|_, until| *until > now);
    }

    fn taken_by_other(&self, ip: Ipv4Addr, key: &[u8]) -> bool {
        self.declined.contains_key(&ip)
            || self
                .by_client
                .iter()
                .any(|(k, l)| l.ip == ip && k.as_slice() != key)
    }

    fn usable(&self, ip: Ipv4Addr, key: &[u8]) -> bool {
        self.cfg.in_pool(ip) && !self.taken_by_other(ip, key)
    }

    /// Адреса для клієнта: уже видана → запам'ятована → запитана → перша вільна.
    fn pick(&self, key: &[u8], requested: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
        if let Some(l) = self.by_client.get(key) {
            return Some(l.ip);
        }
        let active = self.by_client.len();
        if active >= self.cfg.max_clients {
            return None;
        }
        let prefer = self
            .remembered
            .get(key)
            .copied()
            .into_iter()
            .chain(requested);
        for ip in prefer {
            if self.usable(ip, key) {
                return Some(ip);
            }
        }
        (u32::from(self.cfg.pool_start)..=u32::from(self.cfg.pool_end))
            .map(Ipv4Addr::from)
            .find(|ip| self.usable(*ip, key))
    }

    /// Обробляє запит клієнта; `None` — не відповідати.
    pub fn handle(&mut self, req: &Message, now: Instant) -> (Option<Message>, Option<LeaseEvent>) {
        if req.op != OP_REQUEST || req.hlen != 6 {
            return (None, None);
        }
        self.expire(now);
        let key = req.client_key();
        match req.message_type() {
            Some(MessageType::Discover) => self.discover(req, key, now),
            Some(MessageType::Request) => self.request(req, key, now),
            Some(MessageType::Release) => {
                // RELEASE має сенс лише для нашої адреси.
                let ours = req
                    .ip_option(opt::SERVER_ID)
                    .is_none_or(|s| s == self.cfg.server_ip);
                match self.by_client.get(&key) {
                    Some(l) if ours && l.ip == req.ciaddr => {
                        let ip = l.ip;
                        self.by_client.remove(&key);
                        (None, Some(LeaseEvent::Released { ip }))
                    }
                    _ => (None, None),
                }
            }
            Some(MessageType::Decline) => {
                if let Some(ip) = req.ip_option(opt::REQUESTED_IP)
                    && self.by_client.get(&key).is_some_and(|l| l.ip == ip)
                {
                    self.by_client.remove(&key);
                    self.remembered.remove(&key);
                    self.declined.insert(ip, now + DECLINE_HOLD);
                    return (None, Some(LeaseEvent::Released { ip }));
                }
                (None, None)
            }
            Some(MessageType::Inform) => {
                let mut ack = self.reply(req, MessageType::Ack, None);
                ack.ciaddr = req.ciaddr;
                (Some(ack), None)
            }
            _ => (None, None),
        }
    }

    fn discover(
        &mut self,
        req: &Message,
        key: Vec<u8>,
        now: Instant,
    ) -> (Option<Message>, Option<LeaseEvent>) {
        let Some(ip) = self.pick(&key, req.ip_option(opt::REQUESTED_IP)) else {
            return (None, Some(LeaseEvent::PoolExhausted));
        };
        let lease = self.by_client.entry(key).or_insert(Lease {
            ip,
            state: State::Offered,
            expires: now + OFFER_HOLD,
            mac: req.mac(),
        });
        if lease.state == State::Offered {
            lease.expires = now + OFFER_HOLD;
        }
        (Some(self.reply(req, MessageType::Offer, Some(ip))), None)
    }

    fn request(
        &mut self,
        req: &Message,
        key: Vec<u8>,
        now: Instant,
    ) -> (Option<Message>, Option<LeaseEvent>) {
        let server_id = req.ip_option(opt::SERVER_ID);
        let wanted = if let Some(id) = server_id {
            // SELECTING: клієнт обрав сервер. Не нас — звільняємо пропозицію мовчки.
            if id != self.cfg.server_ip {
                if self
                    .by_client
                    .get(&key)
                    .is_some_and(|l| l.state == State::Offered)
                {
                    self.by_client.remove(&key);
                }
                return (None, None);
            }
            req.ip_option(opt::REQUESTED_IP)
        } else if !req.ciaddr.is_unspecified() {
            // RENEWING / REBINDING.
            Some(req.ciaddr)
        } else {
            // INIT-REBOOT: клієнт пам'ятає адресу з минулого підключення.
            req.ip_option(opt::REQUESTED_IP)
        };
        let Some(ip) = wanted else {
            return (Some(self.nak(req)), None);
        };
        let current = self.by_client.get(&key).map(|l| l.ip);
        let acceptable = current == Some(ip)
            || (current.is_none()
                && self.usable(ip, &key)
                && self.by_client.len() < self.cfg.max_clients);
        if !acceptable {
            // Чужа мережа (телефон прийшов з іншої Wi-Fi) або адреса зайнята.
            return (Some(self.nak(req)), None);
        }
        let was_bound = self
            .by_client
            .get(&key)
            .is_some_and(|l| l.state == State::Bound && l.expires > now);
        self.by_client.insert(
            key.clone(),
            Lease {
                ip,
                state: State::Bound,
                expires: now + self.cfg.lease,
                mac: req.mac(),
            },
        );
        self.remembered.insert(key, ip);
        let mut ack = self.reply(req, MessageType::Ack, Some(ip));
        ack.ciaddr = req.ciaddr;
        let event = (!was_bound).then(|| LeaseEvent::Bound { ip, mac: req.mac() });
        (Some(ack), event)
    }

    fn nak(&self, req: &Message) -> Message {
        let mut m = Message::reply_to(req, MessageType::Nak);
        m.options
            .push((opt::SERVER_ID, self.cfg.server_ip.octets().to_vec()));
        // NAK завжди широкомовний: у клієнта немає дійсної адреси.
        m.flags |= FLAG_BROADCAST;
        m
    }

    fn reply(&self, req: &Message, kind: MessageType, ip: Option<Ipv4Addr>) -> Message {
        let mut m = Message::reply_to(req, kind);
        if let Some(ip) = ip {
            m.yiaddr = ip;
        }
        m.siaddr = Ipv4Addr::UNSPECIFIED;
        m.options
            .push((opt::SERVER_ID, self.cfg.server_ip.octets().to_vec()));
        m.options
            .push((opt::SUBNET_MASK, self.cfg.netmask().octets().to_vec()));
        if ip.is_some() {
            let secs = u32::try_from(self.cfg.lease.as_secs()).unwrap_or(u32::MAX);
            m.options
                .push((opt::LEASE_TIME, secs.to_be_bytes().to_vec()));
            m.options
                .push((opt::RENEWAL_T1, (secs / 2).to_be_bytes().to_vec()));
            m.options
                .push((opt::REBINDING_T2, (secs / 8 * 7).to_be_bytes().to_vec()));
        }
        // Маршрутизатора й DNS навмисно немає: мережа заняття без інтернету й без NAT,
        // а сторінка заняття відкривається за IP-адресою з QR-коду.
        m
    }

    /// Підтверджені оренди (для діагностики): адреса й MAC.
    pub fn bound(&self, now: Instant) -> Vec<(Ipv4Addr, [u8; 6])> {
        let mut v: Vec<_> = self
            .by_client
            .values()
            .filter(|l| l.state == State::Bound && l.expires > now)
            .map(|l| (l.ip, l.mac))
            .collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::super::message::request;
    use super::*;

    const SERVER: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 1);

    fn leases() -> Leases {
        Leases::new(DhcpConfig::for_subnet(SERVER))
    }

    fn mac(n: u8) -> [u8; 6] {
        [0x02, 0, 0, 0, 0, n]
    }

    /// Повний обмін DISCOVER → OFFER → REQUEST → ACK; повертає видану адресу.
    fn join(l: &mut Leases, m: [u8; 6], now: Instant) -> Ipv4Addr {
        let (offer, _) = l.handle(&request(MessageType::Discover, m, 1), now);
        let offer = offer.expect("OFFER");
        assert_eq!(offer.message_type(), Some(MessageType::Offer));
        let mut req = request(MessageType::Request, m, 2);
        req.options.push((opt::SERVER_ID, SERVER.octets().to_vec()));
        req.options
            .push((opt::REQUESTED_IP, offer.yiaddr.octets().to_vec()));
        let (ack, ev) = l.handle(&req, now);
        let ack = ack.expect("ACK");
        assert_eq!(ack.message_type(), Some(MessageType::Ack));
        assert_eq!(ack.yiaddr, offer.yiaddr);
        assert_eq!(
            ev,
            Some(LeaseEvent::Bound {
                ip: ack.yiaddr,
                mac: m
            })
        );
        ack.yiaddr
    }

    #[test]
    fn expired_leases_notify_once() {
        let mut leases = leases();
        let now = Instant::now();
        let ip = join(&mut leases, mac(1), now);
        let later = now + leases.config().lease;
        assert_eq!(leases.expire_bound(later), vec![ip]);
        assert!(leases.expire_bound(later).is_empty());
    }

    #[test]
    fn foreign_release_does_not_end_lease() {
        let mut leases = leases();
        let now = Instant::now();
        let ip = join(&mut leases, mac(1), now);
        let mut release = request(MessageType::Release, mac(2), 1);
        release.ciaddr = ip;
        assert_eq!(leases.handle(&release, now), (None, None));
        assert_eq!(leases.bound_count(now), 1);
    }

    #[test]
    fn discover_offer_request_ack() {
        let mut l = leases();
        let now = Instant::now();
        let (offer, _) = l.handle(&request(MessageType::Discover, mac(1), 7), now);
        let offer = offer.unwrap();
        assert_eq!(offer.xid, 7);
        assert_eq!(offer.yiaddr, Ipv4Addr::new(192, 168, 50, 10));
        assert_eq!(offer.ip_option(opt::SERVER_ID), Some(SERVER));
        assert_eq!(
            offer.ip_option(opt::SUBNET_MASK),
            Some(Ipv4Addr::new(255, 255, 255, 0))
        );
        assert!(offer.option(opt::LEASE_TIME).is_some());
        assert_eq!(l.bound_count(now), 0, "пропозиція — ще не оренда");
        assert_eq!(join(&mut l, mac(1), now), offer.yiaddr);
        assert_eq!(l.bound_count(now), 1);
    }

    #[test]
    fn repeated_requests_keep_the_same_address() {
        let mut l = leases();
        let now = Instant::now();
        let ip = join(&mut l, mac(1), now);
        // Повторний DISCOVER (телефон не почув ACK) — та сама адреса.
        let (offer, _) = l.handle(&request(MessageType::Discover, mac(1), 9), now);
        assert_eq!(offer.unwrap().yiaddr, ip);
        // Подовження (RENEWING): ciaddr заповнено.
        let mut renew = request(MessageType::Request, mac(1), 10);
        renew.ciaddr = ip;
        let (ack, ev) = l.handle(&renew, now + Duration::from_secs(3600));
        assert_eq!(ack.unwrap().message_type(), Some(MessageType::Ack));
        assert_eq!(ev, None, "подовження не є новим підключенням");
        // Після відключення й повернення (INIT-REBOOT) — та сама адреса.
        let mut reboot = request(MessageType::Request, mac(1), 11);
        reboot
            .options
            .push((opt::REQUESTED_IP, ip.octets().to_vec()));
        let (ack, _) = l.handle(&reboot, now + Duration::from_secs(3700));
        assert_eq!(ack.unwrap().yiaddr, ip);
    }

    #[test]
    fn several_clients_get_distinct_addresses_and_limit_is_enforced() {
        let mut cfg = DhcpConfig::for_subnet(SERVER);
        cfg.max_clients = 3;
        let mut l = Leases::new(cfg);
        let now = Instant::now();
        let ips: Vec<_> = (1..=3).map(|n| join(&mut l, mac(n), now)).collect();
        assert_eq!(ips.len(), 3);
        assert!(ips[0] != ips[1] && ips[1] != ips[2] && ips[0] != ips[2]);
        let (offer, ev) = l.handle(&request(MessageType::Discover, mac(4), 1), now);
        assert!(offer.is_none(), "понад ліміт адрес не видаємо");
        assert_eq!(ev, Some(LeaseEvent::PoolExhausted));
    }

    #[test]
    fn release_frees_address_and_expired_lease_is_reused() {
        let mut cfg = DhcpConfig::for_subnet(SERVER);
        cfg.max_clients = 1;
        let lease = cfg.lease;
        let mut l = Leases::new(cfg);
        let now = Instant::now();
        let ip = join(&mut l, mac(1), now);
        let mut rel = request(MessageType::Release, mac(1), 3);
        rel.ciaddr = ip;
        let (reply, ev) = l.handle(&rel, now);
        assert!(reply.is_none());
        assert_eq!(ev, Some(LeaseEvent::Released { ip }));
        assert_eq!(l.bound_count(now), 0);
        // Інший телефон отримує місце; після закінчення оренди — ще інший.
        join(&mut l, mac(2), now);
        let later = now + lease + Duration::from_secs(1);
        assert_eq!(l.bound_count(later), 0);
        join(&mut l, mac(3), later);
    }

    #[test]
    fn foreign_or_taken_address_gets_nak() {
        let mut l = leases();
        let now = Instant::now();
        let ip = join(&mut l, mac(1), now);
        // Телефон пам'ятає адресу з домашньої мережі.
        let mut reboot = request(MessageType::Request, mac(2), 5);
        reboot
            .options
            .push((opt::REQUESTED_IP, vec![192, 168, 1, 77]));
        let (nak, _) = l.handle(&reboot, now);
        let nak = nak.unwrap();
        assert_eq!(nak.message_type(), Some(MessageType::Nak));
        assert_eq!(nak.flags & FLAG_BROADCAST, FLAG_BROADCAST);
        // Чужа зайнята адреса.
        let mut steal = request(MessageType::Request, mac(2), 6);
        steal
            .options
            .push((opt::REQUESTED_IP, ip.octets().to_vec()));
        assert_eq!(
            l.handle(&steal, now).0.unwrap().message_type(),
            Some(MessageType::Nak)
        );
        // Адреса сервера ніколи не видається.
        let mut srv = request(MessageType::Request, mac(3), 7);
        srv.options
            .push((opt::REQUESTED_IP, SERVER.octets().to_vec()));
        assert_eq!(
            l.handle(&srv, now).0.unwrap().message_type(),
            Some(MessageType::Nak)
        );
    }

    #[test]
    fn request_for_another_server_drops_our_offer_silently() {
        let mut l = leases();
        let now = Instant::now();
        l.handle(&request(MessageType::Discover, mac(1), 1), now);
        let mut req = request(MessageType::Request, mac(1), 2);
        req.options.push((opt::SERVER_ID, vec![192, 168, 50, 2]));
        req.options
            .push((opt::REQUESTED_IP, vec![192, 168, 50, 10]));
        assert_eq!(l.handle(&req, now), (None, None));
        // Адреса знову вільна для інших.
        let (offer, _) = l.handle(&request(MessageType::Discover, mac(2), 3), now);
        assert_eq!(offer.unwrap().yiaddr, Ipv4Addr::new(192, 168, 50, 10));
    }

    #[test]
    fn declined_address_is_not_offered_again() {
        let mut l = leases();
        let now = Instant::now();
        let ip = join(&mut l, mac(1), now);
        let mut dec = request(MessageType::Decline, mac(1), 4);
        dec.options.push((opt::REQUESTED_IP, ip.octets().to_vec()));
        l.handle(&dec, now);
        let (offer, _) = l.handle(&request(MessageType::Discover, mac(1), 5), now);
        assert_ne!(offer.unwrap().yiaddr, ip);
    }

    #[test]
    fn server_replies_are_ignored() {
        let mut l = leases();
        let mut m = request(MessageType::Discover, mac(1), 1);
        m.op = super::super::message::OP_REPLY;
        assert_eq!(l.handle(&m, Instant::now()), (None, None));
    }
}
