//! `luna-net-helper` — малий процес для мережевих дій, яким потрібні привілеї.
//!
//! Luna запускає його сама (напряму, якщо файл має можливість
//! `cap_net_bind_service`, інакше через `pkexec`). Вчитель нічого не вводить у
//! терміналі. Помічник виконує лише фіксовані дії з перевіреними аргументами:
//!
//! ```text
//! luna-net-helper dhcp <інтерфейс> <адреса-сервера> [макс-клієнтів]
//! luna-net-helper ap <інтерфейс> <адреса-сервера> <ssid>      (Linux без NetworkManager;
//!                                                              пароль — у stdin першим рядком)
//! ```
//!
//! Протокол з Luna — рядки в stdout: `ready`, `bound <ip>`, `released <ip>`,
//! `exhausted`, `error <код> <пояснення>`. Помічник завершується, коли Luna
//! закриває stdin (зокрема коли Luna аварійно завершилась) або отримує SIGTERM,
//! і прибирає за собою все, що створив.

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(luna_network::helper::run(
        std::env::args().skip(1).collect(),
    ));
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("luna-net-helper потрібен лише на Linux");
    std::process::exit(2);
}
