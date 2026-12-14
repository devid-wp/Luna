//! Запуск `luna-net-helper` з боку Luna і зв'язок із ним.
//!
//! Як помічник отримує право на порт 67 (і, без NetworkManager, на керування
//! адаптером):
//! 1. системний файл `/usr/libexec/luna/luna-net-helper` (власник root) має
//!    можливість `cap_net_bind_service` — запуск напряму;
//! 2. інакше — `pkexec` (лише системний `/usr/bin/pkexec`): система сама питає
//!    пароль адміністратора.
//!
//! Привілейований запуск можливий **лише** з довіреного системного файлу
//! (див. [`super::trust`]): власник root, ніхто інший не може змінити ні файл, ні
//! теки над ним. Копії помічника в домашній теці чи поруч із Luna не
//! використовуються. Оточення користувача помічнику не передається.
//!
//! Luna ніколи не запускає оболонку і не передає помічнику довільних команд.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use super::trust;
use crate::{NetworkError, NetworkEvent};

pub const HELPER: &str = "luna-net-helper";
/// Скільки чекати готовності помічника (разом із введенням пароля в pkexec).
const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Довірений системний помічник або зрозуміла причина відмови.
pub fn helper_path() -> Result<PathBuf, NetworkError> {
    trust::system_helper().map_err(|reason| {
        tracing::warn!(%reason, "Системний помічник мережі недоступний");
        NetworkError::HelperNotInstalled
    })
}

/// Чи має файл будь-які можливості (xattr `security.capability`).
fn has_file_caps(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: запит розміру атрибута без буфера.
    let n = unsafe {
        libc::getxattr(
            c.as_ptr(),
            c"security.capability".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    n > 0
}

/// Як запускати помічника.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// Напряму (можливості файлу або Luna вже має права root).
    Direct(PathBuf),
    /// Через pkexec — система попросить пароль адміністратора.
    Pkexec(PathBuf, PathBuf),
}

impl Launch {
    pub fn needs_admin(&self) -> bool {
        matches!(self, Launch::Pkexec(..))
    }
}

/// `need_root`: режим `ap` (без NetworkManager) потребує повних прав root.
pub fn launch(need_root: bool) -> Result<Launch, NetworkError> {
    let helper = helper_path()?;
    // SAFETY: простий виклик без аргументів.
    let root = unsafe { libc::geteuid() } == 0;
    if root || (!need_root && has_file_caps(&helper)) {
        return Ok(Launch::Direct(helper));
    }
    match trust::first_trusted(&trust::PKEXEC_PATHS) {
        Some(pkexec) => Ok(Launch::Pkexec(pkexec, helper)),
        None => Err(NetworkError::PermissionDenied),
    }
}

/// Команда запуску: лише фіксовані аргументи, без оболонки й без оточення
/// користувача (LD_PRELOAD, PATH, TMPDIR тощо не передаються).
fn command(launch: &Launch, args: &[&str]) -> Command {
    let mut cmd = match launch {
        Launch::Direct(helper) => Command::new(helper),
        Launch::Pkexec(pkexec, helper) => {
            let mut c = Command::new(pkexec);
            c.arg(helper);
            c
        }
    };
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .current_dir("/")
        .args(args);
    cmd
}

/// Запущений помічник. Закриття stdin (у т. ч. в Drop) його зупиняє.
pub struct Helper {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Helper {
    /// Запускає помічника й чекає `ready`. `secret` — рядок у stdin (пароль для `ap`).
    pub async fn start(
        launch: &Launch,
        args: &[&str],
        secret: Option<&str>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<NetworkEvent>), NetworkError> {
        let mut cmd = command(launch, args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(false);
        let mut child = cmd
            .spawn()
            .map_err(|e| NetworkError::AccessPointStartFailed(format!("{HELPER}: {e}")))?;
        let mut stdin = child.stdin.take();
        if let (Some(secret), Some(input)) = (secret, stdin.as_mut()) {
            use tokio::io::AsyncWriteExt;
            let line = zeroize::Zeroizing::new(format!("{secret}\n"));
            input
                .write_all(line.as_bytes())
                .await
                .map_err(|e| NetworkError::AccessPointStartFailed(format!("{HELPER}: {e}")))?;
        }
        let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
        let mut helper = Helper { child, stdin };
        let first = tokio::time::timeout(READY_TIMEOUT, lines.next_line()).await;
        match first {
            Ok(Ok(Some(line))) if line == "ready" => {}
            Ok(Ok(Some(line))) => return Err(helper.error(&line).await),
            Ok(_) => {
                // Помічник завершився мовчки: pkexec без агента автентифікації або відмова.
                let status = helper
                    .child
                    .wait()
                    .await
                    .map_err(|e| NetworkError::AccessPointStartFailed(e.to_string()))?
                    .code();
                return Err(match (launch, status) {
                    (Launch::Pkexec(..), Some(126 | 127)) => NetworkError::PermissionDenied,
                    _ => NetworkError::AccessPointStartFailed(format!(
                        "{HELPER} завершився ({status:?})"
                    )),
                });
            }
            Err(_) => {
                return Err(NetworkError::AccessPointStartFailed(format!(
                    "{HELPER} не відповідає"
                )));
            }
        }
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(forward(lines, tx));
        Ok((helper, rx))
    }

    async fn error(&mut self, line: &str) -> NetworkError {
        if let Err(error) = self.child.wait().await {
            tracing::warn!(%error,"Помилка очікування помічника");
        }
        let mut parts = line.splitn(3, ' ');
        let (Some("error"), Some(kind), Some(detail)) = (parts.next(), parts.next(), parts.next())
        else {
            return NetworkError::AccessPointStartFailed("Некоректна відповідь помічника".into());
        };
        let detail = detail.to_owned();
        match kind {
            "busy" => NetworkError::AdapterBusy,
            "untrusted" => NetworkError::HelperNotInstalled,
            "port" => NetworkError::PortUnavailable(67),
            "bind" => NetworkError::DhcpStartFailed(detail),
            "no-address" => NetworkError::AddressConfigurationFailed(detail),
            "permission" => NetworkError::PermissionDenied,
            "ap-unsupported" => NetworkError::UnsupportedAdapter(detail),
            "hostapd-missing" => NetworkError::ComponentMissing("hostapd".into()),
            _ => NetworkError::AccessPointStartFailed(format!("{kind}: {detail}")),
        }
    }

    /// Зупиняє помічника: закриває stdin і чекає завершення та чекає на очищення ресурсів.
    pub async fn stop(mut self) -> Result<(), NetworkError> {
        drop(self.stdin.take());
        let status = tokio::time::timeout(Duration::from_secs(8), self.child.wait())
            .await
            .map_err(|_| NetworkError::CleanupFailed("помічник не завершився".into()))?
            .map_err(|e| NetworkError::CleanupFailed(e.to_string()))?;
        if !status.success() {
            return Err(NetworkError::CleanupFailed(format!("помічник: {status}")));
        }
        Ok(())
    }
}

async fn forward(
    mut lines: Lines<BufReader<ChildStdout>>,
    tx: mpsc::UnboundedSender<NetworkEvent>,
) {
    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                tracing::error!(%error,"Помилка каналу мережевого помічника");
                break;
            }
        };
        let mut it = line.split(' ');
        let ev = match (it.next(), it.next().and_then(|ip| ip.parse().ok())) {
            (Some("bound"), Some(ip)) => NetworkEvent::ClientConnected(ip),
            (Some("released"), Some(ip)) => NetworkEvent::ClientLeft(ip),
            (Some("exhausted"), _) => {
                tracing::warn!("мережа заняття: вільних адрес немає");
                continue;
            }
            _ => continue,
        };
        if tx.send(ev).is_err() {
            return;
        }
    }
    // stdout закрито: помічник завершився (штатно — після закриття stdin).
    let _ = tx.send(NetworkEvent::Lost);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Справжній системний помічник, встановлений `sudo ./install-helper.sh`:
    /// Luna довіряє йому, запускає напряму (cap_net_bind_service), помічник
    /// проходить власну перевірку довіри й відмовляє на `lo` (не точка доступу),
    /// після чого завершується. Мережу комп'ютера не змінює.
    /// `cargo test -p luna-network -- --ignored system_helper`
    #[tokio::test]
    #[ignore = "потрібен системний помічник (sudo ./install-helper.sh)"]
    async fn system_helper_is_trusted_launched_and_stops() {
        let launch = launch(false).expect("системний помічник має бути довіреним");
        assert!(
            matches!(&launch, Launch::Direct(p) if p == Path::new(trust::SYSTEM_HELPER)),
            "очікувався прямий запуск {}: {launch:?}",
            trust::SYSTEM_HELPER
        );
        let error = Helper::start(&launch, &["dhcp", "lo", "10.99.0.1"], None)
            .await
            .err()
            .expect("lo не є точкою доступу");
        assert!(
            matches!(&error, NetworkError::AccessPointStartFailed(d) if d.starts_with("not-ap")),
            "{error:?}"
        );
    }
}
