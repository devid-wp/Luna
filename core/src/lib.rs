//! Бізнес-логіка Luna: заняття та його учасники.
//!
//! Цей крейт не знає ні про HTTP, ні про GUI. Він лише зберігає стан заняття
//! і розсилає [`SessionEvent`] підписникам.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub mod access;
pub mod device;

pub use access::AccessToken;
pub use device::DeviceInfo;
pub use luna_protocol::{
    Browser, ClientHints, DeviceType, OperatingSystem, ParticipantId, ShareState,
};

use luna_protocol::SessionId;
use thiserror::Error;
use tokio::sync::broadcast;

/// Максимальна кількість учасників одного заняття.
pub const MAX_PARTICIPANTS: usize = 100;
/// Максимальна довжина імені (у символах).
pub const MAX_NAME_CHARS: usize = 40;

const EVENT_BUFFER: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Participant {
    /// Єдиний ідентифікатор учасника. Імена можуть повторюватись.
    pub id: ParticipantId,
    pub name: String,
    pub device: DeviceInfo,
}

/// Стан демонстрації екрана, спільний для вікна вчителя, сервера й браузерів учнів.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShareStatus {
    pub state: ShareState,
    /// Чи передається системний звук.
    pub audio: bool,
}

/// Помилка медіашлюзу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MediaError {
    #[error("демонстрація зараз не йде")]
    NotLive,
    #[error("пропозицію з'єднання не вдалося прийняти")]
    BadOffer,
    #[error("медіаконвеєр недоступний")]
    Unavailable,
}

pub type MediaFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Медіашлюз: створює для учня WebRTC-з'єднання з поточною демонстрацією.
/// Реалізація живе поза `core` (крейт `luna-media`), тож `core` не знає про кодеки й мережу.
pub trait MediaGateway: Send + Sync + std::fmt::Debug {
    /// Приймає SDP-пропозицію учня й повертає SDP-відповідь. Повторний виклик для
    /// того самого учасника замінює його попереднє з'єднання.
    fn answer(
        &self,
        participant: ParticipantId,
        offer_sdp: String,
    ) -> MediaFuture<'_, Result<String, MediaError>>;

    /// Закриває медіа-з'єднання учасника й звільняє ресурси.
    fn close(&self, participant: ParticipantId);

    /// Звіт браузера учасника про якість перегляду (лише для діагностики).
    fn viewer_stats(&self, _participant: ParticipantId, _stats: luna_protocol::ViewerStats) {}
}

/// Подія, що відбулась із заняттям.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Змінився стан демонстрації екрана.
    ShareChanged(ShareStatus),
    ParticipantJoined(Participant),
    ParticipantLeft(Participant),
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum JoinError {
    #[error("ім'я порожнє")]
    EmptyName,
    #[error("ім'я задовге (максимум {MAX_NAME_CHARS} символів)")]
    NameTooLong,
    #[error("ім'я містить недопустимі символи")]
    InvalidCharacters,
    #[error("досягнуто ліміт учасників ({MAX_PARTICIPANTS})")]
    SessionFull,
    #[error("заняття завершено")]
    SessionEnded,
}

#[derive(Debug, Default)]
struct State {
    participants: Vec<Participant>,
    ended: bool,
    share: ShareStatus,
    gateway: Option<Arc<dyn MediaGateway>>,
    /// Токен доступу учнів; `None` після завершення заняття (значення стерто).
    token: Option<AccessToken>,
}

#[derive(Debug)]
struct Inner {
    id: SessionId,
    state: Mutex<State>,
    events: broadcast::Sender<SessionEvent>,
    network_error: tokio::sync::watch::Sender<Option<&'static str>>,
}

/// Активне заняття. Дешево клонується; усі клони посилаються на той самий стан.
#[derive(Debug, Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

impl Session {
    /// Нове заняття з власним випадковим токеном доступу учнів.
    ///
    /// # Panics
    /// Якщо системний генератор випадкових чисел недоступний (без нього заняття
    /// не можна захистити, тож працювати далі не можна).
    pub fn new() -> Self {
        let token =
            AccessToken::generate().expect("системний генератор випадкових чисел недоступний");
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        Self {
            inner: Arc::new(Inner {
                id: SessionId::new(),
                state: Mutex::new(State {
                    token: Some(token),
                    ..State::default()
                }),
                events,
                network_error: tokio::sync::watch::channel(None).0,
            }),
        }
    }

    pub fn id(&self) -> SessionId {
        self.inner.id
    }

    /// Діагностика вчителя без передавання технічних подробиць учням.
    pub fn report_network_error(&self, message: &'static str) {
        self.inner.network_error.send_replace(Some(message));
    }

    pub fn network_errors(&self) -> tokio::sync::watch::Receiver<Option<&'static str>> {
        self.inner.network_error.subscribe()
    }

    /// Підписка на події заняття.
    pub fn subscribe(&self) -> broadcast::Receiver<SessionEvent> {
        self.inner.events.subscribe()
    }

    /// Знімок поточного списку учасників у порядку підключення.
    pub fn participants(&self) -> Vec<Participant> {
        self.state().participants.clone()
    }

    pub fn participant_count(&self) -> usize {
        self.state().participants.len()
    }

    pub fn is_ended(&self) -> bool {
        self.state().ended
    }

    /// Токен для посилання учня (QR). `None` — заняття завершено. Не журналюйте.
    pub fn access_token(&self) -> Option<AccessToken> {
        self.state().token.clone()
    }

    /// Чи дійсний токен учня: лише токен цього заняття й лише до його завершення.
    pub fn verify_token(&self, candidate: &str) -> bool {
        self.state()
            .token
            .as_ref()
            .is_some_and(|t| t.matches(candidate))
    }

    /// Поточний стан демонстрації екрана.
    pub fn share(&self) -> ShareStatus {
        self.state().share
    }

    /// Оновлює стан демонстрації й повідомляє підписників (лише якщо він змінився).
    pub fn set_share(&self, status: ShareStatus) {
        let mut state = self.state();
        if state.share == status {
            return;
        }
        state.share = status;
        let _ = self.inner.events.send(SessionEvent::ShareChanged(status));
    }

    /// Підключає медіашлюз, через який учні отримують демонстрацію.
    pub fn set_gateway(&self, gateway: Arc<dyn MediaGateway>) {
        self.state().gateway = Some(gateway);
    }

    pub fn gateway(&self) -> Option<Arc<dyn MediaGateway>> {
        self.state().gateway.clone()
    }

    /// Реєструє учасника без відомостей про пристрій.
    pub fn join(&self, name: &str) -> Result<Membership, JoinError> {
        self.join_with_device(name, DeviceInfo::default())
    }

    /// Реєструє учасника. Повернений [`Membership`] видаляє учасника при `drop`.
    ///
    /// Імена **не** унікальні: кілька учнів можуть називатись однаково,
    /// відрізняє їх лише [`Participant::id`].
    pub fn join_with_device(
        &self,
        name: &str,
        device: DeviceInfo,
    ) -> Result<Membership, JoinError> {
        let name = validate_name(name)?;
        let mut state = self.state();
        if state.ended {
            return Err(JoinError::SessionEnded);
        }
        if state.participants.len() >= MAX_PARTICIPANTS {
            return Err(JoinError::SessionFull);
        }
        let participant = Participant {
            id: ParticipantId::new(),
            name,
            device,
        };
        state.participants.push(participant.clone());
        // Помилка send означає лише відсутність підписників — це нормально.
        let _ = self
            .inner
            .events
            .send(SessionEvent::ParticipantJoined(participant.clone()));
        drop(state);
        tracing::info!(session = %self.id(), participant = %participant.id, name = %participant.name, "учасник приєднався");
        Ok(Membership {
            session: self.clone(),
            participant,
        })
    }

    /// Завершує заняття: нових учасників більше не приймає, підписники отримують
    /// [`SessionEvent::Ended`]. Повторний виклик нічого не робить.
    pub fn end(&self) {
        let mut state = self.state();
        if state.ended {
            return;
        }
        state.ended = true;
        // Токен стає недійсним, його значення затирається (Zeroizing).
        state.token = None;
        let _ = self.inner.events.send(SessionEvent::Ended);
        drop(state);
        tracing::info!(session = %self.id(), "заняття завершено");
    }

    fn leave(&self, id: ParticipantId) {
        let mut state = self.state();
        let Some(pos) = state.participants.iter().position(|p| p.id == id) else {
            return;
        };
        let participant = state.participants.remove(pos);
        let _ = self
            .inner
            .events
            .send(SessionEvent::ParticipantLeft(participant.clone()));
        drop(state);
        tracing::info!(session = %self.id(), participant = %participant.id, "учасник вийшов");
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Стан завжди узгоджений між операціями, тож отруєний м'ютекс безпечно відновити.
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Членство учасника в занятті. Коли значення знищується — учасника видалено.
#[derive(Debug)]
pub struct Membership {
    session: Session,
    participant: Participant,
}

impl Membership {
    pub fn participant(&self) -> &Participant {
        &self.participant
    }

    pub fn session(&self) -> &Session {
        &self.session
    }
}

impl Drop for Membership {
    fn drop(&mut self) {
        self.session.leave(self.participant.id);
    }
}

fn validate_name(raw: &str) -> Result<String, JoinError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(JoinError::EmptyName);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(JoinError::NameTooLong);
    }
    if name.chars().any(char::is_control) {
        return Err(JoinError::InvalidCharacters);
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_unique_per_session_and_dies_with_it() {
        let first = Session::new();
        let second = Session::new();
        let old = first.access_token().unwrap().expose().to_owned();
        let new = second.access_token().unwrap().expose().to_owned();
        assert_ne!(old, new);
        assert!(first.verify_token(&old));
        // Посилання з іншого заняття не підходить.
        assert!(!second.verify_token(&old));
        assert!(!first.verify_token(""));
        first.end();
        // Після завершення токен недійсний і більше не видається.
        assert!(!first.verify_token(&old));
        assert!(first.access_token().is_none());
        assert!(!format!("{first:?}").contains(&old));
        assert!(!format!("{second:?}").contains(&new));
    }

    #[test]
    fn share_status_is_broadcast_once_per_change() {
        let session = Session::new();
        let mut events = session.subscribe();
        let live = ShareStatus {
            state: ShareState::Live,
            audio: true,
        };
        session.set_share(live);
        session.set_share(live); // без змін — події немає
        assert_eq!(session.share(), live);
        assert_eq!(events.try_recv().unwrap(), SessionEvent::ShareChanged(live));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn join_registers_participant() {
        let session = Session::new();
        let m = session.join("  Оля ").unwrap();
        assert_eq!(m.participant().name, "Оля");
        assert_eq!(session.participant_count(), 1);
        assert_eq!(session.participants()[0].id, m.participant().id);
    }

    #[test]
    fn drop_removes_participant() {
        let session = Session::new();
        let m = session.join("Оля").unwrap();
        drop(m);
        assert_eq!(session.participant_count(), 0);
    }

    #[test]
    fn rejects_invalid_names() {
        let session = Session::new();
        assert_eq!(session.join("   ").unwrap_err(), JoinError::EmptyName);
        assert_eq!(
            session.join(&"а".repeat(MAX_NAME_CHARS + 1)).unwrap_err(),
            JoinError::NameTooLong
        );
        assert!(
            session.join("Оля\n").is_ok(),
            "кінцевий \\n обрізається trim"
        );
        assert_eq!(
            session.join("О\u{0}ля").unwrap_err(),
            JoinError::InvalidCharacters
        );
    }

    #[test]
    fn name_length_counts_chars_not_bytes() {
        let session = Session::new();
        assert!(session.join(&"є".repeat(MAX_NAME_CHARS)).is_ok());
    }

    #[test]
    fn duplicate_names_are_allowed_and_distinguished_by_id() {
        let session = Session::new();
        let a = session.join("Оля").unwrap();
        let b = session.join("Оля").unwrap();
        let c = session.join("ОЛЯ").unwrap();
        assert_eq!(session.participant_count(), 3);
        let ids = [a.participant().id, b.participant().id, c.participant().id];
        assert_ne!(ids[0], ids[1]);
        assert_ne!(ids[0], ids[2]);
        assert_ne!(ids[1], ids[2]);
    }

    #[test]
    fn leaving_removes_only_that_duplicate() {
        let session = Session::new();
        let a = session.join("Оля").unwrap();
        let b = session.join("Оля").unwrap();
        let b_id = b.participant().id;
        drop(a);
        let left = session.participants();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, b_id);
    }

    #[test]
    fn duplicates_keep_their_own_device_info() {
        let session = Session::new();
        let phone = DeviceInfo {
            device_type: DeviceType::Phone,
            operating_system: OperatingSystem::Android,
            browser: Browser::Chrome,
        };
        let desktop = DeviceInfo {
            device_type: DeviceType::Desktop,
            operating_system: OperatingSystem::Windows,
            browser: Browser::Edge,
        };
        let _a = session.join_with_device("Оля", phone).unwrap();
        let _b = session.join_with_device("Оля", desktop).unwrap();
        let list = session.participants();
        assert_eq!(list[0].device, phone);
        assert_eq!(list[1].device, desktop);
    }

    #[test]
    fn join_without_device_is_unknown() {
        let session = Session::new();
        let m = session.join("Оля").unwrap();
        assert_eq!(m.participant().device, DeviceInfo::default());
    }

    #[test]
    fn participant_limit_is_enforced() {
        let session = Session::new();
        let members: Vec<_> = (0..MAX_PARTICIPANTS)
            .map(|i| session.join(&format!("учень {i}")).unwrap())
            .collect();
        assert_eq!(session.join("зайвий").unwrap_err(), JoinError::SessionFull);
        drop(members);
        assert_eq!(session.participant_count(), 0);
    }

    #[test]
    fn ended_session_rejects_joins_and_end_is_idempotent() {
        let session = Session::new();
        let mut rx = session.subscribe();
        session.end();
        session.end();
        assert!(session.is_ended());
        assert_eq!(session.join("Оля").unwrap_err(), JoinError::SessionEnded);
        assert_eq!(rx.try_recv().unwrap(), SessionEvent::Ended);
        assert!(rx.try_recv().is_err(), "Ended має надійти лише раз");
    }

    #[test]
    fn events_are_emitted_in_order() {
        let session = Session::new();
        let mut rx = session.subscribe();
        let m = session.join("Оля").unwrap();
        let p = m.participant().clone();
        drop(m);
        assert_eq!(
            rx.try_recv().unwrap(),
            SessionEvent::ParticipantJoined(p.clone())
        );
        assert_eq!(rx.try_recv().unwrap(), SessionEvent::ParticipantLeft(p));
    }

    #[test]
    fn sessions_have_unique_ids() {
        assert_ne!(Session::new().id(), Session::new().id());
    }
}
