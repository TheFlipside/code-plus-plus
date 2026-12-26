//! Compiles the calls into a plugin that catch a crash in it, on the
//! targets they are written for (DESIGN.md §7.4): `native/plugin_guard.c`
//! for 64-bit Windows with the MSVC toolchain, and
//! `native/plugin_guard_linux.cxx` for x86-64 Linux with glibc. Elsewhere
//! a plugin is called directly. On macOS `native/plugin_crash_macos.c`
//! names the plugin a crash came from, and catches nothing.

fn main() {
    println!("cargo:rustc-check-cfg=cfg(codepp_plugin_guard)");
    println!("cargo:rerun-if-changed=native/plugin_guard.c");
    println!("cargo:rerun-if-changed=native/plugin_guard_linux.cxx");
    println!("cargo:rerun-if-changed=native/plugin_crash_macos.c");
    println!("cargo:rerun-if-env-changed=CODEPP_SKIP_NATIVE_BUILD");
    println!("cargo:rerun-if-env-changed=CI");

    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let target = (
        var("CARGO_CFG_TARGET_OS"),
        var("CARGO_CFG_TARGET_ARCH"),
        var("CARGO_CFG_TARGET_ENV"),
    );
    let (source, catches) = match (target.0.as_str(), target.1.as_str(), target.2.as_str()) {
        ("windows", "x86_64", "msvc") => ("native/plugin_guard.c", true),
        ("linux", "x86_64", "gnu") => ("native/plugin_guard_linux.cxx", true),
        ("macos", _, _) => ("native/plugin_crash_macos.c", false),
        _ => return,
    };
    if catches {
        println!("cargo:rustc-cfg=codepp_plugin_guard");
    }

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
    let mut build = cc::Build::new();
    if source == "native/plugin_guard_linux.cxx" {
        build.cpp(true).std("c++20");
    }
    build
        .file(source)
        .warnings(true)
        .warnings_into_errors(true)
        .compile("codepp_plugin_guard");
}
