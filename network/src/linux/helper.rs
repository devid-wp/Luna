//! Логіка процесу `luna-net-helper` (див. `src/bin/luna-net-helper.rs`).
//!
//! Безпека: помічник може працювати з привілеями, тому
//! * приймає лише фіксовані команди й перевіряє кожен аргумент;
//! * DHCP запускає тільки на Wi-Fi інтерфейсі в режимі точки доступу, який уже
//!   має адресу мережі заняття, — випадково роздавати адреси, наприклад, у
//!   шкільній мережі він не може;
//! * з привілеями працює лише з довіреного системного файлу
//!   (`/usr/libexec/luna/luna-net-helper`, власник root — див. [`super::trust`]);
//!   копія з домашньої теки з правами root чи можливостями відмовляється працювати;
//! * не запускає оболонку; hostapd — лише довірений системний
//!   (`/usr/libexec/luna/hostapd`, `/usr/sbin/hostapd`, `/usr/bin/hostapd`);
//! * не читає змінних оточення (окрім тестового ключа в debug-збірці);
//! * пароль отримує через stdin і пише тільки у файл конфігурації hostapd з
//!   правами 0600 у власній теці в `/run`, яку видаляє після завершення.

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use super::{netlink, trust};
use crate::addressing;
use crate::dhcp::{DhcpConfig, DhcpServer, LeaseEvent};

/// Коди завершення й рядки `error <код>` для Luna.
pub mod code {
    pub const USAGE: i32 = 2;
    pub const PERMISSION: i32 = 77;
    pub const FAILED: i32 = 1;
}

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    if let Err(error) = writeln!(out, "{line}").and_then(|()| out.flush()) {
        eprintln!("Канал Luna закрито — {error}");
    }
}

fn fail(kind: &str, detail: impl std::fmt::Display, exit: i32) -> i32 {
    say(&format!("error {kind} {detail}"));
    exit
}

fn valid_iface(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        && netlink::ifindex(name) != 0
}

fn valid_server_ip(ip: Ipv4Addr) -> bool {
    ip.is_private() && ip.octets()[3] == 1
}

/// SSID: 1–32 байти, без керівних символів, лапок і зворотної риски (потрапляє
/// в конфігурацію hostapd у лапках).
pub fn valid_ssid(s: &str) -> bool {
    (1..=32).contains(&s.len()) && !s.chars().any(|c| c.is_control() || c == '"' || c == '\\')
}

/// Дозвіл запускати DHCP не на точці доступу — лише в debug-збірці для тестів у
/// власному мережевому просторі (`unshare -rn`). У випущеній Luna вимкнено.
fn test_any_iface() -> bool {
    cfg!(debug_assertions) && std::env::var_os("LUNA_NET_TEST_ANY_IFACE").is_some()
}

/// Помічник завершується разом із Luna: сигнал від ядра, коли батько зникає.
fn die_with_parent() {
    // SAFETY: prctl із числовими аргументами.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
}

/// Чи має процес привілеї: root або будь-які дієві можливості (setcap).
fn privileged() -> bool {
    // SAFETY: простий виклик без аргументів.
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|l| l.strip_prefix("CapEff:"))
                .map(|v| u64::from_str_radix(v.trim(), 16).unwrap_or(u64::MAX) != 0)
        })
        // Не вдалося прочитати — вважаємо привілейованим (суворіша перевірка).
        .unwrap_or(true)
}

/// Привілейований помічник працює лише з довіреного системного файлу.
fn check_own_executable() -> Result<(), i32> {
    if !privileged() || test_any_iface() {
        return Ok(());
    }
    let exe =
        std::fs::read_link("/proc/self/exe").map_err(|e| fail("untrusted", e, code::PERMISSION))?;
    let trusted = trust::system_helper().map_err(|e| fail("untrusted", e, code::PERMISSION))?;
    if exe != trusted {
        return Err(fail(
            "untrusted",
            format!("з привілеями працює лише {}", trust::SYSTEM_HELPER),
            code::PERMISSION,
        ));
    }
    Ok(())
}

pub fn run(args: Vec<String>) -> i32 {
    die_with_parent();
    if let Err(code) = check_own_executable() {
        return code;
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return fail("runtime", e, code::FAILED),
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["dhcp", iface, ip, rest @ ..] if rest.len() <= 1 => {
            let Ok(ip) = ip.parse::<Ipv4Addr>() else {
                return fail("usage", "адреса", code::USAGE);
            };
            let max = rest
                .first()
                .and_then(|m| m.parse().ok())
                .unwrap_or(200usize)
                .clamp(1, 240);
            rt.block_on(dhcp_mode(iface, ip, max))
        }
        ["ap", iface, ip, ssid] => {
            let Ok(ip) = ip.parse::<Ipv4Addr>() else {
                return fail("usage", "адреса", code::USAGE);
            };
            rt.block_on(ap_mode(iface, ip, ssid))
        }
        _ => fail("usage", "luna-net-helper dhcp|ap …", code::USAGE),
    }
}

fn check_dhcp_target(iface: &str, ip: Ipv4Addr) -> Result<(), i32> {
    if !valid_iface(iface) {
        return Err(fail("iface", "немає такого інтерфейсу", code::USAGE));
    }
    if !valid_server_ip(ip) {
        return Err(fail(
            "usage",
            "адреса має бути приватною x.x.x.1",
            code::USAGE,
        ));
    }
    if !test_any_iface() {
        match netlink::interface_mode(iface) {
            Ok(Some((mode, _))) if mode == netlink::NL80211_IFTYPE_AP => {}
            Ok(_) => {
                return Err(fail(
                    "not-ap",
                    "інтерфейс не працює як точка доступу",
                    code::FAILED,
                ));
            }
            Err(e) => return Err(fail("not-ap", e, code::FAILED)),
        }
    }
    if !addressing::interface_has(iface, ip).map_err(|e| fail("no-address", e, code::FAILED))? {
        return Err(fail(
            "no-address",
            "інтерфейс не має адреси мережі заняття",
            code::FAILED,
        ));
    }
    Ok(())
}

async fn start_dhcp(
    iface: &str,
    ip: Ipv4Addr,
    max: usize,
) -> Result<(DhcpServer, mpsc::UnboundedReceiver<LeaseEvent>), i32> {
    let mut cfg = DhcpConfig::for_subnet(ip);
    cfg.max_clients = max;
    let (tx, rx) = mpsc::unbounded_channel();
    match DhcpServer::start(iface, cfg, tx).await {
        Ok(s) => Ok((s, rx)),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(fail(
            "permission",
            "порт 67 потребує дозволу",
            code::PERMISSION,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Err(fail("port", e, code::FAILED)),
        Err(e) => Err(fail("bind", e, code::FAILED)),
    }
}

/// Чекає завершення: EOF у stdin (Luna закрила канал або впала), SIGTERM/SIGINT,
/// або завершення `other`. Тим часом передає події DHCP у stdout.
async fn serve(
    mut events: mpsc::UnboundedReceiver<LeaseEvent>,
    other: impl std::future::Future<Output = ()>,
) {
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(s) => Some(s),
        Err(error) => {
            eprintln!("Не встановлено обробник завершення — {error}");
            None
        }
    };
    let term = async move {
        match term.as_mut() {
            Some(t) => {
                t.recv().await;
            }
            None => std::future::pending().await,
        }
    };
    tokio::pin!(term, other);
    loop {
        tokio::select! {
            line = stdin.next_line() => match line {
                Ok(Some(_)) => {}
                _ => break,
            },
            _ = &mut term => break,
            _ = tokio::signal::ctrl_c() => break,
            _ = &mut other => break,
            event = events.recv() => {
                let Some(ev)=event else{eprintln!("Завдання DHCP завершилося");break;};
                say(&match ev {
                LeaseEvent::Bound { ip, .. } => format!("bound {ip}"),
                LeaseEvent::Released { ip } => format!("released {ip}"),
                LeaseEvent::PoolExhausted => "exhausted".to_owned(),
            });},
        }
    }
}

async fn dhcp_mode(iface: &str, ip: Ipv4Addr, max: usize) -> i32 {
    if let Err(code) = check_dhcp_target(iface, ip) {
        return code;
    }
    let (server, events) = match start_dhcp(iface, ip, max).await {
        Ok(v) => v,
        Err(code) => return code,
    };
    say("ready");
    serve(events, std::future::pending()).await;
    server.stop().await;
    0
}

// ---- точка доступу без NetworkManager (hostapd) ----

/// Довірений hostapd: встановлений разом із системним помічником або системний.
/// Файл у теці користувача з правами root ніколи не запускається.
pub fn find_hostapd() -> Option<PathBuf> {
    trust::first_trusted(&trust::HOSTAPD_PATHS)
}

/// Конфігурація hostapd: WPA2-PSK, лише AES (CCMP), 2,4 ГГц.
pub fn hostapd_config(iface: &str, ssid: &str, password: &str) -> String {
    format!(
        "interface={iface}\n\
         driver=nl80211\n\
         ssid2=\"{ssid}\"\n\
         utf8_ssid=1\n\
         hw_mode=g\n\
         channel=6\n\
         ieee80211n=1\n\
         wmm_enabled=1\n\
         auth_algs=1\n\
         ignore_broadcast_ssid=0\n\
         wpa=2\n\
         wpa_key_mgmt=WPA-PSK\n\
         rsn_pairwise=CCMP\n\
         wpa_passphrase={password}\n\
         max_num_sta=60\n"
    )
}

/// Ресурси, створені в режимі `ap`; прибираються в Drop у зворотному порядку.
struct ApResources {
    dir: Option<PathBuf>,
    hostapd: Option<tokio::process::Child>,
    address: Option<(String, Ipv4Addr)>,
}

impl Drop for ApResources {
    fn drop(&mut self) {
        if let Some((iface, ip)) = self.address.take()
            && let Err(error) = netlink::del_address(&iface, ip, 24)
        {
            eprintln!("Помилка вилучення адреси — {error}");
        }
        if let Some(mut child) = self.hostapd.take() {
            if let Some(pid) = child.id() {
                // SAFETY: сигнал власному дочірньому процесу.
                unsafe { libc::kill(pid as i32, libc::SIGTERM) };
            }
            if let Err(error) = child.start_kill() {
                eprintln!("Помилка зупинки hostapd — {error}");
            }
        }
        if let Some(dir) = self.dir.take()
            && let Err(error) = std::fs::remove_dir_all(dir)
        {
            eprintln!("Помилка очищення налаштувань — {error}");
        }
    }
}

/// Тимчасові теки конфігурації hostapd (з паролем): `/run/luna-net-<pid>`.
const RUN_PREFIX: &str = "/run/luna-net-";

/// Прибирає теки помічників, які завершилися аварійно (SIGKILL, вимкнення живлення
/// без перезавантаження /run): процесу з таким pid немає або це вже не помічник Luna.
fn remove_stale_configs() {
    let Ok(entries) = std::fs::read_dir("/run") else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix("luna-net-"))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let alive = std::fs::read_link(format!("/proc/{pid}/exe"))
            .is_ok_and(|exe| exe.file_name().is_some_and(|n| n == "luna-net-helper"));
        if pid != std::process::id()
            && !alive
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            eprintln!("Не вдалося прибрати стару конфігурацію — {error}");
        }
    }
}

fn network_manager_running() -> bool {
    Path::new("/run/NetworkManager/NetworkManager.pid").exists()
        || Path::new("/var/run/NetworkManager/NetworkManager.pid").exists()
}

async fn ap_mode(iface: &str, ip: Ipv4Addr, ssid: &str) -> i32 {
    // SAFETY: простий виклик без аргументів.
    if unsafe { libc::geteuid() } != 0 {
        return fail(
            "permission",
            "потрібні права адміністратора",
            code::PERMISSION,
        );
    }
    if !valid_iface(iface) || !valid_server_ip(ip) || !valid_ssid(ssid) {
        return fail("usage", "аргументи", code::USAGE);
    }
    let mut line = zeroize::Zeroizing::new(String::new());
    if std::io::stdin().read_line(&mut line).is_err() {
        return fail("usage", "пароль", code::USAGE);
    }
    let password = zeroize::Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_owned());
    if !crate::password::is_valid(&password) {
        return fail("usage", "пароль", code::USAGE);
    }
    if network_manager_running() {
        // Двоє власників одного адаптера зламають і точку доступу, і NetworkManager.
        return fail(
            "nm-active",
            "інтерфейсом керує NetworkManager",
            code::FAILED,
        );
    }
    match netlink::interface_mode(iface) {
        Ok(Some((netlink::NL80211_IFTYPE_STATION, phy))) => {
            match netlink::wiphys() {
                Ok(list) if list.iter().any(|w| w.index == phy && w.supports_ap) => {}
                Ok(_) => return fail("ap-unsupported", iface, code::FAILED),
                Err(e) => return fail("ap-failed", e, code::FAILED),
            }
            match netlink::has_carrier(iface) {
                Ok(false) => {}
                Ok(true) => return fail("busy", iface, code::FAILED),
                Err(e) => return fail("ap-failed", e, code::FAILED),
            }
        }
        Ok(Some(_)) => return fail("busy", iface, code::FAILED),
        Ok(None) => return fail("ap-unsupported", iface, code::FAILED),
        Err(e) => return fail("ap-failed", e, code::FAILED),
    }
    let Some(hostapd) = find_hostapd() else {
        return fail("hostapd-missing", "hostapd не знайдено", code::FAILED);
    };
    let mut res = ApResources {
        dir: None,
        hostapd: None,
        address: None,
    };
    // Не TMPDIR (оточення не довіряємо): /run доступна для запису лише root.
    remove_stale_configs();
    let dir = PathBuf::from(format!("{RUN_PREFIX}{}", std::process::id()));
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            return fail("ap-failed", e, code::FAILED);
        }
        res.dir = Some(dir.clone());
        let conf = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("hostapd.conf"))
            .and_then(|mut f| {
                let config = zeroize::Zeroizing::new(hostapd_config(iface, ssid, &password));
                f.write_all(config.as_bytes())
            });
        if let Err(e) = conf {
            return fail("ap-failed", e, code::FAILED);
        }
    }
    let mut command = tokio::process::Command::new(&hostapd);
    // SAFETY: у дочірньому процесі до exec викликається лише системний виклик prctl.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .arg(dir.join("hostapd.conf"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return fail("ap-failed", e, code::FAILED),
    };
    let mut lines = BufReader::new(child.stdout.take().expect("stdout")).lines();
    res.hostapd = Some(child);
    // Готовність — рядок AP-ENABLED від hostapd (пароль hostapd у вивід не пише).
    let enabled = tokio::time::timeout(Duration::from_secs(20), async {
        while let Ok(Some(line)) = lines.next_line().await {
            if line.contains("AP-ENABLED") {
                return true;
            }
            if line.contains("AP-DISABLED") || line.contains("Could not") || line.contains("Failed")
            {
                return false;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if !enabled {
        return fail(
            "ap-failed",
            "hostapd не запустив точку доступу",
            code::FAILED,
        );
    }
    match netlink::add_address(iface, ip, 24) {
        Ok(()) => res.address = Some((iface.to_owned(), ip)),
        Err(e) => return fail("no-address", e, code::FAILED),
    }
    if let Err(status) = check_dhcp_target(iface, ip) {
        return status;
    }
    let (server, events) = match start_dhcp(iface, ip, 60).await {
        Ok(v) => v,
        Err(code) => return code,
    };
    say("ready");
    // Решту виводу hostapd читаємо, щоб він не заблокувався; кінець — hostapd завершився.
    let hostapd_alive = async move { while let Ok(Some(_)) = lines.next_line().await {} };
    serve(events, hostapd_alive).await;
    server.stop().await;
    let mut status = 0;
    if let Some((name, addr)) = res.address.take()
        && let Err(error) = netlink::del_address(&name, addr, 24)
    {
        status = fail("cleanup", error, code::FAILED);
    }
    if let Some(mut child) = res.hostapd.take()
        && let Some(pid) = child.id()
    {
        // SAFETY: сигнал лише власному процесу hostapd, який ще не зібрали через wait.
        if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 {
            status = fail("cleanup", std::io::Error::last_os_error(), code::FAILED);
        }
        match tokio::time::timeout(Duration::from_secs(4), child.wait()).await {
            Ok(Ok(exit)) if exit.success() => {}
            other => status = fail("cleanup", format!("hostapd {other:?}"), code::FAILED),
        }
    }
    if let Some(dir) = res.dir.take()
        && let Err(error) = std::fs::remove_dir_all(dir)
    {
        status = fail("cleanup", error, code::FAILED);
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_validation() {
        assert!(valid_iface("lo"));
        assert!(!valid_iface("lo; rm -rf /"));
        assert!(!valid_iface("../../etc"));
        assert!(!valid_iface(""));
        assert!(valid_server_ip(Ipv4Addr::new(192, 168, 50, 1)));
        assert!(!valid_server_ip(Ipv4Addr::new(8, 8, 8, 1)));
        assert!(!valid_server_ip(Ipv4Addr::new(192, 168, 50, 7)));
        assert!(valid_ssid("Luna-Classroom"));
        assert!(!valid_ssid("a\nwpa_passphrase=x"));
        assert!(!valid_ssid(&"x".repeat(33)));
        assert!(!valid_ssid("a\"\ninterface=lo"));
        assert!(!valid_ssid("a\\b"));
    }

    #[test]
    fn hostapd_config_is_wpa2_aes_only() {
        let c = hostapd_config("wlan0", "Luna-Classroom", "secret-pass");
        assert!(c.contains("wpa=2\n"));
        assert!(c.contains("rsn_pairwise=CCMP\n"));
        assert!(!c.contains("TKIP"));
        assert!(c.contains("ssid2=\"Luna-Classroom\"\n"));
    }
}
