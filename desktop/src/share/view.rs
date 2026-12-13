//! Знімок стану демонстрації для UI: звичайні дані без Slint-типів вікна,
//! щоб контролер можна було тестувати без графічного середовища.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Idle,
    SelectingSource,
    Preparing,
    Preview,
    Live,
    Paused,
    Stopping,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareView {
    pub stage: Stage,
    /// Чи може платформа захоплювати екран узагалі.
    pub available: bool,
    /// Короткий статус доступності для головного екрана.
    pub availability: String,
    pub audio_available: bool,
    /// Чому звук недоступний (порожньо, якщо доступний).
    pub audio_reason: String,
    /// Нове значення перемикача звуку; `Some` лише при відкритті налаштувань.
    pub audio_on: Option<bool>,
    /// Фактичне джерело, наприклад «Весь екран · 1920×1080».
    pub source: String,
    /// «Системний звук: увімкнено» тощо.
    pub audio_status: String,
    /// «1920×1080 · 30 кадр/с».
    pub stats: String,
    /// Скільком учням браузер фактично отримує медіа.
    pub viewers: usize,
    pub can_pause: bool,
    pub error_title: String,
    pub error_text: String,
}
