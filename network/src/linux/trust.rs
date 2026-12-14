//! Довіра до файлів, які виконуються з привілеями (root через pkexec або
//! можливість `cap_net_bind_service`).
//!
//! Привілейований процес запускається лише з файлу, який звичайний користувач
//! не може змінити або підмінити:
//! * шлях абсолютний, після розкриття посилань — той самий системний шлях
//!   (посилання з системної теки в домашню не приймається);
//! * файл — звичайний, власник root, без запису для групи й інших, без setuid/setgid;
//! * кожна тека від файлу до `/` — власник root, без запису для групи й інших
//!   (інакше файл можна перейменувати й підкласти інший).
//!
//! Змінні оточення тут не використовуються взагалі.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Помічник мережі заняття (DHCP, без NetworkManager — ще й точка доступу).
pub const SYSTEM_HELPER: &str = "/usr/libexec/luna/luna-net-helper";
/// hostapd: спершу встановлений разом із помічником, далі — системний.
pub const HOSTAPD_PATHS: [&str; 3] = [
    "/usr/libexec/luna/hostapd",
    "/usr/sbin/hostapd",
    "/usr/bin/hostapd",
];
/// pkexec шукаємо лише в системних теках, а не за `PATH` користувача.
pub const PKEXEC_PATHS: [&str; 2] = ["/usr/bin/pkexec", "/bin/pkexec"];

/// Чому файлу не можна довірити привілейований запуск.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Untrusted {
    #[error("{0}: файлу немає")]
    Missing(PathBuf),
    #[error("{0}: шлях не абсолютний або веде за межі системної теки")]
    Path(PathBuf),
    #[error("{0}: не звичайний файл")]
    NotRegular(PathBuf),
    #[error("{0}: власник не root (uid {1})")]
    Owner(PathBuf, u32),
    #[error("{0}: права {1:o} дозволяють зміну не лише root")]
    Mode(PathBuf, u32),
    #[error("{0}: {1}")]
    Io(PathBuf, String),
}

/// Права, які дозволяють комусь, крім власника, змінити файл чи вміст теки.
const FOREIGN_WRITE: u32 = 0o022;
const SET_ID: u32 = 0o6000;

/// Перевіряє, що `path` можна виконувати з привілеями.
pub fn check_executable(path: &Path) -> Result<PathBuf, Untrusted> {
    check_with(path, 0)
}

/// Те саме з довільним «довіреним» власником — лише для тестів без root.
fn check_with(path: &Path, owner: u32) -> Result<PathBuf, Untrusted> {
    if !path.is_absolute() {
        return Err(Untrusted::Path(path.into()));
    }
    let real = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Untrusted::Missing(path.into()));
        }
        Err(e) => return Err(Untrusted::Io(path.into(), e.to_string())),
    };
    // Посилання допустиме лише в межах тієї самої теки (наприклад, /bin → /usr/bin
    // на системах з об'єднаним /usr ми не відкидаємо: перевіряємо реальний шлях).
    if real.file_name() != path.file_name() {
        return Err(Untrusted::Path(path.into()));
    }
    let meta = std::fs::metadata(&real).map_err(|e| Untrusted::Io(real.clone(), e.to_string()))?;
    if !meta.file_type().is_file() {
        return Err(Untrusted::NotRegular(real));
    }
    if meta.uid() != owner {
        return Err(Untrusted::Owner(real, meta.uid()));
    }
    if meta.mode() & (FOREIGN_WRITE | SET_ID) != 0 {
        return Err(Untrusted::Mode(real, meta.mode() & 0o7777));
    }
    for dir in real.ancestors().skip(1) {
        let meta = std::fs::metadata(dir).map_err(|e| Untrusted::Io(dir.into(), e.to_string()))?;
        if meta.uid() != owner {
            return Err(Untrusted::Owner(dir.into(), meta.uid()));
        }
        if meta.mode() & FOREIGN_WRITE != 0 {
            return Err(Untrusted::Mode(dir.into(), meta.mode() & 0o7777));
        }
    }
    Ok(real)
}

/// Перший довірений файл зі списку системних шляхів.
pub fn first_trusted(paths: &[&str]) -> Option<PathBuf> {
    paths
        .iter()
        .find_map(|p| check_executable(Path::new(p)).ok())
}

/// Помічник у системній теці, якщо йому можна довіряти.
pub fn system_helper() -> Result<PathBuf, Untrusted> {
    check_executable(Path::new(SYSTEM_HELPER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn uid() -> u32 {
        // SAFETY: простий виклик без аргументів.
        unsafe { libc::getuid() }
    }

    /// Тека, у якій усі предки «довірені» для поточного користувача, неможлива
    /// (/ належить root), тож перевіряємо правила на справжніх системних файлах
    /// і на файлах користувача.
    #[test]
    fn user_files_are_never_trusted() {
        let dir = std::env::temp_dir().join(format!("luna-trust-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("luna-net-helper");
        std::fs::write(&file, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        let verdict = check_executable(&file);
        if uid() != 0 {
            assert!(matches!(verdict, Err(Untrusted::Owner(..))), "{verdict:?}");
        }
        assert!(matches!(
            check_executable(Path::new("relative/luna-net-helper")),
            Err(Untrusted::Path(_))
        ));
        assert!(matches!(
            check_executable(&dir.join("missing")),
            Err(Untrusted::Missing(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writable_by_others_is_rejected_even_for_owner() {
        let dir = std::env::temp_dir().join(format!("luna-trust-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tool");
        std::fs::write(&file, b"x").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o777)).unwrap();
        // Власник збігається (поточний користувач), але запис для інших заборонено.
        assert!(matches!(check_with(&file, uid()), Err(Untrusted::Mode(..))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn symlink_to_other_name_is_rejected() {
        let dir = std::env::temp_dir().join(format!("luna-trust-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let link = dir.join("luna-net-helper");
        std::os::unix::fs::symlink("/usr/bin/env", &link).unwrap();
        assert!(matches!(check_executable(&link), Err(Untrusted::Path(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn root_owned_system_binary_is_trusted() {
        // /usr/bin/env є на кожній Linux-системі й належить root.
        let env = Path::new("/usr/bin/env");
        if env.exists() {
            assert!(check_executable(env).is_ok(), "{:?}", check_executable(env));
        }
    }
}
