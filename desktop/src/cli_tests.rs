use std::ffi::OsString;

use super::{Cli, parse_args};

fn parse(args: &[&str]) -> Cli {
    parse_args(args.iter().map(OsString::from))
}

#[test]
fn no_arguments_opens_the_window() {
    assert_eq!(parse(&[]), Cli::Run);
}

#[test]
fn version_and_help() {
    let version = format!("Luna {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(parse(&["--version"]), Cli::Print(version.clone()));
    assert_eq!(parse(&["-V"]), Cli::Print(version));
    assert!(matches!(parse(&["--help"]), Cli::Print(t) if t.starts_with("Використання")));
}

#[test]
fn unknown_or_extra_arguments_are_reported_in_ukrainian() {
    assert_eq!(
        parse(&["--foo"]),
        Cli::Fail("Невідомий параметр «--foo». Довідка: luna --help".into())
    );
    assert_eq!(
        parse(&["--version", "x"]),
        Cli::Fail("Невідомий параметр «x». Довідка: luna --help".into())
    );
    // Шлях до файлу від файлового менеджера Luna не відкриває — і прямо про це каже.
    assert!(matches!(parse(&["/tmp/a.mp4"]), Cli::Fail(_)));
}
