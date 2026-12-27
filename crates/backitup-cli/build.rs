//! Puts the app icon into backitup.exe, so Explorer, shortcuts and the
//! right-click menu show it. Uses the resource compiler that comes with the
//! toolchain: `windres` for GNU, `rc.exe` from the Windows SDK for MSVC.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let icon = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../backitup-app/assets/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let script = out.join("icon.rc");
    let icon_path = icon.display().to_string().replace('\\', "/");
    fs::write(&script, format!("1 ICON \"{icon_path}\"\n")).unwrap();

    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let compiled = out.join(if msvc { "icon.res" } else { "icon.o" });
    let status = if msvc {
        let Some(rc) = find_rc() else {
            println!("cargo:warning=rc.exe not found; building without an icon");
            return;
        };
        Command::new(rc)
            .arg("/nologo")
            .arg("/fo")
            .arg(&compiled)
            .arg(&script)
            .status()
    } else {
        Command::new("windres").arg(&script).arg(&compiled).status()
    };
    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", compiled.display());
        }
        _ => println!("cargo:warning=the icon could not be compiled; building without it"),
    }
}

/// Newest x64 `rc.exe` in the installed Windows SDKs.
fn find_rc() -> Option<PathBuf> {
    let kits = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
    let mut found: Vec<PathBuf> = fs::read_dir(kits)
        .ok()?
        .filter_map(|entry| Some(entry.ok()?.path().join("x64/rc.exe")))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found.pop()
}
