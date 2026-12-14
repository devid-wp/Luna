use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{ConnectInfo, RawQuery, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use luna_core::Session;

use crate::ws;

// Веб-клієнт учня вбудовується в бінарник під час компіляції.
const INDEX_HTML: &str = include_str!("../../clients/web/index.html");
const STYLE_CSS: &str = include_str!("../../clients/web/style.css");
const APP_JS: &str = include_str!("../../clients/web/app.js");

/// Максимальний розмір WebSocket-повідомлення від клієнта (SDP-пропозиція браузера — до кількох КБ).
const MAX_WS_MESSAGE_BYTES: usize = 32 * 1024;

/// Неуспішних спроб з однієї адреси за вікно, після яких адресу тимчасово блокуємо.
pub const MAX_FAILED_ATTEMPTS: u32 = 5;
/// Вікно підрахунку й тривалість блокування.
pub const FAILED_WINDOW: Duration = Duration::from_secs(60);
/// Скільки адрес пам'ятаємо (захист від переповнення пам'яті).
const MAX_TRACKED: usize = 1024;

/// Обмеження частоти неуспішних спроб підключення (за IP учня).
#[derive(Default)]
struct Attempts {
    by_ip: HashMap<IpAddr, (u32, Instant)>,
}

impl Attempts {
    fn blocked(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.by_ip
            .retain(|_, (_, since)| now.duration_since(*since) < FAILED_WINDOW);
        self.by_ip
            .get(&ip)
            .is_some_and(|(count, _)| *count >= MAX_FAILED_ATTEMPTS)
    }

    fn fail(&mut self, ip: IpAddr, now: Instant) {
        if self.by_ip.len() >= MAX_TRACKED && !self.by_ip.contains_key(&ip) {
            // Переповнення: найстаріший запис поступається місцем.
            if let Some(oldest) = self
                .by_ip
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| *k)
            {
                self.by_ip.remove(&oldest);
            }
        }
        let entry = self.by_ip.entry(ip).or_insert((0, now));
        entry.0 += 1;
    }
}

#[derive(Clone)]
struct App {
    session: Session,
    attempts: Arc<Mutex<Attempts>>,
}

/// Токен із рядка запиту `k=<токен>` (інші параметри ігноруються).
fn token_from_query(query: Option<&str>) -> Option<&str> {
    query?.split('&').find_map(|pair| pair.strip_prefix("k="))
}

pub fn router(session: Session) -> Router {
    let app = App {
        session,
        attempts: Arc::default(),
    };
    Router::new()
        .route(
            "/",
            get(|| async { asset("text/html; charset=utf-8", INDEX_HTML) }),
        )
        .route(
            "/style.css",
            get(|| async { asset("text/css; charset=utf-8", STYLE_CSS) }),
        )
        .route(
            "/app.js",
            get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }),
        )
        .route("/ws", get(ws_upgrade))
        .layer(axum::middleware::from_fn(log_request))
        .with_state(app)
}

async fn log_request(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // Лише шлях: рядок запиту містить токен і в журнал не потрапляє.
    let path = req.uri().path().to_owned();
    let response = next.run(req).await;
    tracing::info!(%peer,%path,status=%response.status(),"HTTP через TCP");
    response
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        body,
    )
        .into_response()
}

/// WebSocket приймається лише з дійсним токеном заняття в `?k=`. Перевірка — до
/// встановлення з'єднання; токен з повідомлень WebSocket не приймається взагалі.
async fn ws_upgrade(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let now = Instant::now();
    let ip = peer.ip();
    {
        let mut attempts = app.attempts.lock().unwrap_or_else(PoisonError::into_inner);
        if attempts.blocked(ip, now) {
            tracing::warn!(%peer, "Забагато невдалих спроб підключення, адресу тимчасово заблоковано");
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let valid = token_from_query(query.as_deref()).is_some_and(|t| app.session.verify_token(t));
        if !valid {
            attempts.fail(ip, now);
            tracing::warn!(%peer, "Відхилено WebSocket без дійсного токена заняття");
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let session = app.session;
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    upgrade
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| ws::handle(socket, session, user_agent))
}

/// Перевіряє саме вбудовану сторінку, навіть якщо порт уже зайняв інший процес.
pub async fn check_page(addr: std::net::SocketAddr) -> Result<(), crate::ServerError> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let request = async {
        let mut stream = tokio::net::TcpStream::connect(addr).await?;
        stream
            .write_all(
                format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await?;
        let mut raw = String::new();
        stream
            .take((INDEX_HTML.len() + 8192) as u64)
            .read_to_string(&mut raw)
            .await?;
        if !raw.starts_with("HTTP/1.1 200 ") || !raw.ends_with(&format!("\r\n\r\n{INDEX_HTML}")) {
            return Err(std::io::Error::other(
                "отримано неправильну сторінку або статус HTTP",
            ));
        }
        Ok(())
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), request)
        .await
        .unwrap_or_else(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "час перевірки вичерпано",
            ))
        });
    result.map_err(|source| crate::ServerError::Probe { addr, source })
}
