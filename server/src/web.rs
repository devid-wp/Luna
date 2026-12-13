use axum::Router;
use axum::extract::{State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderValue, header};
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

pub fn router(session: Session) -> Router {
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
        .with_state(session)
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

async fn ws_upgrade(
    State(session): State<Session>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    upgrade
        .max_message_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| ws::handle(socket, session, user_agent))
}
