//! Домен `WindowsQpc`: `QueryPerformanceCounter` у наносекундах.

use std::sync::OnceLock;

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::convert::qpc_to_ns;

fn freq() -> i64 {
    static F: OnceLock<i64> = OnceLock::new();
    *F.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: f — коректний локальний вказівник; на Windows XP+ виклик не падає.
        let _ = unsafe { QueryPerformanceFrequency(&mut f) };
        f.max(1)
    })
}

/// Поточний час домену сесії.
pub fn now_ns() -> i64 {
    let mut c = 0i64;
    // SAFETY: c — коректний локальний вказівник.
    let _ = unsafe { QueryPerformanceCounter(&mut c) };
    qpc_to_ns(c, freq())
}
