//! Вміст QR-коду для підключення до Wi-Fi (формат, який розуміють камери
//! Android 10+ і iOS 11+): `WIFI:T:WPA;S:<SSID>;P:<пароль>;;`.

/// Екранує `\`, `;`, `,`, `:` і `"` зворотною скісною рискою (вимога формату).
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if matches!(c, '\\' | ';' | ',' | ':' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Рядок для QR-коду мережі з паролем WPA/WPA2.
pub fn payload(ssid: &str, password: &str) -> String {
    format!("WIFI:T:WPA;S:{};P:{};;", escape(ssid), escape(password))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_network() {
        assert_eq!(
            payload("Luna-Classroom", "kq7m-Xr4p-T9vh"),
            "WIFI:T:WPA;S:Luna-Classroom;P:kq7m-Xr4p-T9vh;;"
        );
    }

    #[test]
    fn special_characters_are_escaped() {
        assert_eq!(escape(r#"a;b,c:d\e"f"#), r#"a\;b\,c\:d\\e\"f"#);
        assert_eq!(
            payload("Клас 7-Б; фізика", "p:w;d"),
            r"WIFI:T:WPA;S:Клас 7-Б\; фізика;P:p\:w\;d;;"
        );
    }
}
