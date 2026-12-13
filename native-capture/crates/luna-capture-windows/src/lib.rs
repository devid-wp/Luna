//! Нативный backend Windows: видео — Windows Graphics Capture + Direct3D 11,
//! звук — WASAPI loopback. Домен часов — `ClockDomain::WindowsQpc`.
//!
//! Крейт собирается на любой ОС; Windows-код под `cfg(windows)`, переносимая
//! арифметика — в [`convert`].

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
