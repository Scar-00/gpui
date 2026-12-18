fn main() {
    // `desktop` marks targets where the clipboard, file dialog, and URL
    // opening dependencies are available (see the target tables in
    // Cargo.toml, which must list the same operating systems).
    println!("cargo::rustc-check-cfg=cfg(desktop)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if matches!(
        target_os.as_str(),
        "windows" | "macos" | "linux" | "freebsd" | "dragonfly" | "netbsd" | "openbsd"
    ) {
        println!("cargo::rustc-cfg=desktop");
    }
}
