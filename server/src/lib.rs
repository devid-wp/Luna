//! HTTP- і WebSocket-сервер Luna.
//!
//! Обслуговує вбудовану сторінку учня та WebSocket-endpoint `/ws`.
//! Один сервер обслуговує рівно одне [`Session`].

mod net;
mod web;
mod ws;

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use luna_core::Session;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub use net::lan_ipv4;

/// Порт за замовчуванням, який Luna намагається зайняти першим.
pub const DEFAULT_PORT: u16 = 8080;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("не вдалося запустити сервер на {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("не вдалося визначити адресу сервера: {0}")]
    LocalAddr(std::io::Error),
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

    /// Завершує заняття, закриває з'єднання і зупиняє сервер.
    pub async fn shutdown(self) {
        // Спочатку завершуємо заняття — WebSocket-обробники самі надішлють
        // учням `session_ended` і закриють з'єднання.
        self.session.end();
        let _ = self.shutdown_tx.send(());
        let mut task = self.task;
        if tokio::time::timeout(SHUTDOWN_GRACE, &mut task)
            .await
            .is_err()
        {
            tracing::warn!("сервер не зупинився вчасно, примусове завершення");
            task.abort();
        }
    }
}

/// Запускає сервер на `0.0.0.0:preferred_port`; якщо порт зайнятий — на довільному вільному.
pub async fn start(session: Session, preferred_port: u16) -> Result<ServerHandle, ServerError> {
    let preferred = SocketAddr::from((Ipv4Addr::UNSPECIFIED, preferred_port));
    match start_on(session.clone(), preferred).await {
        Err(ServerError::Bind { source, .. }) if preferred_port != 0 => {
            tracing::warn!(port = preferred_port, error = %source, "порт зайнятий, обираю вільний");
            start_on(session, SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await
        }
        other => other,
    }
}

/// Запускає сервер на вказаній адресі.
pub async fn start_on(session: Session, addr: SocketAddr) -> Result<ServerHandle, ServerError> {
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })?;
    let addr = listener.local_addr().map_err(ServerError::LocalAddr)?;

    let app = web::router(session.clone());
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let result = axum::serve(listener, app)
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
