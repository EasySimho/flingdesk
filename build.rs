//! Icon and manifest of the Windows program: crisp on every display, modern dialogs.
use std::{env, fs, path::Path, process::Command};

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls"
    version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application></compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
  </windowsSettings></application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=brand/flingdesk.ico");
    if env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    assert_eq!(env::var("CARGO_CFG_TARGET_ENV").as_deref(), Ok("gnu"), "build with --target x86_64-pc-windows-gnu");
    let out = env::var("OUT_DIR").unwrap();
    let (out, version) = (Path::new(&out), env::var("CARGO_PKG_VERSION").unwrap());
    let ico = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("brand/flingdesk.ico");
    let numbers = format!("{},0", version.split('-').next().unwrap().replace('.', ","));
    fs::write(out.join("app.manifest"), MANIFEST).unwrap();
    let ico = ico.display().to_string().replace('\\', "/");
    let rc = format!(
        r#"1 ICON "{ico}"
1 24 "app.manifest"
1 VERSIONINFO FILEVERSION {numbers} PRODUCTVERSION {numbers} FILEOS 0x40004 FILETYPE 1
{{ BLOCK "StringFileInfo" {{ BLOCK "040904B0" {{
  VALUE "ProductName", "Flingdesk"
  VALUE "FileDescription", "Flingdesk"
  VALUE "FileVersion", "{version}"
  VALUE "ProductVersion", "{version}"
  VALUE "LegalCopyright", "GPL-3.0-or-later"
}} }} BLOCK "VarFileInfo" {{ VALUE "Translation", 0x409, 1200 }} }}
"#
    );
    fs::write(out.join("app.rc"), rc).unwrap();
    let windres =
        env::var("WINDRES").unwrap_or(if cfg!(windows) { "windres" } else { "x86_64-w64-mingw32-windres" }.into());
    let ok = Command::new(&windres).current_dir(out).args(["app.rc", "-O", "coff", "-o", "app.o"]).status();
    assert!(ok.is_ok_and(|s| s.success()), "{windres} failed: install mingw-w64");
    println!("cargo:rustc-link-arg={}", out.join("app.o").display());
}
