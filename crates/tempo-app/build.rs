use std::{env, path::PathBuf, process::Command};

fn main() {
    slint_build::compile("ui/app.slint").expect("compile app.slint");

    // Icon, version info and manifest for tempo.exe. MinGW builds use
    // windres; MSVC builds get them in a later milestone.
    println!("cargo:rerun-if-changed=assets/tempo.rc");
    println!("cargo:rerun-if-changed=assets/tempo.ico");
    println!("cargo:rerun-if-changed=assets/tempo.exe.manifest");
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" || target_env != "gnu" {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("tempo-res.o");
    let windres = env::var("WINDRES").unwrap_or_else(|_| {
        if cfg!(windows) { "windres".to_string() } else { "x86_64-w64-mingw32-windres".to_string() }
    });
    let status =
        Command::new(&windres).current_dir("assets").args(["-O", "coff", "-i", "tempo.rc", "-o"]).arg(&out).status();
    match status {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", out.display()),
        _ => println!("cargo:warning={windres} failed: tempo.exe gets no icon or manifest"),
    }
}
