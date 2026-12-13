//! Compiles Windows resource scripts (`.rc`) to embed:
//! - Custom multi-resolution icon + `VERSIONINFO` metadata into `Surround51.exe`
//! - `VERSIONINFO` metadata into `surround51_apo.dll`
//!
//! Supports both GNU (`windres`) and MSVC (`rc.exe` / `llvm-rc`) toolchains.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("MANIFEST_DIR missing"));
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    let version_str = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.2.0".into());
    let mut parts = version_str
        .split('.')
        .map(|s| s.parse::<u16>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(2);
    let patch = parts.next().unwrap_or(0);
    let ver_commas = format!("{major},{minor},{patch},0");
    let ver_dots = format!("{major}.{minor}.{patch}.0");

    let icon_path = manifest_dir
        .join("assets")
        .join("icon.ico")
        .to_string_lossy()
        .replace('\\', "\\\\");

    let exe_rc = format!(
        r#"1 ICON "{icon_path}"

1 VERSIONINFO
FILEVERSION {ver_commas}
PRODUCTVERSION {ver_commas}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Mohamed-Moslem-Allouch\0"
            VALUE "FileDescription", "Surround 5.1 - Windows Surround Audio Control\0"
            VALUE "FileVersion", "{ver_dots}\0"
            VALUE "InternalName", "Surround51\0"
            VALUE "LegalCopyright", "Copyright (c) 2026 Mohamed-Moslem-Allouch\0"
            VALUE "OriginalFilename", "Surround51.exe\0"
            VALUE "ProductName", "Surround 5.1\0"
            VALUE "ProductVersion", "{ver_dots}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );

    let dll_rc = format!(
        r#"1 VERSIONINFO
FILEVERSION {ver_commas}
PRODUCTVERSION {ver_commas}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x2L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Mohamed-Moslem-Allouch\0"
            VALUE "FileDescription", "Surround 5.1 - Native Windows Audio Processing Object\0"
            VALUE "FileVersion", "{ver_dots}\0"
            VALUE "InternalName", "surround51_apo\0"
            VALUE "LegalCopyright", "Copyright (c) 2026 Mohamed-Moslem-Allouch\0"
            VALUE "OriginalFilename", "surround51_apo.dll\0"
            VALUE "ProductName", "Surround 5.1\0"
            VALUE "ProductVersion", "{ver_dots}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );

    let exe_rc_path = out_dir.join("surround51_exe.rc");
    let dll_rc_path = out_dir.join("surround51_apo.rc");
    fs::write(&exe_rc_path, exe_rc).expect("write exe rc");
    fs::write(&dll_rc_path, dll_rc).expect("write dll rc");

    if target_env == "gnu" {
        let exe_obj = out_dir.join("surround51_exe_res.o");
        let dll_obj = out_dir.join("surround51_apo_res.o");
        compile_windres(&exe_rc_path, &exe_obj);
        compile_windres(&dll_rc_path, &dll_obj);
        println!("cargo:rustc-link-arg-bin=surround51={}", exe_obj.display());
        println!("cargo:rustc-link-arg-cdylib={}", dll_obj.display());
    } else {
        let exe_res = out_dir.join("surround51_exe.res");
        let dll_res = out_dir.join("surround51_apo.res");
        if compile_rc_msvc(&exe_rc_path, &exe_res) && compile_rc_msvc(&dll_rc_path, &dll_res) {
            println!("cargo:rustc-link-arg-bin=surround51={}", exe_res.display());
            println!("cargo:rustc-link-arg-cdylib={}", dll_res.display());
        } else {
            println!("cargo:warning=Could not find rc.exe or llvm-rc to embed Windows resources");
        }
    }
}

fn compile_windres(rc: &Path, out_obj: &Path) {
    let tool = ["windres", "x86_64-w64-mingw32-windres"]
        .into_iter()
        .find(|t| Command::new(t).arg("--version").output().is_ok())
        .expect("windres not found on PATH");

    let status = Command::new(tool)
        .args([
            "-O",
            "coff",
            "-i",
            &rc.to_string_lossy(),
            "-o",
            &out_obj.to_string_lossy(),
        ])
        .status()
        .expect("failed to invoke windres");
    assert!(status.success(), "windres failed for {}", rc.display());
}

fn compile_rc_msvc(rc: &Path, out_res: &Path) -> bool {
    let rc_exe = find_rc_exe();
    if let Some(exe) = rc_exe {
        let status = Command::new(exe)
            .args([
                "/nologo",
                "/fo",
                &out_res.to_string_lossy(),
                &rc.to_string_lossy(),
            ])
            .status();
        return status.is_ok_and(|s| s.success());
    }
    if let Ok(status) = Command::new("llvm-rc")
        .args([
            "/fo",
            &out_res.to_string_lossy(),
            &rc.to_string_lossy(),
        ])
        .status()
        && status.success()
    {
        return true;
    }
    false
}

fn find_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = fs::read_dir(kits).ok()?;
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    for dir in versions.into_iter().rev() {
        let candidate = dir.join("x64").join("rc.exe");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}
