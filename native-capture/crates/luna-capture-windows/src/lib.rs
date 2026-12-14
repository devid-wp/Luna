//! Нативний backend Windows: відео — Windows Graphics Capture + Direct3D 11,
//! звук — WASAPI loopback. Домен годинника — `ClockDomain::WindowsQpc`.
//!
//! Крейт збирається на будь-якій ОС; Windows-код під `cfg(windows)`, переносна
//! арифметика — у [`convert`].

pub mod convert;

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod clock;
#[cfg(windows)]
mod video;

#[cfg(windows)]
mod backend;
#[cfg(windows)]
pub use backend::{WindowsBackend, WindowsOptions, WindowsTarget};
#[cfg(windows)]
pub use clock::now_ns as clock_now_ns;
