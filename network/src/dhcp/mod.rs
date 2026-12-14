//! Власний DHCP-сервер Luna: видає адреси телефонам у мережі заняття.
//!
//! * [`message`] — формат пакетів;
//! * [`leases`] — логіка оренд (без мережі, повністю покрита тестами);
//! * [`DhcpServer`] — UDP-сервер на порту 67, прив'язаний до одного інтерфейсу.
//!
//! Порт 67 привілейований: на Linux сервер працює в окремому малому процесі
//! `luna-net-helper` (див. `bin/luna-net-helper.rs`), а не в усьому застосунку.

pub mod leases;
pub mod message;

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Instant;

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

pub use leases::{DhcpConfig, LeaseEvent, Leases};
use message::{CLIENT_PORT, Message, MessageType, SERVER_PORT};

/// Працюючий DHCP-сервер. Зупиняється [`DhcpServer::stop`] або в `Drop`
/// (сокет закривається разом із задачею).
pub struct DhcpServer {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

/// Сокет сервера: `0.0.0.0:port`, лише на інтерфейсі `iface`, із широкомовленням.
fn server_socket(iface: Option<&str>, port: u16) -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Не дозволяємо другому серверу DHCP зайняти той самий інтерфейс і порт.
    s.set_broadcast(true)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Some(iface) = iface {
        s.bind_device(Some(iface.as_bytes()))?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = iface;
    s.bind(&SocketAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).into())?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

/// Куди надіслати відповідь (RFC 2131, 4.1).
fn destination(req: &Message, reply: &Message, client_port: u16) -> SocketAddr {
    if !req.giaddr.is_unspecified() {
        return SocketAddrV4::new(req.giaddr, SERVER_PORT).into();
    }
    let nak = reply.message_type() == Some(MessageType::Nak);
    if !req.ciaddr.is_unspecified() && !nak {
        return SocketAddrV4::new(req.ciaddr, client_port).into();
    }
    // Клієнт ще без адреси: широкомовно (ARP-запис для yiaddr без root не створити,
    // а широкомовну відповідь RFC дозволяє і всі клієнти її приймають).
    SocketAddrV4::new(Ipv4Addr::BROADCAST, client_port).into()
}

impl DhcpServer {
    /// Запускає сервер на інтерфейсі `iface` (Linux: `SO_BINDTODEVICE`).
    pub async fn start(
        iface: &str,
        cfg: DhcpConfig,
        events: mpsc::UnboundedSender<LeaseEvent>,
    ) -> io::Result<Self> {
        Self::start_on(Some(iface), SERVER_PORT, CLIENT_PORT, cfg, events)
    }

    /// Те саме з довільними портами — для тестів без привілеїв.
    pub fn start_on(
        iface: Option<&str>,
        port: u16,
        client_port: u16,
        cfg: DhcpConfig,
        events: mpsc::UnboundedSender<LeaseEvent>,
    ) -> io::Result<Self> {
        let socket = server_socket(iface, port)?;
        let (stop_tx, mut stop_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut leases = Leases::new(cfg);
            let mut buf = vec![0u8; 1500];
            let mut expiry = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                let (n, _from) = tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = expiry.tick()=> {
                        for ip in leases.expire_bound(Instant::now()){
                            if events.send(LeaseEvent::Released{ip}).is_err(){return;}
                        }
                        continue;
                    },
                    r = socket.recv_from(&mut buf) => match r {
                        Ok(r) => r,
                        Err(error) => {
                            tracing::warn!(%error, "DHCP: помилка приймання");
                            continue;
                        }
                    },
                };
                let Some(req) = Message::parse(&buf[..n]) else {
                    continue;
                };
                let now = Instant::now();
                for ip in leases.expire_bound(now) {
                    if events.send(LeaseEvent::Released { ip }).is_err() {
                        return;
                    }
                }
                let (reply, event) = leases.handle(&req, now);
                if let Some(reply) = reply {
                    let to = destination(&req, &reply, client_port);
                    if let Err(error) = socket.send_to(&reply.to_bytes(), to).await {
                        tracing::warn!(%error, %to, "DHCP: відповідь не надіслано");
                        continue;
                    }
                }
                if let Some(event) = event {
                    match &event {
                        LeaseEvent::Bound { ip, .. } => {
                            tracing::info!(%ip, "DHCP: надіслано ACK")
                        }
                        LeaseEvent::Released { ip } => {
                            tracing::info!(%ip, "DHCP: адресу звільнено")
                        }
                        LeaseEvent::PoolExhausted => tracing::warn!("DHCP: вільних адрес немає"),
                    }
                    let _ = events.send(event);
                }
            }
            tracing::debug!("DHCP-сервер зупинено");
        });
        Ok(Self {
            stop: Some(stop_tx),
            task: Some(task),
        })
    }

    /// Зупиняє сервер і чекає, поки сокет закриється.
    pub async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for DhcpServer {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::message::{opt, request};
    use super::*;

    /// Сервер і «клієнт» на loopback з непривілейованими портами: перевіряє
    /// справжній обмін через сокети (відповідь іде широкомовно, тож клієнт
    /// слухає `0.0.0.0` з SO_BROADCAST).
    #[tokio::test]
    async fn exchange_over_udp_and_clean_stop() {
        let client = server_socket(None, 0).unwrap();
        let client_port = client.local_addr().unwrap().port();
        let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_port = probe.local_addr().unwrap().port();
        drop(probe);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cfg = DhcpConfig::for_subnet(Ipv4Addr::new(192, 168, 50, 1));
        let server = DhcpServer::start_on(None, server_port, client_port, cfg, tx).unwrap();

        assert_eq!(
            server_socket(None, server_port).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, server_port);
        let mac = [2, 0, 0, 0, 0, 1];
        client
            .send_to(&request(MessageType::Discover, mac, 42).to_bytes(), to)
            .await
            .unwrap();
        let mut buf = [0u8; 1500];
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client.recv_from(&mut buf),
        )
        .await
        .expect("OFFER не надійшов")
        .unwrap();
        let offer = Message::parse(&buf[..n]).unwrap();
        assert_eq!(offer.message_type(), Some(MessageType::Offer));
        assert_eq!(offer.xid, 42);

        let mut req = request(MessageType::Request, mac, 43);
        req.options.push((opt::SERVER_ID, vec![192, 168, 50, 1]));
        req.options
            .push((opt::REQUESTED_IP, offer.yiaddr.octets().to_vec()));
        client.send_to(&req.to_bytes(), to).await.unwrap();
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            client.recv_from(&mut buf),
        )
        .await
        .expect("ACK не надійшов")
        .unwrap();
        assert_eq!(
            Message::parse(&buf[..n]).unwrap().message_type(),
            Some(MessageType::Ack)
        );
        assert_eq!(
            rx.recv().await,
            Some(LeaseEvent::Bound {
                ip: offer.yiaddr,
                mac
            })
        );

        server.stop().await;
        // Порт звільнено: його можна зайняти знову.
        std::net::UdpSocket::bind(("0.0.0.0", server_port)).expect("сокет сервера не закрито");
    }
}
