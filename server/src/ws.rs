use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use luna_core::{DeviceInfo, JoinError, MediaError, Membership, Session, SessionEvent, ShareState};
use luna_protocol::{ClientMessage, ErrorCode, ServerMessage};
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};

/// Скільки чекаємо на `join` після відкриття з'єднання.
const JOIN_TIMEOUT: Duration = Duration::from_secs(10);
const PING_INTERVAL: Duration = Duration::from_secs(15);
/// Скільки максимум чекаємо на створення медіа-з'єднання для учня.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// Якщо від клієнта нічого не надходило (навіть pong) так довго — вважаємо його відключеним.
const IDLE_TIMEOUT: Duration = Duration::from_secs(40);

/// `user_agent` — значення заголовка запиту (недовірене); сирий рядок не зберігається.
pub async fn handle(mut socket: WebSocket, session: Session, user_agent: Option<String>) {
    // Підписуємось до реєстрації, щоб не пропустити жодної події.
    let mut events = session.subscribe();

    let Some(membership) = join_phase(&mut socket, &session, user_agent.as_deref()).await else {
        close(&mut socket).await;
        return;
    };

    tracing::info!(participant=%membership.participant().id,"Учень приєднався через WebSocket");
    let welcome = ServerMessage::Welcome {
        session_id: session.id(),
        participant_id: membership.participant().id,
        name: membership.participant().name.clone(),
        participants: session.participant_count(),
    };
    if send(&mut socket, &welcome).await.is_err() {
        return;
    }
    // Учень, що приєднався посеред демонстрації, одразу дізнається про неї.
    if send(&mut socket, &share_message(&session)).await.is_err() {
        return;
    }

    let mut ping = interval(PING_INTERVAL);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_seen = Instant::now();

    loop {
        tokio::select! {
            frame = socket.recv() => {
                match frame {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(error)) => {
                        tracing::warn!(%error,"Помилка WebSocket");
                        session.report_network_error("Зв’язок з учнем через WebSocket перервано. Перевірте Wi-Fi.");
                        break;
                    }
                    Some(Ok(Message::Text(text))) => {
                        last_seen = Instant::now();
                        let reply = match serde_json::from_str::<ClientMessage>(&text) {
                            Ok(ClientMessage::Join { .. }) => {
                                ServerMessage::Error { code: ErrorCode::AlreadyJoined }
                            }
                            Ok(ClientMessage::RtcOffer { sdp }) => {
                                tracing::info!(participant=%membership.participant().id,"WebSocket отримав пропозицію WebRTC");
                                rtc_offer(&session, membership.participant().id, sdp).await
                            }
                            Ok(ClientMessage::RtcStop) => {
                                if let Some(gateway) = session.gateway() {
                                    gateway.close(membership.participant().id);
                                }
                                continue;
                            }
                            Ok(ClientMessage::ViewerStats(stats)) => {
                                if let Some(gateway) = session.gateway() {
                                    gateway.viewer_stats(membership.participant().id, stats);
                                }
                                continue;
                            }
                            Err(_) => ServerMessage::Error { code: ErrorCode::BadMessage },
                        };
                        if send(&mut socket, &reply).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => last_seen = Instant::now(), // pong, ping, binary
                }
            }
            event = events.recv() => {
                let outgoing = match event {
                    Ok(SessionEvent::Ended) => {
                        let _ = send(&mut socket, &ServerMessage::SessionEnded).await;
                        break;
                    }
                    // Про власне приєднання клієнт уже знає з `welcome`.
                    Ok(SessionEvent::ParticipantJoined(p)) if p.id == membership.participant().id => continue,
                    Ok(SessionEvent::ShareChanged(_)) => share_message(&session),
                    Ok(SessionEvent::ParticipantJoined(_) | SessionEvent::ParticipantLeft(_)) => {
                        ServerMessage::ParticipantsChanged { count: session.participant_count() }
                    }
                    Err(RecvError::Lagged(_)) => {
                        // Пропущені події могли містити й зміну демонстрації: надсилаємо обидва знімки.
                        if send(&mut socket, &share_message(&session)).await.is_err() {
                            break;
                        }
                        ServerMessage::ParticipantsChanged { count: session.participant_count() }
                    }
                    Err(RecvError::Closed) => break,
                };
                if send(&mut socket, &outgoing).await.is_err() {
                    break;
                }
            }
            _ = ping.tick() => {
                if last_seen.elapsed() > IDLE_TIMEOUT {
                    session.report_network_error("Учень перестав відповідати через WebSocket.");
                    tracing::info!(participant = %membership.participant().id, "з'єднання неактивне, відключаю");
                    break;
                }
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }

    // Медіа-з'єднання учня не має пережити його сторінку.
    if let Some(gateway) = session.gateway() {
        gateway.close(membership.participant().id);
    }
    // `membership` знищується тут (або при будь-якому ранньому виході) і видаляє учасника.
    drop(membership);
    close(&mut socket).await;
}

/// Очікує `join` і реєструє учасника. `None` — з'єднання слід закрити.
async fn join_phase(
    socket: &mut WebSocket,
    session: &Session,
    user_agent: Option<&str>,
) -> Option<Membership> {
    let deadline = Instant::now() + JOIN_TIMEOUT;
    loop {
        let frame = match timeout(
            deadline.saturating_duration_since(Instant::now()),
            socket.recv(),
        )
        .await
        {
            Err(_) => {
                let _ = send_error(socket, ErrorCode::JoinTimeout).await;
                return None;
            }
            Ok(None | Some(Err(_))) => return None,
            Ok(Some(Ok(frame))) => frame,
        };
        match frame {
            Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
                Ok(ClientMessage::Join { name, hints }) => {
                    match session.join_with_device(&name, DeviceInfo::detect(user_agent, hints)) {
                        Ok(membership) => return Some(membership),
                        Err(error) => {
                            // Помилки імені можна виправити — залишаємо з'єднання відкритим.
                            let fatal =
                                matches!(error, JoinError::SessionEnded | JoinError::SessionFull);
                            if send_error(socket, error_code(error)).await.is_err() || fatal {
                                return None;
                            }
                        }
                    }
                }
                Ok(
                    ClientMessage::RtcOffer { .. }
                    | ClientMessage::RtcStop
                    | ClientMessage::ViewerStats(_),
                ) => {
                    if send_error(socket, ErrorCode::NotJoined).await.is_err() {
                        return None;
                    }
                }
                Err(_) => {
                    if send_error(socket, ErrorCode::BadMessage).await.is_err() {
                        return None;
                    }
                }
            },
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

fn share_message(session: &Session) -> ServerMessage {
    let status = session.share();
    ServerMessage::Share {
        state: status.state,
        audio: status.audio,
    }
}

/// Створює для учня медіа-з'єднання. Помилки віддаються лише кодами: текст формує клієнт.
async fn rtc_offer(
    session: &Session,
    participant: luna_core::ParticipantId,
    sdp: String,
) -> ServerMessage {
    let error = |code| ServerMessage::Error { code };
    if session.share().state != ShareState::Live {
        return error(ErrorCode::ShareNotActive);
    }
    let Some(gateway) = session.gateway() else {
        session.report_network_error("Медіашлюз WebRTC недоступний. Перезапустіть демонстрацію.");
        return error(ErrorCode::MediaUnavailable);
    };
    match timeout(ANSWER_TIMEOUT, gateway.answer(participant, sdp)).await {
        Ok(Ok(sdp)) => {
            tracing::info!(%participant,"Відповідь WebRTC готова для WebSocket");
            ServerMessage::RtcAnswer { sdp }
        }
        Ok(Err(MediaError::NotLive)) => error(ErrorCode::ShareNotActive),
        Ok(Err(MediaError::BadOffer)) => error(ErrorCode::BadOffer),
        Ok(Err(MediaError::Unavailable)) | Err(_) => {
            session.report_network_error(
                "Не вдалося узгодити WebRTC. Перевірте мережу та доступність UDP.",
            );
            error(ErrorCode::MediaUnavailable)
        }
    }
}

fn error_code(error: JoinError) -> ErrorCode {
    match error {
        JoinError::EmptyName | JoinError::NameTooLong | JoinError::InvalidCharacters => {
            ErrorCode::InvalidName
        }
        JoinError::SessionFull => ErrorCode::SessionFull,
        JoinError::SessionEnded => ErrorCode::SessionEnded,
    }
}

async fn send_error(socket: &mut WebSocket, code: ErrorCode) -> Result<(), axum::Error> {
    send(socket, &ServerMessage::Error { code }).await
}

async fn send(socket: &mut WebSocket, message: &ServerMessage) -> Result<(), axum::Error> {
    match serde_json::to_string(message) {
        Ok(json) => socket.send(Message::text(json)).await,
        Err(error) => {
            tracing::error!(%error, "не вдалося серіалізувати повідомлення");
            Ok(())
        }
    }
}

async fn close(socket: &mut WebSocket) {
    let _ = socket.send(Message::Close(None)).await;
}
