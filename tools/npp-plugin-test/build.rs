//! Embed Code++'s own manifest into the harness on Windows, so a plugin
//! finds the Common Controls version it has in the editor: one that
//! imports what only version 6 exports does not load without it.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set by cargo"),
    )
    .join("../../crates/app/app.manifest");
    // Unquoted, as `crates/app/build.rs` passes it and says why.
    let manifest = manifest.display();
    println!("cargo:rerun-if-changed={manifest}");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{manifest}");
}
