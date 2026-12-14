//! Усі тексти, які Rust-код передає в інтерфейс учителя. Мова — лише українська.
//!
//! Тексти самого вікна живуть у `ui/main.slint`; сторінки учня — у `clients/web`.
//! Тест `language_tests.rs` перевіряє всі три джерела, тож англійське чи російське
//! слово тут не пройде `cargo test`.

use luna_capture_api::SourceKind;

// ---- командний рядок ----

pub fn version(number: &str) -> String {
    format!("Luna {number}")
}

/// Назва команди й параметри — технічні ідентифікатори, тому підставляються.
const CMD: &str = "luna";
const ARG_VERSION: &str = "--version";
const ARG_HELP: &str = "--help";

pub fn help() -> String {
    format!(
        "Використання: {CMD} [{ARG_VERSION} | {ARG_HELP}]

Без параметрів відкриває вікно Luna.
  {ARG_VERSION}  показати версію й завершити роботу
  {ARG_HELP}     показати цю довідку й завершити роботу"
    )
}

pub fn unknown_argument(arg: &str) -> String {
    format!("Невідомий параметр «{arg}». Довідка: {CMD} {ARG_HELP}")
}

// ---- заняття ----

pub const SESSION_START_FAILED: &str = "Не вдалося запустити заняття.";

/// Замість адреси, коли комп’ютер не підключено до жодної мережі.
pub const NO_ADDRESS: &str = "Немає підключення до мережі";

// ---- мережа заняття (власна точка доступу) ----

pub const NET_CHECKING: &str = "Перевірка Wi-Fi адаптера…";
pub const NET_CREATING: &str = "Створення локальної мережі…";
pub const NET_NO_AP: &str = "Wi-Fi адаптер не підтримує точку доступу";
pub const NET_ADMIN: &str = "Потрібен дозвіл адміністратора";
pub const NET_FAILED: &str = "Не вдалося створити мережу";
pub const NET_STOPPING: &str = "Вимкнення мережі заняття…";
pub const NET_LOST: &str = "Мережа заняття зникла (Wi-Fi адаптер вимкнено або він перестав працювати як точка доступу), тож заняття завершено. Створіть мережу знову.";

/// Попередження перед створенням мережі, якщо адаптер зараз підключено.
pub fn net_confirm(current: &str) -> String {
    format!(
        "Зараз Wi-Fi підключено до мережі «{current}». На час заняття це підключення буде перервано (інтернет на цьому комп’ютері через Wi-Fi стане недоступним), а після завершення заняття Luna спробує його відновити."
    )
}

/// Підсумок після завершення заняття з власною мережею.
pub fn net_restored(previous: Option<bool>) -> &'static str {
    match previous {
        None => "",
        Some(true) => "Мережу заняття вимкнено, попереднє підключення Wi-Fi відновлено.",
        Some(false) => {
            "Не вдалося підтвердити вимкнення точки доступу або відновлення Wi-Fi. Перевірте параметри мережі вручну."
        }
    }
}

/// Заголовок і пояснення помилки створення мережі.
pub fn net_error(error: &luna_network::NetworkError) -> (&'static str, &'static str) {
    use luna_network::NetworkError as E;
    match error {
        E::UnsupportedAdapter(_) => (
            NET_NO_AP,
            "Цей адаптер не вміє створювати мережу. Скористайтеся наявною Wi-Fi мережею або роутером: створіть заняття в поточній мережі.",
        ),
        E::PermissionDenied if !cfg!(windows) => (
            NET_ADMIN,
            "Система не дозволила створити мережу. Підтвердьте дію паролем адміністратора, коли система попросить, або попросіть адміністратора дозволити Luna створювати мережу (це можна зробити під час встановлення Luna).",
        ),
        E::NoWifiAdapter => (NET_FAILED, "Не знайдено Wi-Fi адаптера."),
        E::WifiDisabled => (
            NET_FAILED,
            "Wi-Fi вимкнено. Увімкніть Wi-Fi і спробуйте ще раз.",
        ),
        E::ServiceUnavailable(_) => (
            NET_FAILED,
            "Системна служба керування мережею не відповідає. Перезапустіть комп’ютер і спробуйте ще раз.",
        ),
        E::HelperNotInstalled => (
            NET_ADMIN,
            "Для власної мережі заняття потрібен системний помічник Luna, встановлений адміністратором. Його встановлюють один раз скриптом з архіву Luna (інструкція в архіві, розділ «Системний помічник мережі»). Заняття в поточній мережі працює без нього.",
        ),
        E::ComponentMissing(_) => (
            NET_FAILED,
            "Бракує складника Luna для створення мережі. Перевстановіть Luna з повного архіву.",
        ),
        E::AddressConflict => (
            NET_FAILED,
            "Усі адреси, які Luna використовує для мережі заняття, вже зайняті іншими мережами цього комп’ютера (наприклад, віртуальними приватними мережами). Вимкніть їх і спробуйте ще раз.",
        ),
        E::AdapterBusy => (
            NET_FAILED,
            "Адаптер зайнятий або підключення змінилося. Перевірте мережу й повторіть спробу.",
        ),
        E::UnsupportedPlatform if cfg!(target_os = "macos") => (
            NET_FAILED,
            "На macOS відкрийте «Системні параметри» → «Загальні» → «Спільний доступ» → «Спільний інтернет» і виберіть Wi-Fi, якщо система дозволяє. Потім створіть заняття в поточній мережі.",
        ),
        E::AddressConfigurationFailed(_) => (
            NET_FAILED,
            "Не вдалося визначити адресу точки доступу. Виберіть поточну мережу.",
        ),
        E::DhcpStartFailed(_) => (
            NET_FAILED,
            "Не вдалося запустити службу видачі адрес. Перевірте, чи порт не зайнятий іншою службою.",
        ),
        E::PortUnavailable(_) => (NET_FAILED, "Порт зайнятий іншою службою."),
        E::FirewallBlocked => (NET_FAILED, "Брандмауер заблокував підключення."),
        E::NetworkLost => (NET_FAILED, NET_LOST),
        E::CleanupFailed(_) => (
            NET_FAILED,
            "Не вдалося відновити попередні параметри мережі. Перевірте налаштування системи.",
        ),
        E::Timeout => (
            NET_FAILED,
            "Служба мережі не відповіла вчасно. Повторіть спробу або виберіть поточну мережу.",
        ),
        E::Cancelled => (
            "Запуск скасовано",
            "Можна почати заняття в поточній мережі.",
        ),
        E::PermissionDenied => (
            NET_ADMIN,
            "Windows не надала дозвіл на мобільну точку доступу. Перевірте дозволи пакета або створіть заняття в поточній мережі.",
        ),
        E::UnsupportedPlatform => (
            NET_FAILED,
            "На цій системі створення мережі поки не підтримується. Скористайтеся наявною Wi-Fi мережею.",
        ),
        E::AccessPointStartFailed(_) => (
            NET_FAILED,
            "Адаптер не запустив мережу. Спробуйте ще раз або скористайтеся наявною Wi-Fi мережею.",
        ),
    }
}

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

/// Десятковий дріб українською — з комою.
fn decimal(v: f64, digits: usize) -> String {
    format!("{v:.digits$}").replace('.', ",")
}

/// Рядок під час трансляції: захоплення, що отримують учні, і що реально показують браузери.
pub fn live_stats(
    capture_fps: f64,
    sent_fps: f64,
    size: Option<(u32, u32)>,
    kbps: f64,
    students_fps: Option<f64>,
) -> String {
    let mut text = format!(
        "Захоплення {capture_fps:.0} кадр/с · учням {sent_fps:.0} кадр/с, {} Мбіт/с",
        decimal(kbps / 1000.0, 1)
    );
    if let Some((w, h)) = size {
        text = format!("{text}, {w}×{h}");
    }
    if let Some(fps) = students_fps {
        text = format!("{text} · показ у браузерах {fps:.0} кадр/с");
    }
    text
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

#[cfg(test)]
mod network_tests {
    use super::*;
    use luna_network::NetworkError as E;

    #[test]
    fn network_errors_have_required_titles_and_never_show_details() {
        let cases = [
            (E::UnsupportedAdapter("wlp1s0".into()), NET_NO_AP),
            (E::PermissionDenied, NET_ADMIN),
            (E::HelperNotInstalled, NET_ADMIN),
            (E::ComponentMissing("secret-detail".into()), NET_FAILED),
            (E::AddressConflict, NET_FAILED),
            (E::AdapterBusy, NET_FAILED),
            (E::NoWifiAdapter, NET_FAILED),
            (E::WifiDisabled, NET_FAILED),
            (E::ServiceUnavailable("secret-detail".into()), NET_FAILED),
            (
                E::AccessPointStartFailed("secret-detail".into()),
                NET_FAILED,
            ),
            (E::UnsupportedPlatform, NET_FAILED),
        ];
        for (error, title) in cases {
            let (t, text) = net_error(&error);
            assert_eq!(t, title, "{error:?}");
            assert!(!text.is_empty());
            // Технічні подробиці (можуть містити налаштування) не потрапляють у вікно.
            assert!(!text.contains("secret-detail"));
        }
        assert_eq!(NET_NO_AP, "Wi-Fi адаптер не підтримує точку доступу");
        assert_eq!(NET_ADMIN, "Потрібен дозвіл адміністратора");
        assert_eq!(NET_FAILED, "Не вдалося створити мережу");
    }

    #[test]
    fn confirm_and_restore_texts() {
        assert!(net_confirm("Дім").contains("«Дім»"));
        assert_eq!(net_restored(None), "");
        assert!(net_restored(Some(true)).contains("відновлено"));
        assert!(net_restored(Some(false)).contains("вручну"));
    }
}
