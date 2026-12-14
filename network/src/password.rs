//! Пароль мережі заняття (WPA2-PSK).
//!
//! Для кожної точки доступу генерується новий випадковий пароль із системного
//! генератора випадкових чисел (CSPRNG ОС через `getrandom`). У вихідному коді
//! паролів немає. Пароль живе лише в пам'яті на час заняття (`Zeroizing` —
//! після завершення пам'ять затирається) і ніколи не журналюється.

use zeroize::Zeroizing;

/// Алфавіт: великі латинські літери й цифри без схожих (0/O, 1/I/L) і без
/// символів, які треба екранувати в QR Wi-Fi (`\ ; , : "`). 31 символ.
const SYMBOL_SET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
/// Груп по 4 символи: 16 символів × log2(31) ≈ 79 біт ентропії.
const GROUPS: usize = 4;
const GROUP_LEN: usize = 4;

/// Новий випадковий пароль, наприклад `K7QM-2XRP-T9VH-4ANC`.
pub fn generate() -> Result<Zeroizing<String>, getrandom::Error> {
    let total = GROUPS * GROUP_LEN;
    let mut out = Zeroizing::new(String::with_capacity(total + GROUPS - 1));
    let mut chosen = 0;
    let mut pool = Zeroizing::new([0u8; 32]);
    while chosen < total {
        getrandom::fill(pool.as_mut())?;
        for b in pool.iter() {
            // Відкидання значень ≥ 31 дає рівномірний розподіл без зміщення.
            let v = usize::from(b & 0x1f);
            if v >= SYMBOL_SET.len() {
                continue;
            }
            if chosen > 0 && chosen % GROUP_LEN == 0 {
                out.push('-');
            }
            out.push(char::from(SYMBOL_SET[v]));
            chosen += 1;
            if chosen == total {
                break;
            }
        }
    }
    debug_assert!(is_valid(&out));
    Ok(out)
}

/// Чи підходить рядок як пароль WPA2 (8–63 друкованих ASCII-символи).
pub fn is_valid(p: &str) -> bool {
    (8..=63).contains(&p.len()) && p.bytes().all(|b| (0x20..0x7f).contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_passwords_are_valid_random_and_need_no_qr_escaping() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert_ne!(*a, *b);
        for p in [&a, &b] {
            assert!(is_valid(p));
            assert_eq!(p.len(), GROUPS * GROUP_LEN + GROUPS - 1);
            assert_eq!(crate::wifi_qr::escape(p), p.as_str());
            assert!(
                p.split('-')
                    .all(|g| g.len() == GROUP_LEN && g.bytes().all(|c| SYMBOL_SET.contains(&c)))
            );
        }
    }

    #[test]
    fn symbol_set_is_distinct_and_safe() {
        let mut set = SYMBOL_SET.to_vec();
        set.sort_unstable();
        set.dedup();
        assert_eq!(set.len(), SYMBOL_SET.len());
        assert!(!SYMBOL_SET.iter().any(|c| br#"\;,:"0O1IL-"#.contains(c)));
    }

    #[test]
    fn all_symbols_appear_over_many_passwords() {
        let mut seen = [false; 256];
        for _ in 0..200 {
            for c in generate().unwrap().bytes() {
                seen[usize::from(c)] = true;
            }
        }
        assert!(SYMBOL_SET.iter().all(|&c| seen[usize::from(c)]));
    }

    #[test]
    fn wpa_length_limits() {
        assert!(!is_valid("short"));
        assert!(is_valid("12345678"));
        assert!(!is_valid(&"x".repeat(64)));
        assert!(!is_valid("пароль-кирилицею"));
    }
}
