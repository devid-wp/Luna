//! Усі тексти, які Rust-код передає в інтерфейс учителя. Мова — лише українська.
//!
//! Тексти самого вікна живуть у `ui/main.slint`; сторінки учня — у `clients/web`.
//! Тест `language_tests.rs` перевіряє всі три джерела, тож англійське чи російське
//! слово тут не пройде `cargo test`.

use luna_capture_api::SourceKind;

// ---- заняття ----

pub const SESSION_START_FAILED: &str =
    "Не вдалося запустити заняття. Перевірте, чи не блокує мережу брандмауер, і спробуйте ще раз.";

// ---- пристрої учасників ----

pub const OS_UNKNOWN: &str = "Невідома ОС";
pub const BROWSER_UNKNOWN: &str = "Невідомий браузер";

// ---- демонстрація: доступність ----

pub const CAPTURE_UNAVAILABLE: &str = "Захоплення екрана на цій платформі поки недоступне.";
pub const AUDIO_UNAVAILABLE: &str = "Захоплення системного звуку на цій платформі недоступне.";
const CAP_SCREEN: &str = "весь екран";
const CAP_WINDOW: &str = "вікно";
const CAP_AUDIO: &str = "системний звук";

pub fn availability(monitor: bool, window: bool, audio: bool) -> String {
    let mut parts = Vec::new();
    if monitor {
        parts.push(CAP_SCREEN);
    }
    if window {
        parts.push(CAP_WINDOW);
    }
    if audio {
        parts.push(CAP_AUDIO);
    }
    format!("Доступно: {}.", parts.join(", "))
}

// ---- демонстрація: стан ----

pub const AUDIO_ON: &str = "Системний звук: увімкнено";
pub const AUDIO_OFF: &str = "Системний звук: вимкнено";
pub const AUDIO_LOST: &str = "Системний звук: втрачено (пристрій виводу зник)";

pub fn source_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Monitor => "Весь екран",
        SourceKind::Window => "Вікно",
        _ => SOURCE_GENERIC,
    }
}

pub const SOURCE_GENERIC: &str = "Джерело";

pub fn source_with_size(name: &str, size: Option<(u32, u32)>) -> String {
    match size {
        Some((w, h)) => format!("{name} · {w}×{h}"),
        None => name.to_owned(),
    }
}

pub fn stats(width: u32, height: u32, fps: f64) -> String {
    format!("{width}×{height} · {fps:.0} кадр/с")
}

// ---- демонстрація: помилки ----

pub const ERR_CANCELLED_TITLE: &str = "Вибір скасовано";
pub const ERR_CANCELLED_TEXT: &str = "Ви не обрали екран чи вікно, тож демонстрацію не розпочато.";
pub const ERR_SOURCE_UNAVAILABLE_TITLE: &str = "Джерело недоступне";
pub const ERR_SOURCE_UNAVAILABLE_TEXT: &str = "Не вдалося отримати екран або вікно. Перевірте, чи працює системний сервіс захоплення екрана, і спробуйте ще раз.";
pub const ERR_PERMISSION_TITLE: &str = "Доступ заборонено";
pub const ERR_PERMISSION_TEXT: &str = "Система не дозволила захоплення екрана. Дозвольте його в налаштуваннях системи й спробуйте ще раз.";
pub const ERR_AUDIO_TITLE: &str = "Системний звук недоступний";
pub const ERR_AUDIO_TEXT: &str = "Пристрій виводу звуку недоступний, тож системний звук захопити нічим. Можна почати демонстрацію без звуку.";
pub const ERR_SOURCE_LOST_TITLE: &str = "Джерело зникло";
pub const ERR_SOURCE_LOST_TEXT: &str =
    "Вікно або екран, який ви демонстрували, перестав існувати або показ зупинено в системі.";
pub const ERR_CAPTURE_TITLE: &str = "Помилка захоплення";
pub const ERR_CAPTURE_TEXT: &str =
    "Під час захоплення сталася помилка. Спробуйте розпочати демонстрацію ще раз.";
