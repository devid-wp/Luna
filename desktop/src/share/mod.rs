//! Демонстрація екрана вчителя.
//!
//! Шари (залежності йдуть лише згори вниз):
//!
//! * `controller` — єдина точка входу для UI: дії користувача, життєвий цикл
//!   `CaptureSession`, фонові задачі. Slint-колбеки лише викликають його методи;
//! * `state` — чиста модель станів і дозволених переходів (без ОС і без UI);
//! * `error` — відображення помилок захоплення на зрозумілі повідомлення;
//! * `provider` — платформений `CaptureBackend` (Linux / Windows / заглушка);
//! * `pump` — читання кадрів і звуку з сесії та передача в [`MediaSink`];
//! * `preview` — перетворення реального кадру на зображення для Slint.
//!
//! Передачу учням виконує `luna-media`: контролер лише повідомляє [`Broadcast`]
//! про переходи («почати», «звук зник», «джерело зникло», «завершити»), а кадри
//! й звук ідуть туди ж через [`MediaSink`].

mod controller;
mod error;
mod preview;
mod provider;
mod pump;
mod state;
mod ui;
mod view;

pub use controller::ShareController;
pub use provider::platform as platform_provider;
pub use ui::{bind, publisher};
