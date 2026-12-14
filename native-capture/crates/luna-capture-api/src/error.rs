use thiserror::Error;

/// Помилки захоплення. Варіанти розділено так, щоб UI міг показати зрозуміле
/// повідомлення (скасування користувачем ≠ відсутність порталу ≠ збій звуку).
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
    /// Аудіопотік виявився підключеним не до монітора пристрою виведення
    /// (наприклад, до мікрофона). Захоплення зупиняється — підміну заборонено.
    #[error("аудіопотік підключено не до системного звуку: {0}")]
    AudioSourceMismatch(String),
    #[error("помилка backend: {0}")]
    Backend(String),
}

pub type Result<T> = std::result::Result<T, CaptureError>;
