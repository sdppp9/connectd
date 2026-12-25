use std::path::PathBuf;
use std::process::Command;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        drop_toolchain_manifest();
    }
    tauri_build::build()
}

/// Some MinGW builds link a manifest of their own into every program. Next to Tauri's that makes
/// two, and Windows would pick either one; an empty object with the same name, found first,
/// leaves only ours (which asks for the modern dialog controls).
fn drop_toolchain_manifest() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let source = out.join("empty.c");
    std::fs::write(&source, "").unwrap();
    let built = Command::new("gcc").arg("-c").arg(&source).arg("-o").arg(out.join("default-manifest.o")).status();
    if built.is_ok_and(|s| s.success()) {
        println!("cargo:rustc-link-arg-bins=-B{}", out.display());
    }
    println!("cargo:rerun-if-changed=build.rs");
}
