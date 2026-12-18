//! Compiles `native/plugin_guard.c`, the calls into a plugin that catch
//! a crash in it, on the one target they are written for: 64-bit Windows
//! with the MSVC toolchain (DESIGN.md §7.4). Elsewhere a plugin is called
//! directly, as before.

fn main() {
    println!("cargo:rustc-check-cfg=cfg(codepp_plugin_guard)");
    println!("cargo:rerun-if-changed=native/plugin_guard.c");
    println!("cargo:rerun-if-env-changed=CODEPP_SKIP_NATIVE_BUILD");
    println!("cargo:rerun-if-env-changed=CI");

    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows"
        || var("CARGO_CFG_TARGET_ARCH") != "x86_64"
        || var("CARGO_CFG_TARGET_ENV") != "msvc"
    {
        return;
    }
    println!("cargo:rustc-cfg=codepp_plugin_guard");

    // A type check from another host, as `codepp-scintilla-sys` allows it
    // (DEVELOPMENT.md §5): the guard's Rust side is still checked, and
    // anything that links fails, as there.
    if std::env::var_os("CODEPP_SKIP_NATIVE_BUILD").is_some() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CODEPP_SKIP_NATIVE_BUILD must never be set in CI"
        );
        println!(
            "cargo:warning=CODEPP_SKIP_NATIVE_BUILD is set: skipping the plugin guard's native \
             build. Type checking only."
        );
        return;
    }
    cc::Build::new()
        .file("native/plugin_guard.c")
        .warnings(true)
        .warnings_into_errors(true)
        .compile("codepp_plugin_guard");
}
