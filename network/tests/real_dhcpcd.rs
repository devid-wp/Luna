//! DHCP Luna проти справжнього клієнта `dhcpcd` (не синтетичний тест).
//!
//! Потрібні `unshare` (простори імен користувача) і `dhcpcd`; root не потрібен:
//! усе відбувається в окремому мережевому просторі на віртуальних veth.
//! `cargo build -p luna-network --bin luna-net-helper && cargo test -p luna-network --test real_dhcpcd -- --ignored`

use std::process::Command;

#[test]
#[ignore = "потрібні unshare і dhcpcd"]
fn dhcpcd_gets_addresses_renews_and_releases() {
    let helper = env!("CARGO_BIN_EXE_luna-net-helper");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/real_dhcpcd.sh");
    let out = Command::new("unshare")
        .args(["-rnm", script, helper])
        .output()
        .expect("unshare");
    let text = String::from_utf8_lossy(&out.stdout);
    println!("{text}{}", String::from_utf8_lossy(&out.stderr));
    let line = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    assert_eq!(line("helper:"), "ready");
    assert_eq!(line("a:"), "10.77.0.10/24");
    assert_eq!(line("b:"), "10.77.0.11/24");
    assert_eq!(
        line("route-a:"),
        "0 default",
        "без шлюзу: інтернет телефона не перехоплюється"
    );
    assert_eq!(line("a-again:"), "10.77.0.10/24");
    assert_eq!(line("b-daemon:"), "10.77.0.11/24");
    assert_eq!(line("b-released:"), "''");
    assert_eq!(
        line("helper-exit:"),
        "0",
        "помічник завершується після закриття stdin"
    );
    let events: Vec<_> = text
        .lines()
        .filter_map(|l| l.strip_prefix("out: "))
        .collect();
    assert_eq!(
        events,
        [
            "ready",
            "bound 10.77.0.10",
            "bound 10.77.0.11",
            "released 10.77.0.11"
        ]
    );
}
