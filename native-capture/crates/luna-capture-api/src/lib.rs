//! Платформено-нейтральний контракт захоплення екрана й системного звуку Luna.
//!
//! Крейт не залежить від ОС. Кожна платформа реалізує [`CaptureBackend`] у
//! власному крейті (`luna-capture-linux`, `-windows`, згодом `-macos`) і віддає
//! однакові [`VideoFrame`] / [`AudioChunk`] з часовими мітками в одному
//! часовому домені ([`ClockDomain`]). Обробка, кодування, синхронізація й
//! передавання працюють лише з типами цього крейта.
//!
//! Навмисно **немає** `AudioRequest::Microphone`: системний звук неможливо
//! підмінити мікрофоном на рівні типів.

mod backend;
mod diagnostics;
mod error;
mod media;
mod time;

pub use backend::*;
pub use diagnostics::*;
pub use error::*;
pub use media::*;
pub use time::*;
