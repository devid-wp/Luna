//! Токен доступу учнів до заняття.
//!
//! * 128 біт із системного генератора випадкових чисел (CSPRNG ОС через `getrandom`);
//! * створюється разом із заняттям і живе лише в пам'яті;
//! * після завершення заняття стирається (вміст пам'яті затирається нулями);
//! * порівнюється за сталий час;
//! * `Debug` ніколи не показує значення — токен не потрапляє в журнали.

use zeroize::Zeroizing;

/// Довжина токена в байтах (128 біт).
const TOKEN_BYTES: usize = 16;

/// Секрет заняття. Значення доступне лише через [`AccessToken::expose`].
#[derive(Clone)]
pub struct AccessToken(Zeroizing<String>);

impl AccessToken {
    /// Новий випадковий токен (32 шістнадцяткові символи).
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = Zeroizing::new([0u8; TOKEN_BYTES]);
        getrandom::fill(bytes.as_mut())?;
        let mut text = Zeroizing::new(String::with_capacity(TOKEN_BYTES * 2));
        for b in bytes.iter() {
            text.push(char::from(HEX[usize::from(b >> 4)]));
            text.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
        Ok(Self(text))
    }

    /// Значення для посилання учня. Не журналюйте його.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Порівняння за сталий час (не залежить від того, де саме відрізняються рядки).
    pub fn matches(&self, candidate: &str) -> bool {
        constant_time_eq(self.0.as_bytes(), candidate.as_bytes())
    }
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessToken(<приховано>)")
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    // Довжина токена відома й однакова, тож її розкриття нічого не дає.
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_hex_and_unique() {
        let a = AccessToken::generate().unwrap();
        let b = AccessToken::generate().unwrap();
        assert_eq!(a.expose().len(), 32);
        assert!(a.expose().bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a.expose(), b.expose());
    }

    #[test]
    fn matching_is_exact() {
        let t = AccessToken::generate().unwrap();
        let value = t.expose().to_owned();
        assert!(t.matches(&value));
        assert!(!t.matches(""));
        assert!(!t.matches(&value[..31]));
        let mut other = value.clone().into_bytes();
        other[31] = if other[31] == b'0' { b'1' } else { b'0' };
        assert!(!t.matches(std::str::from_utf8(&other).unwrap()));
    }

    #[test]
    fn debug_never_shows_the_value() {
        let t = AccessToken::generate().unwrap();
        assert!(!format!("{t:?}").contains(t.expose()));
    }
}
