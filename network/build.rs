//! Linux x86_64 (glibc): обгортки pidfd_spawnp/pidfd_getpid (див. compat/glibc_pidfd.c),
//! щоб готові файли Luna не вимагали glibc 2.39.

/// Символи std, які обгортаються. Ті самі ключі додає build.rs застосунку `luna`.
const WRAPPED: [&str; 2] = ["pidfd_spawnp", "pidfd_getpid"];

fn main() {
    println!("cargo:rerun-if-changed=compat/glibc_pidfd.c");
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "linux"
        || var("CARGO_CFG_TARGET_ARCH") != "x86_64"
        || var("CARGO_CFG_TARGET_ENV") != "gnu"
    {
        return;
    }
    // Бібліотека потрапляє в rlib luna-network і звідти — у кожен бінарник, що від
    // нього залежить; ключ --wrap кожен бінарник додає сам.
    cc::Build::new()
        .file("compat/glibc_pidfd.c")
        .compile("luna_glibc_pidfd");
    for symbol in WRAPPED {
        println!("cargo:rustc-link-arg-bins=-Wl,--wrap={symbol}");
    }
}
