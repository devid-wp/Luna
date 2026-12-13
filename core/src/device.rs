//! Визначення типу пристрою, ОС і браузера.
//!
//! Джерело — заголовок `User-Agent` WebSocket-запиту (його надсилає клієнт,
//! тож він **не є перевіреною ідентичністю**: лише підказка для вчителя) та
//! необов'язкові підказки клієнта. Сирий рядок не зберігається: з нього
//! витягуються лише назви з фіксованого переліку. Моделі пристрою й версій
//! ми не визначаємо навмисно.

use luna_protocol::{Browser, ClientHints, DeviceType, OperatingSystem};

/// Максимальна кількість байтів User-Agent, яку ми взагалі розбираємо.
const MAX_UA_BYTES: usize = 512;

/// Нормалізовані відомості про пристрій учасника.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub device_type: DeviceType,
    pub operating_system: OperatingSystem,
    pub browser: Browser,
}

impl DeviceInfo {
    /// Розбирає `User-Agent` і обережно враховує підказки клієнта.
    pub fn detect(user_agent: Option<&str>, hints: Option<ClientHints>) -> Self {
        let mut info = user_agent.map(from_user_agent).unwrap_or_default();
        if let Some(hints) = hints {
            info.apply_hint(hints.device_type);
        }
        info
    }

    /// Підказка клієнта може лише *доповнити* відомості, але не суперечити UA:
    /// - якщо UA нічого не сказав про тип — приймаємо `phone`/`tablet`;
    /// - iPadOS Safari видає себе за Mac, тож `tablet` + macOS → iPad.
    ///
    /// Підказка `desktop` ігнорується (нічого не додає й не змінює).
    fn apply_hint(&mut self, hint: DeviceType) {
        if !matches!(hint, DeviceType::Phone | DeviceType::Tablet) {
            return;
        }
        match self.device_type {
            DeviceType::Unknown => self.device_type = hint,
            DeviceType::Desktop
                if hint == DeviceType::Tablet
                    && self.operating_system == OperatingSystem::MacOs
                    && self.browser == Browser::Safari =>
            {
                self.device_type = DeviceType::Tablet;
                self.operating_system = OperatingSystem::Ios;
            }
            _ => {}
        }
    }
}

fn from_user_agent(ua: &str) -> DeviceInfo {
    let ua = truncate(ua, MAX_UA_BYTES);
    let operating_system = detect_os(ua);
    DeviceInfo {
        device_type: detect_device_type(ua, operating_system),
        operating_system,
        browser: detect_browser(ua),
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn detect_os(ua: &str) -> OperatingSystem {
    // Порядок важливий: UA iPhone містить «Mac OS X», UA Android — «Linux»,
    // UA Chromebook — «X11; CrOS».
    if ua.contains("Android") {
        OperatingSystem::Android
    } else if ua.contains("iPhone") || ua.contains("iPad") || ua.contains("iPod") {
        OperatingSystem::Ios
    } else if ua.contains("CrOS") {
        OperatingSystem::ChromeOs
    } else if ua.contains("Windows") {
        OperatingSystem::Windows
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        OperatingSystem::MacOs
    } else if ua.contains("Linux") || ua.contains("X11") {
        OperatingSystem::Linux
    } else {
        OperatingSystem::Unknown
    }
}

fn detect_device_type(ua: &str, os: OperatingSystem) -> DeviceType {
    match os {
        OperatingSystem::Ios if ua.contains("iPad") => DeviceType::Tablet,
        OperatingSystem::Ios => DeviceType::Phone,
        // Android-планшети не містять токена «Mobile».
        OperatingSystem::Android if ua.contains("Mobile") => DeviceType::Phone,
        OperatingSystem::Android => DeviceType::Tablet,
        OperatingSystem::Windows
        | OperatingSystem::MacOs
        | OperatingSystem::Linux
        | OperatingSystem::ChromeOs => DeviceType::Desktop,
        OperatingSystem::Unknown => DeviceType::Unknown,
    }
}

fn detect_browser(ua: &str) -> Browser {
    // Порядок важливий: майже всі браузери називають себе «Chrome» і «Safari».
    if ua.contains("Edg/") || ua.contains("EdgA/") || ua.contains("EdgiOS/") {
        Browser::Edge
    } else if ua.contains("OPR/") || ua.contains("OPT/") || ua.contains("Opera") {
        Browser::Opera
    } else if ua.contains("SamsungBrowser/") {
        Browser::SamsungInternet
    } else if ua.contains("Firefox/") || ua.contains("FxiOS/") {
        Browser::Firefox
    } else if ua.contains("Chrome/") || ua.contains("CriOS/") || ua.contains("Chromium/") {
        Browser::Chrome
    } else if ua.contains("Safari/") {
        Browser::Safari
    } else {
        Browser::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(ua: &str) -> (DeviceType, OperatingSystem, Browser) {
        let d = DeviceInfo::detect(Some(ua), None);
        (d.device_type, d.operating_system, d.browser)
    }

    #[test]
    fn android_phone_chrome() {
        let ua = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";
        assert_eq!(
            detect(ua),
            (DeviceType::Phone, OperatingSystem::Android, Browser::Chrome)
        );
    }

    #[test]
    fn android_tablet_has_no_mobile_token() {
        let ua = "Mozilla/5.0 (Linux; Android 13; SM-X700) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
        assert_eq!(
            detect(ua),
            (
                DeviceType::Tablet,
                OperatingSystem::Android,
                Browser::Chrome
            )
        );
    }

    #[test]
    fn samsung_internet() {
        let ua = "Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/24.0 Chrome/117.0.0.0 Mobile Safari/537.36";
        assert_eq!(
            detect(ua),
            (
                DeviceType::Phone,
                OperatingSystem::Android,
                Browser::SamsungInternet
            )
        );
    }

    #[test]
    fn iphone_safari_is_ios_not_macos() {
        let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";
        assert_eq!(
            detect(ua),
            (DeviceType::Phone, OperatingSystem::Ios, Browser::Safari)
        );
    }

    #[test]
    fn iphone_chrome_and_firefox() {
        let chrome = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/126.0.0.0 Mobile/15E148 Safari/604.1";
        assert_eq!(detect(chrome).2, Browser::Chrome);
        let firefox = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/127.0 Mobile/15E148 Safari/605.1.15";
        assert_eq!(detect(firefox).2, Browser::Firefox);
    }

    #[test]
    fn ipad_is_tablet() {
        let ua = "Mozilla/5.0 (iPad; CPU OS 16_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.6 Mobile/15E148 Safari/604.1";
        assert_eq!(
            detect(ua),
            (DeviceType::Tablet, OperatingSystem::Ios, Browser::Safari)
        );
    }

    #[test]
    fn desktop_browsers() {
        let win_edge = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0";
        assert_eq!(
            detect(win_edge),
            (DeviceType::Desktop, OperatingSystem::Windows, Browser::Edge)
        );
        let mac_safari = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15";
        assert_eq!(
            detect(mac_safari),
            (DeviceType::Desktop, OperatingSystem::MacOs, Browser::Safari)
        );
        let linux_ff = "Mozilla/5.0 (X11; Linux x86_64; rv:127.0) Gecko/20100101 Firefox/127.0";
        assert_eq!(
            detect(linux_ff),
            (
                DeviceType::Desktop,
                OperatingSystem::Linux,
                Browser::Firefox
            )
        );
        let opera = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 OPR/111.0.0.0";
        assert_eq!(detect(opera).2, Browser::Opera);
        let chromebook = "Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
        assert_eq!(
            detect(chromebook),
            (
                DeviceType::Desktop,
                OperatingSystem::ChromeOs,
                Browser::Chrome
            )
        );
    }

    #[test]
    fn garbage_and_missing_user_agent_are_unknown() {
        let unknown = DeviceInfo::default();
        assert_eq!(DeviceInfo::detect(None, None), unknown);
        assert_eq!(DeviceInfo::detect(Some(""), None), unknown);
        assert_eq!(DeviceInfo::detect(Some("curl/8.0"), None), unknown);
        assert_eq!(DeviceInfo::detect(Some("\u{0}\u{1}���"), None), unknown);
    }

    #[test]
    fn huge_user_agent_is_truncated_safely() {
        // Токен після ліміту не повинен впливати; різання посеред символу не панікує.
        let ua = format!("{}{}", "є".repeat(400), " Android Chrome/1");
        assert_eq!(DeviceInfo::detect(Some(&ua), None), DeviceInfo::default());
    }

    fn hint(t: DeviceType) -> Option<ClientHints> {
        Some(ClientHints { device_type: t })
    }

    #[test]
    fn hint_fills_unknown_type_only() {
        let d = DeviceInfo::detect(Some("curl/8.0"), hint(DeviceType::Phone));
        assert_eq!(d.device_type, DeviceType::Phone);
    }

    #[test]
    fn hint_cannot_override_user_agent() {
        let win = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
        let d = DeviceInfo::detect(Some(win), hint(DeviceType::Phone));
        assert_eq!(d.device_type, DeviceType::Desktop);
        assert_eq!(d.operating_system, OperatingSystem::Windows);
    }

    #[test]
    fn ipados_masquerading_as_mac_is_recognised_via_hint() {
        let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15";
        let d = DeviceInfo::detect(Some(ua), hint(DeviceType::Tablet));
        assert_eq!(d.device_type, DeviceType::Tablet);
        assert_eq!(d.operating_system, OperatingSystem::Ios);
        // Без підказки це звичайний Mac.
        assert_eq!(
            DeviceInfo::detect(Some(ua), None).device_type,
            DeviceType::Desktop
        );
        // Chrome на Windows не може стати iPad через підказку.
        let win = "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
        assert_eq!(
            DeviceInfo::detect(Some(win), hint(DeviceType::Tablet)).device_type,
            DeviceType::Desktop
        );
    }
}
