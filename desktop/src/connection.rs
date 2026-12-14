//! Перевірка вибраної мережі, адреси й готовності HTTP перед показом QR.
//!
//! Єдине джерело адреси заняття — [`NetworkSessionConfig`]: з нього беруться
//! адреса listener'а HTTP/WebSocket (сервер слухає лише її), URL і QR, а також
//! фільтр ICE медіа (`MediaHub::set_lan`). Окремого визначення IP у сервері чи
//! медіа немає.
use luna_core::Session;
use luna_network::{DhcpService, Interface, NetworkDiagnostics, NetworkDiscovery, NetworkInfo};
use luna_server::{ServerError, ServerHandle};
use std::net::{Ipv4Addr, SocketAddr};

#[derive(Clone)]
pub struct Connection {
    pub ap: Option<NetworkInfo>,
    pub selected: Option<String>,
    pub dhcp: DhcpService,
}

/// Адреса заняття: один перевірений інтерфейс і його IPv4, порт listener'а.
/// Сторінка, ресурси й WebSocket працюють на одному listener'і саме цієї адреси.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkSessionConfig {
    pub interface: Interface,
    pub port: u16,
}

impl NetworkSessionConfig {
    pub fn ip(&self) -> Ipv4Addr {
        self.interface.network.ip
    }
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::from((self.ip(), self.port))
    }
}

pub struct Verified {
    pub config: NetworkSessionConfig,
    pub diagnostics: NetworkDiagnostics,
}

impl Verified {
    pub fn addr(&self) -> SocketAddr {
        self.config.addr()
    }

    pub fn status(&self) -> String {
        let d = &self.diagnostics;
        let platform = match d.platform {
            "linux" => "Linux",
            "macos" => "macOS",
            "windows" => "Windows",
            other => other,
        };
        let service = match d.dhcp {
            DhcpService::Luna => "Точка доступу працює · DHCP Luna",
            DhcpService::System => "Точка доступу працює · DHCP системи",
            DhcpService::ExistingLan => "Наявна мережа · DHCP мережі або статична адреса",
        };
        format!(
            "{platform} · {} · {}\n{service}\nHTTP 200 · TCP {} · локальну перевірку пройдено",
            d.interface, d.ip, self.config.port
        )
    }
}

impl Connection {
    fn candidates(&self) -> Result<Vec<Interface>, ServerError> {
        NetworkDiscovery::candidates(self.ap.as_ref(), self.selected.as_deref()).map_err(|error| {
            tracing::warn!(%error,"Немає придатної адреси");
            ServerError::NoAddress
        })
    }

    /// Чи адреса заняття досі дозволена (той самий інтерфейс і IPv4) і сторінка
    /// відповідає саме на ній.
    pub async fn verify(&self, config: &NetworkSessionConfig) -> Result<Verified, ServerError> {
        if !self.candidates()?.contains(&config.interface) {
            return Err(ServerError::NoAddress);
        }
        luna_server::check_page(config.addr()).await?;
        // Адреса могла зникнути під час перевірки.
        if !self.candidates()?.contains(&config.interface) {
            return Err(ServerError::NoAddress);
        }
        Ok(Verified {
            config: config.clone(),
            diagnostics: NetworkDiagnostics::new(&config.interface, self.dhcp),
        })
    }

    /// Запускає listener на першій дозволеній адресі, де сторінка справді відповідає.
    pub async fn start(
        &self,
        session: Session,
        port: u16,
    ) -> Result<(ServerHandle, Verified), ServerError> {
        let interfaces = self.candidates()?;
        tracing::info!(?interfaces, "IPv4 перевірено перед запуском TCP");
        let mut last = ServerError::NoAddress;
        for interface in interfaces {
            let server = match luna_server::start(session.clone(), interface.network.ip, port).await
            {
                Ok(server) => server,
                Err(error) => {
                    tracing::warn!(?error, interface = %interface.name, "Listener не запущено");
                    last = error;
                    continue;
                }
            };
            let config = NetworkSessionConfig {
                interface,
                port: server.addr().port(),
            };
            match self.verify(&config).await {
                Ok(verified) => return Ok((server, verified)),
                Err(error) => {
                    tracing::warn!(?error, addr = %config.addr(), "Сторінка недоступна через інтерфейс");
                    server.stop_transport().await;
                    last = error;
                }
            }
        }
        Err(last)
    }
}

/// Адреса сторінки без секретів — для журналів і діагностики.
pub fn page_address(addr: SocketAddr) -> String {
    format!("http://{addr}")
}

/// Посилання учня (QR) з токеном заняття у фрагменті `#k=…`: фрагмент браузер не
/// надсилає в HTTP-запитах, тож токен не потрапляє в журнали запитів сторінки.
/// Не журналюйте результат. `None` — заняття вже завершено.
pub fn student_url(addr: SocketAddr, session: &Session) -> Option<String> {
    let token = session.access_token()?;
    Some(format!("{}/#k={}", page_address(addr), token.expose()))
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
#[ignore = "потрібен активний LAN-інтерфейс"]
async fn checked_start_requires_exact_interface_and_ip() {
    let interface = NetworkDiscovery::candidates(None, None).unwrap().remove(0);
    let ip = interface.network.ip;
    let mut connection = Connection {
        ap: Some(NetworkInfo {
            ssid: "Luna".into(),
            interface: "відсутній".into(),
            address: ip,
        }),
        selected: None,
        dhcp: DhcpService::Luna,
    };
    let session = Session::new();
    assert!(matches!(
        connection.start(session.clone(), 0).await,
        Err(ServerError::NoAddress)
    ));
    connection.ap.as_mut().unwrap().interface = interface.name;
    let (server, verified) = connection.start(session.clone(), 0).await.unwrap();
    let port = server.addr().port();
    assert_eq!(server.addr(), verified.addr());
    assert_eq!(page_address(verified.addr()), format!("http://{ip}:{port}"));
    let url = student_url(verified.addr(), &session).unwrap();
    assert!(url.starts_with(&format!("http://{ip}:{port}/#k=")));
    server.stop_transport().await;
    assert!(!session.is_ended());
    assert!(connection.verify(&verified.config).await.is_err());
    let (server, restored) = connection.start(session.clone(), port).await.unwrap();
    assert_eq!(restored.addr(), verified.addr());
    server.shutdown().await;
    assert!(session.is_ended());
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn student_url_carries_token_in_fragment_and_dies_with_session() {
        let session = Session::new();
        let addr: SocketAddr = "10.42.0.1:8080".parse().unwrap();
        let token = session.access_token().unwrap();
        let url = student_url(addr, &session).unwrap();
        assert_eq!(url, format!("http://10.42.0.1:8080/#k={}", token.expose()));
        assert!(!page_address(addr).contains(token.expose()));
        session.end();
        assert!(student_url(addr, &session).is_none());
    }
}
