//! Інтеграційні тести: справжній сервер на локальному порту та WebSocket-клієнти.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use luna_core::{
    Browser, ClientHints, DeviceType, MediaError, MediaFuture, MediaGateway, OperatingSystem,
    ParticipantId, Session, SessionEvent, ShareState, ShareStatus,
};
use luna_protocol::{ClientMessage, ErrorCode, ServerMessage};
use luna_server::{ServerHandle, start_on};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

const WAIT: Duration = Duration::from_secs(5);

async fn start() -> (Session, ServerHandle) {
    let session = Session::new();
    let server = start_on(session.clone(), SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("сервер має запуститись");
    (session, server)
}

async fn connect(server: &ServerHandle) -> Client {
    let (ws, _) = connect_async(format!("ws://{}/ws", server.addr()))
        .await
        .expect("WebSocket має підключитись");
    ws
}

async fn send_join(ws: &mut Client, name: &str) {
    send_join_with(ws, name, None).await;
}

async fn send_join_with(ws: &mut Client, name: &str, hints: Option<ClientHints>) {
    let json = serde_json::to_string(&ClientMessage::Join {
        name: name.into(),
        hints,
    })
    .unwrap();
    ws.send(Message::text(json)).await.unwrap();
}

async fn connect_with_user_agent(server: &ServerHandle, user_agent: &str) -> Client {
    let mut request = format!("ws://{}/ws", server.addr())
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("User-Agent", user_agent.parse().unwrap());
    connect_async(request)
        .await
        .expect("WebSocket має підключитись")
        .0
}

async fn recv(ws: &mut Client) -> ServerMessage {
    loop {
        let frame = timeout(WAIT, ws.next())
            .await
            .expect("таймаут очікування повідомлення")
            .expect("з'єднання закрито")
            .expect("помилка WebSocket");
        if let Message::Text(text) = frame {
            return serde_json::from_str(&text).expect("некоректне повідомлення сервера");
        }
    }
}

async fn join(server: &ServerHandle, name: &str) -> Client {
    let mut ws = connect(server).await;
    send_join(&mut ws, name).await;
    match recv(&mut ws).await {
        ServerMessage::Welcome { name: got, .. } => assert_eq!(got, name),
        other => panic!("очікувався welcome, отримано {other:?}"),
    }
    // Стан демонстрації надсилається одразу після `welcome`.
    assert!(matches!(recv(&mut ws).await, ServerMessage::Share { .. }));
    ws
}

async fn next_event(rx: &mut tokio::sync::broadcast::Receiver<SessionEvent>) -> SessionEvent {
    timeout(WAIT, rx.recv())
        .await
        .expect("таймаут події")
        .expect("канал подій закрито")
}

async fn wait_for_count(session: &Session, expected: usize) {
    timeout(WAIT, async {
        while session.participant_count() != expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "очікувалось {expected} учасників, є {}",
            session.participant_count()
        )
    });
}

#[tokio::test]
async fn serves_embedded_student_page() {
    let (_session, server) = start().await;
    let base = format!("http://{}", server.addr());
    for (path, needle, content_type) in [
        ("/", "<html lang=\"uk\">", "text/html"),
        ("/app.js", "WebSocket", "text/javascript"),
        ("/style.css", "--bg", "text/css"),
    ] {
        let (status, headers, body) = http_get(server.addr(), path).await;
        assert_eq!(status, 200, "{base}{path}");
        assert!(
            headers.to_lowercase().contains(content_type),
            "{path}: {headers}"
        );
        assert!(body.contains(needle), "{path} не містить {needle}");
    }
    server.shutdown().await;
}

#[tokio::test]
async fn unknown_path_is_404() {
    let (_session, server) = start().await;
    let (status, _, _) = http_get(server.addr(), "/nope").await;
    assert_eq!(status, 404);
    server.shutdown().await;
}

#[tokio::test]
async fn several_clients_join_and_leave() {
    let (session, server) = start().await;
    let mut events = session.subscribe();

    let mut a = join(&server, "Оля").await;
    let b = join(&server, "Іван").await;
    let c = join(&server, "Марія").await;

    assert!(
        matches!(next_event(&mut events).await, SessionEvent::ParticipantJoined(p) if p.name == "Оля")
    );
    assert!(
        matches!(next_event(&mut events).await, SessionEvent::ParticipantJoined(p) if p.name == "Іван")
    );
    assert!(
        matches!(next_event(&mut events).await, SessionEvent::ParticipantJoined(p) if p.name == "Марія")
    );
    assert_eq!(session.participant_count(), 3);

    // Оля отримує оновлення лічильника від двох наступних приєднань.
    assert_eq!(
        recv(&mut a).await,
        ServerMessage::ParticipantsChanged { count: 2 }
    );
    assert_eq!(
        recv(&mut a).await,
        ServerMessage::ParticipantsChanged { count: 3 }
    );

    // Клієнт закриває з'єднання (звичайне закриття вкладки).
    drop(b);
    assert!(
        matches!(next_event(&mut events).await, SessionEvent::ParticipantLeft(p) if p.name == "Іван")
    );
    wait_for_count(&session, 2).await;
    assert_eq!(
        recv(&mut a).await,
        ServerMessage::ParticipantsChanged { count: 2 }
    );

    drop(c);
    wait_for_count(&session, 1).await;
    server.shutdown().await;
}

#[tokio::test]
async fn duplicate_names_are_accepted_with_distinct_ids() {
    let (session, server) = start().await;
    let mut a = connect(&server).await;
    send_join(&mut a, "Оля").await;
    let ServerMessage::Welcome {
        participant_id: id_a,
        ..
    } = recv(&mut a).await
    else {
        panic!("очікувався welcome");
    };
    let mut b = connect(&server).await;
    send_join(&mut b, "оля").await;
    let ServerMessage::Welcome {
        participant_id: id_b,
        participants,
        ..
    } = recv(&mut b).await
    else {
        panic!("очікувався welcome");
    };
    let _c = join(&server, "Оля").await;
    assert_ne!(id_a, id_b);
    assert_eq!(participants, 2);
    assert_eq!(session.participant_count(), 3);

    // Закриття одного «Оля» не зачіпає інших.
    drop(a);
    wait_for_count(&session, 2).await;
    assert!(session.participants().iter().all(|p| p.id != id_a));
    server.shutdown().await;
}

#[tokio::test]
async fn device_info_comes_from_user_agent_and_is_not_confused_between_duplicates() {
    let (session, server) = start().await;
    let phone_ua = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";
    let pc_ua = "Mozilla/5.0 (X11; Linux x86_64; rv:127.0) Gecko/20100101 Firefox/127.0";

    let mut a = connect_with_user_agent(&server, phone_ua).await;
    send_join(&mut a, "Оля").await;
    assert!(matches!(recv(&mut a).await, ServerMessage::Welcome { .. }));
    let mut b = connect_with_user_agent(&server, pc_ua).await;
    // Підказка `phone` не може перебити UA настільного Linux.
    send_join_with(
        &mut b,
        "Оля",
        Some(ClientHints {
            device_type: DeviceType::Phone,
        }),
    )
    .await;
    assert!(matches!(recv(&mut b).await, ServerMessage::Welcome { .. }));

    let list = session.participants();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].device.device_type, DeviceType::Phone);
    assert_eq!(list[0].device.operating_system, OperatingSystem::Android);
    assert_eq!(list[0].device.browser, Browser::Chrome);
    assert_eq!(list[1].device.device_type, DeviceType::Desktop);
    assert_eq!(list[1].device.operating_system, OperatingSystem::Linux);
    assert_eq!(list[1].device.browser, Browser::Firefox);
    server.shutdown().await;
}

#[tokio::test]
async fn old_client_join_without_hints_still_works() {
    let (session, server) = start().await;
    let mut ws = connect(&server).await;
    ws.send(Message::text(r#"{"type":"join","name":"Оля"}"#))
        .await
        .unwrap();
    assert!(matches!(recv(&mut ws).await, ServerMessage::Welcome { .. }));
    assert!(matches!(recv(&mut ws).await, ServerMessage::Share { .. }));
    assert_eq!(session.participant_count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_name_and_garbage_are_rejected() {
    let (session, server) = start().await;
    let mut ws = connect(&server).await;

    send_join(&mut ws, "   ").await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::InvalidName
        }
    );

    ws.send(Message::text("це не json")).await.unwrap();
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::BadMessage
        }
    );

    assert_eq!(session.participant_count(), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn second_join_on_same_connection_is_rejected() {
    let (session, server) = start().await;
    let mut ws = join(&server, "Оля").await;
    send_join(&mut ws, "Інша").await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::AlreadyJoined
        }
    );
    assert_eq!(session.participant_count(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn ending_session_notifies_clients_and_stops_server() {
    let (session, server) = start().await;
    let addr = server.addr();
    let mut a = join(&server, "Оля").await;
    let mut b = join(&server, "Іван").await;
    // Оля отримує оновлення про приєднання Івана.
    assert_eq!(
        recv(&mut a).await,
        ServerMessage::ParticipantsChanged { count: 2 }
    );

    server.shutdown().await;

    assert_eq!(recv(&mut a).await, ServerMessage::SessionEnded);
    assert_eq!(recv(&mut b).await, ServerMessage::SessionEnded);
    wait_for_count(&session, 0).await;
    assert!(session.is_ended());
    assert!(
        TcpStream::connect(addr).await.is_err(),
        "порт має бути закрито"
    );
}

#[tokio::test]
async fn join_after_session_end_is_refused() {
    let (session, server) = start().await;
    let mut ws = connect(&server).await;
    session.end();
    send_join(&mut ws, "Оля").await;
    // Сервер може встигнути надіслати або SessionEnded (подія), або помилку.
    let first = recv(&mut ws).await;
    assert!(
        matches!(
            first,
            ServerMessage::SessionEnded
                | ServerMessage::Error {
                    code: ErrorCode::SessionEnded
                }
        ),
        "{first:?}"
    );
    assert_eq!(session.participant_count(), 0);
    server.shutdown().await;
}

/// Мінімальний HTTP/1.1 GET без зайвих залежностей.
async fn http_get(addr: SocketAddr, path: &str) -> (u16, String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    timeout(WAIT, stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, head.to_owned(), body.to_owned())
}

// ---- демонстрація екрана ----

#[derive(Debug, Default)]
struct FakeGateway {
    closed: std::sync::Mutex<Vec<ParticipantId>>,
}

impl MediaGateway for FakeGateway {
    fn answer(
        &self,
        _participant: ParticipantId,
        offer_sdp: String,
    ) -> MediaFuture<'_, Result<String, MediaError>> {
        Box::pin(async move {
            if offer_sdp.contains("bad") {
                Err(MediaError::BadOffer)
            } else {
                Ok(format!("answer-for:{offer_sdp}"))
            }
        })
    }

    fn close(&self, participant: ParticipantId) {
        self.closed.lock().unwrap().push(participant);
    }
}

async fn send_msg(ws: &mut Client, msg: &ClientMessage) {
    ws.send(Message::text(serde_json::to_string(msg).unwrap()))
        .await
        .unwrap();
}

fn live() -> ShareStatus {
    ShareStatus {
        state: ShareState::Live,
        audio: true,
    }
}

#[tokio::test]
async fn share_state_reaches_clients_and_late_joiners() {
    let (session, server) = start().await;
    let mut early = join(&server, "Оля").await;

    session.set_share(live());
    assert_eq!(
        recv(&mut early).await,
        ServerMessage::Share {
            state: ShareState::Live,
            audio: true
        }
    );

    // Учень, що приєднався пізніше, одразу отримує поточний стан.
    let mut late = connect(&server).await;
    send_join(&mut late, "Іван").await;
    assert!(matches!(
        recv(&mut late).await,
        ServerMessage::Welcome { .. }
    ));
    assert_eq!(
        recv(&mut late).await,
        ServerMessage::Share {
            state: ShareState::Live,
            audio: true
        }
    );

    assert_eq!(
        recv(&mut early).await,
        ServerMessage::ParticipantsChanged { count: 2 }
    );
    session.set_share(ShareStatus {
        state: ShareState::Ended,
        audio: false,
    });
    for ws in [&mut early, &mut late] {
        assert_eq!(
            recv(ws).await,
            ServerMessage::Share {
                state: ShareState::Ended,
                audio: false
            }
        );
    }
    server.shutdown().await;
}

#[tokio::test]
async fn rtc_offer_goes_through_gateway_and_errors_are_codes() {
    let (session, server) = start().await;
    let gateway = std::sync::Arc::new(FakeGateway::default());
    let mut ws = join(&server, "Оля").await;

    // Демонстрації ще немає.
    send_msg(&mut ws, &ClientMessage::RtcOffer { sdp: "x".into() }).await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::ShareNotActive
        }
    );

    // Демонстрація є, але медіашлюзу немає.
    session.set_share(live());
    assert!(matches!(recv(&mut ws).await, ServerMessage::Share { .. }));
    send_msg(&mut ws, &ClientMessage::RtcOffer { sdp: "x".into() }).await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::MediaUnavailable
        }
    );

    session.set_gateway(gateway.clone());
    send_msg(
        &mut ws,
        &ClientMessage::RtcOffer {
            sdp: "offer1".into(),
        },
    )
    .await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::RtcAnswer {
            sdp: "answer-for:offer1".into()
        }
    );
    send_msg(&mut ws, &ClientMessage::RtcOffer { sdp: "bad".into() }).await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::BadOffer
        }
    );

    // Закриття сторінки звільняє медіа-з'єднання.
    ws.close(None).await.unwrap();
    timeout(WAIT, async {
        while gateway.closed.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("з'єднання учня має бути закрите");
    server.shutdown().await;
}

#[tokio::test]
async fn rtc_offer_before_join_is_rejected() {
    let (_session, server) = start().await;
    let mut ws = connect(&server).await;
    send_msg(&mut ws, &ClientMessage::RtcOffer { sdp: "x".into() }).await;
    assert_eq!(
        recv(&mut ws).await,
        ServerMessage::Error {
            code: ErrorCode::NotJoined
        }
    );
    server.shutdown().await;
}
