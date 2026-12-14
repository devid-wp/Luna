//! HTTP- і WebSocket-сервер Luna.
//!
//! Обслуговує вбудовану сторінку учня та WebSocket-endpoint `/ws`.
//! Один сервер обслуговує рівно одне [`Session`].

mod web;
mod ws;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use luna_core::Session;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub use web::{FAILED_WINDOW, MAX_FAILED_ATTEMPTS, check_page};

/// Порт за замовчуванням, який Luna намагається зайняти першим.
pub const DEFAULT_PORT: u16 = 8080;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("Немає IPv4 потрібного інтерфейсу. Перевірте Wi-Fi.")]
    NoAddress,
    #[error("Сторінка Luna недоступна на {addr}. Перевірте мережу та порт TCP.")]
    Probe {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("не вдалося запустити сервер на {addr}. Перевірте доступність порту TCP.")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("не вдалося визначити адресу сервера")]
    LocalAddr(std::io::Error),
    #[error("сервер Luna слухає лише конкретну адресу заняття, а не {0}")]
    NotSpecific(std::net::IpAddr),
}

/// Запущений сервер. Зупиняється через [`ServerHandle::shutdown`].
#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    session: Session,
    shutdown_tx: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl ServerHandle {
    /// Адреса, на якій слухає сервер.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Заняття, яке обслуговує сервер.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// Завершує заняття, закриває з'єднання і зупиняє сервер.
    pub async fn shutdown(self) {
        // Спочатку завершуємо заняття — WebSocket-обробники самі надішлють
        // учням `session_ended` і закриють з'єднання.
        self.session.end();
        self.stop_transport().await;
    }

    /// Зупинка TCP під час зміни мережі зберігає заняття для повторного запуску.
    pub async fn stop_transport(self) {
        let _ = self.shutdown_tx.send(());
        let mut task = self.task;
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut task)
            .await
            .is_err()
        {
            tracing::warn!("сервер не зупинився вчасно, примусове завершення");
            task.abort();
            if let Err(error) = task.await {
                tracing::warn!(%error,"задачу сервера завершено");
            }
        }
    }
}

/// Запускає сервер лише на адресі заняття `ip:preferred_port` (один listener для
/// сторінки, ресурсів і WebSocket); якщо порт зайнятий — на вільному порту тієї ж адреси.
/// Через інші інтерфейси комп'ютера сторінка недоступна.
pub async fn start(
    session: Session,
    ip: Ipv4Addr,
    preferred_port: u16,
) -> Result<ServerHandle, ServerError> {
    let preferred = SocketAddr::from((ip, preferred_port));
    match start_on(session.clone(), preferred).await {
        Err(ServerError::Bind { source, .. })
            if preferred_port != 0 && source.kind() == std::io::ErrorKind::AddrInUse =>
        {
            tracing::warn!(port = preferred_port, error = %source, "порт зайнятий, обираю вільний");
            start_on(session, SocketAddr::from((ip, 0))).await
        }
        other => other,
    }
}

/// Запускає сервер на вказаній конкретній адресі. `0.0.0.0`, широкомовна й групові
/// адреси відхиляються: сервер не публікує сторінку на всіх інтерфейсах.
pub async fn start_on(session: Session, addr: SocketAddr) -> Result<ServerHandle, ServerError> {
    let ip = addr.ip();
    let broadcast = matches!(ip, std::net::IpAddr::V4(v4) if v4.is_broadcast());
    if ip.is_unspecified() || ip.is_multicast() || broadcast {
        return Err(ServerError::NotSpecific(ip));
    }
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })?;
    let addr = listener.local_addr().map_err(ServerError::LocalAddr)?;

    let app = web::router(session.clone());
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let result = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = shutdown_rx.await;
        })
        .await;
        if let Err(error) = result {
            tracing::error!(%error, "помилка HTTP-сервера");
        }
    });
    tracing::info!(%addr, "сервер запущено");
    Ok(ServerHandle {
        addr,
        session,
        shutdown_tx,
        task,
    })
}
