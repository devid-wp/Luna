//! Платформенно-нейтральный контракт захвата экрана и системного звука Luna.
//!
//! Крейт не зависит от ОС. Каждая платформа реализует [`CaptureBackend`] в
//! своём крейте (`luna-capture-linux`, позже `-windows`, `-macos`) и отдаёт
//! единые [`VideoFrame`] / [`AudioChunk`] с временными метками в одном
//! часовом домене ([`ClockDomain`]). Обработка, кодирование, синхронизация и
//! передача работают только с типами этого крейта.
//!
//! Намеренно **нет** `AudioRequest::Microphone`: системный звук нельзя
//! подменить микрофоном на уровне типов.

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
