//! Контракт повідомлень між сервером Luna та веб-клієнтом учня.
//!
//! Усі повідомлення передаються як JSON-текст через WebSocket.
//! Поле `type` визначає варіант повідомлення (snake_case).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Унікальний ідентифікатор заняття.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Унікальний ідентифікатор учасника заняття.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ParticipantId(pub Uuid);

impl ParticipantId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ParticipantId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for ParticipantId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Тип пристрою учасника. Невідоме значення при розборі JSON стає `Unknown`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Phone,
    Tablet,
    Desktop,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Операційна система (лише назва, без версії й моделі пристрою).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatingSystem {
    Windows,
    #[serde(rename = "macos")]
    MacOs,
    Linux,
    Android,
    #[serde(rename = "ios")]
    Ios,
    #[serde(rename = "chromeos")]
    ChromeOs,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Браузер (лише назва, без версії).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Browser {
    Chrome,
    Firefox,
    Safari,
    Edge,
    Opera,
    SamsungInternet,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Необов'язкові підказки від клієнта. Сервер не довіряє їм сліпо: див. `luna_core::device`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHints {
    #[serde(default)]
    pub device_type: DeviceType,
}

/// Повідомлення від клієнта до сервера.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Приєднатися до заняття під вказаним іменем. Поле `hints` необов'язкове
    /// (старі клієнти його не надсилають).
    Join {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hints: Option<ClientHints>,
    },
    /// Запит на перегляд демонстрації: SDP-пропозиція WebRTC від браузера.
    /// Кандидати ICE вже вбудовані в SDP (без окремого обміну).
    RtcOffer { sdp: String },
    /// Учень закрив перегляд (медіа-з'єднання можна звільнити).
    RtcStop,
    /// Періодичний (≈ раз на 2 с) звіт браузера про якість перегляду.
    /// Лише для діагностики: сервер не відповідає на нього й нічого на ньому не будує.
    ViewerStats(ViewerStats),
}

/// Якість перегляду в браузері учня за останнє вікно вимірювання.
/// Усі поля необов'язкові (браузери підтримують різні API); від'ємні, нескінченні
/// й завеликі значення відкидаються [`ViewerStats::sanitized`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerStats {
    /// Показані кадри за секунду (`requestVideoFrameCallback`).
    pub render_fps: f64,
    /// Декодовані кадри за секунду (`getStats`: `framesDecoded`).
    pub decode_fps: f64,
    /// Кадри, відкинуті браузером за вікно (`getVideoPlaybackQuality`).
    pub frames_dropped: f64,
    /// Втрачені й отримані пакети відео за вікно (`getStats`: `inbound-rtp`).
    pub packets_lost: f64,
    pub packets_received: f64,
    pub jitter_ms: f64,
    /// Отриманий бітрейт відео, кбіт/с.
    pub kbps: f64,
    pub width: f64,
    pub height: f64,
}

impl ViewerStats {
    /// Значення від клієнта не довіряються: нечислові, від'ємні й неправдоподібні — 0.
    pub fn sanitized(self) -> Self {
        let f = |v: f64, max: f64| {
            if v.is_finite() && (0.0..=max).contains(&v) {
                v
            } else {
                0.0
            }
        };
        Self {
            render_fps: f(self.render_fps, 1000.0),
            decode_fps: f(self.decode_fps, 1000.0),
            frames_dropped: f(self.frames_dropped, 1e6),
            packets_lost: f(self.packets_lost, 1e7),
            packets_received: f(self.packets_received, 1e7),
            jitter_ms: f(self.jitter_ms, 1e5),
            kbps: f(self.kbps, 1e7),
            width: f(self.width, 16384.0),
            height: f(self.height, 16384.0),
        }
    }
}

/// Повідомлення від сервера до клієнта.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Приєднання успішне.
    Welcome {
        session_id: SessionId,
        participant_id: ParticipantId,
        name: String,
        participants: usize,
    },
    /// Змінилась кількість учасників.
    ParticipantsChanged { count: usize },
    /// Учитель завершив заняття.
    SessionEnded,
    /// Поточний стан демонстрації екрана. Надсилається одразу після `welcome`
    /// і після кожної зміни, тож стан учня завжди збігається зі станом учителя.
    Share { state: ShareState, audio: bool },
    /// SDP-відповідь на `rtc_offer`.
    RtcAnswer { sdp: String },
    /// Помилка. Текст для користувача формує клієнт за кодом.
    Error { code: ErrorCode },
}

/// Стан демонстрації екрана вчителя.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareState {
    /// Демонстрація ще не починалась.
    #[default]
    Idle,
    /// Демонстрація йде: медіа можна отримувати.
    Live,
    /// Вчитель втратив джерело відео (вікно закрито, екран зник).
    SourceLost,
    /// Вчитель завершив демонстрацію.
    Ended,
}

/// Машинно-читабельні коди помилок.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Порожнє, задовге або некоректне ім'я.
    InvalidName,
    /// Ім'я вже використовується. Сервер більше не надсилає цей код
    /// (однакові імена дозволені); варіант лишився для сумісності з клієнтами.
    NameTaken,
    /// Досягнуто ліміт учасників.
    SessionFull,
    /// Заняття вже завершено.
    SessionEnded,
    /// Клієнт уже приєднаний.
    AlreadyJoined,
    /// Повідомлення не вдалося розібрати.
    BadMessage,
    /// Клієнт не надіслав `join` вчасно.
    JoinTimeout,
    /// Перегляд запитано, але демонстрація зараз не йде.
    ShareNotActive,
    /// SDP-пропозицію не вдалося прийняти (непідтримуваний браузер чи пошкоджені дані).
    BadOffer,
    /// Медіаконвеєр недоступний або не вдалося створити медіа-з'єднання.
    MediaUnavailable,
    /// Перегляд запитано до приєднання до заняття.
    NotJoined,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_join_wire_format() {
        let msg: ClientMessage = serde_json::from_str(r#"{"type":"join","name":"Оля"}"#).unwrap();
        assert_eq!(
            msg,
            ClientMessage::Join {
                name: "Оля".into(),
                hints: None
            }
        );
    }

    #[test]
    fn join_with_hints_and_unknown_values() {
        let msg: ClientMessage = serde_json::from_str(
            r#"{"type":"join","name":"Оля","hints":{"device_type":"tablet"}}"#,
        )
        .unwrap();
        let ClientMessage::Join { hints, .. } = msg else {
            panic!("очікувався join")
        };
        assert_eq!(hints.unwrap().device_type, DeviceType::Tablet);

        // Невідоме значення нормалізується, а не викликає помилку.
        let msg: ClientMessage = serde_json::from_str(
            r#"{"type":"join","name":"Оля","hints":{"device_type":"toaster"}}"#,
        )
        .unwrap();
        let ClientMessage::Join { hints, .. } = msg else {
            panic!("очікувався join")
        };
        assert_eq!(hints.unwrap().device_type, DeviceType::Unknown);
    }

    #[test]
    fn join_without_hints_is_not_serialized_with_them() {
        let json = serde_json::to_string(&ClientMessage::Join {
            name: "Оля".into(),
            hints: None,
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"join","name":"Оля"}"#);
    }

    #[test]
    fn server_messages_wire_format() {
        let json = serde_json::to_string(&ServerMessage::SessionEnded).unwrap();
        assert_eq!(json, r#"{"type":"session_ended"}"#);

        let json = serde_json::to_string(&ServerMessage::Error {
            code: ErrorCode::NameTaken,
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"error","code":"name_taken"}"#);

        let json = serde_json::to_string(&ServerMessage::ParticipantsChanged { count: 3 }).unwrap();
        assert_eq!(json, r#"{"type":"participants_changed","count":3}"#);
    }

    #[test]
    fn share_and_rtc_wire_format() {
        let json = serde_json::to_string(&ServerMessage::Share {
            state: ShareState::SourceLost,
            audio: false,
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"type":"share","state":"source_lost","audio":false}"#
        );

        let json = serde_json::to_string(&ServerMessage::RtcAnswer { sdp: "v=0".into() }).unwrap();
        assert_eq!(json, r#"{"type":"rtc_answer","sdp":"v=0"}"#);

        let msg: ClientMessage =
            serde_json::from_str(r#"{"type":"rtc_offer","sdp":"v=0"}"#).unwrap();
        assert_eq!(msg, ClientMessage::RtcOffer { sdp: "v=0".into() });
        let msg: ClientMessage = serde_json::from_str(r#"{"type":"rtc_stop"}"#).unwrap();
        assert_eq!(msg, ClientMessage::RtcStop);

        let json = serde_json::to_string(&ServerMessage::Error {
            code: ErrorCode::ShareNotActive,
        })
        .unwrap();
        assert_eq!(json, r#"{"type":"error","code":"share_not_active"}"#);
    }

    #[test]
    fn welcome_roundtrip() {
        let msg = ServerMessage::Welcome {
            session_id: SessionId::new(),
            participant_id: ParticipantId::new(),
            name: "Іван".into(),
            participants: 1,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(serde_json::from_str::<ServerMessage>(&json).unwrap(), msg);
    }

    #[test]
    fn unknown_message_is_rejected() {
        assert!(serde_json::from_str::<ClientMessage>(r#"{"type":"hack"}"#).is_err());
    }

    #[test]
    fn viewer_stats_parse_and_untrusted_values_are_dropped() {
        let msg: ClientMessage = serde_json::from_str(
            r#"{"type":"viewer_stats","render_fps":29.5,"decode_fps":30,"packets_lost":-3,"jitter_ms":1e300,"unknown":1}"#,
        )
        .unwrap();
        let ClientMessage::ViewerStats(stats) = msg else {
            panic!("{msg:?}");
        };
        let clean = stats.sanitized();
        assert_eq!(clean.render_fps, 29.5);
        assert_eq!(clean.decode_fps, 30.0);
        assert_eq!(clean.packets_lost, 0.0, "від'ємне відкинуто");
        assert_eq!(clean.jitter_ms, 0.0, "неправдоподібне відкинуто");
        // Порожній звіт (браузер без getStats) — теж коректне повідомлення.
        assert!(matches!(
            serde_json::from_str::<ClientMessage>(r#"{"type":"viewer_stats"}"#),
            Ok(ClientMessage::ViewerStats(_))
        ));
    }
}
