fn main() {
    slint_build::compile("ui/main.slint").expect("Slint UI compilation failed");
    glibc_compat();
}

/// Знижує мінімальну версію glibc для готового файлу Luna (див. compat/glibc_compat.c).
/// Лише для Linux x86_64 з glibc: на інших платформах базові версії символів інші.
fn glibc_compat() {
    println!("cargo:rerun-if-changed=compat/glibc_compat.c");
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "linux"
        || var("CARGO_CFG_TARGET_ARCH") != "x86_64"
        || var("CARGO_CFG_TARGET_ENV") != "gnu"
    {
        return;
    }
    cc::Build::new()
        .file("compat/glibc_compat.c")
        .compile("luna_glibc_compat");
    // pidfd_spawnp/pidfd_getpid: обгортки в luna-network (network/compat/glibc_pidfd.c).
    for symbol in [
        "atan2f",
        "acosf",
        "hypotf",
        "log10f",
        "pidfd_spawnp",
        "pidfd_getpid",
    ] {
        println!("cargo:rustc-link-arg-bins=-Wl,--wrap={symbol}");
    }
}
