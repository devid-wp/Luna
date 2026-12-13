use thiserror::Error;

/// Ошибки захвата. Варианты разделены так, чтобы UI мог показать понятное
/// сообщение (отмена пользователем ≠ отсутствие портала ≠ сбой звука).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CaptureError {
    #[error("платформа або функція не підтримується: {0}")]
    Unsupported(String),
    #[error("користувач скасував вибір джерела")]
    Cancelled,
    #[error("доступ до захоплення заборонено: {0}")]
    PermissionDenied(String),
    #[error("системний сервіс недоступний: {0}")]
    ServiceUnavailable(String),
    #[error("немає пристрою виведення звуку (sink): системний звук захопити нічим")]
    NoAudioSink,
    /// Звуковой поток оказался подключён не к монитору устройства вывода
    /// (например, к микрофону). Захват останавливается — подмена запрещена.
    #[error("аудіопотік підключено не до системного звуку: {0}")]
    AudioSourceMismatch(String),
    #[error("помилка backend: {0}")]
    Backend(String),
}

pub type Result<T> = std::result::Result<T, CaptureError>;
