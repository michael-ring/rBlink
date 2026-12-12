use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target = std::env::var("TARGET")?;
    println!("cargo:rustc-env=RBLINK_TARGET={target}");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        windows_resources()?;
    }
    Ok(())
}

/// Embeds the icon and version information in `rblink.exe`, so Explorer,
/// the taskbar and "Apps & features" show them. The resource script is
/// compiled with `zig rc` (zig is already needed for the Windows build) and
/// the `.res` file is passed to the linker. Without zig the executable is
/// built without resources and a warning is printed.
fn windows_resources() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    let icon = manifest.join("assets").join("rBlink.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let version = std::env::var("CARGO_PKG_VERSION")?;
    let numbers: Vec<u16> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    let [major, minor, patch] = [0, 1, 2].map(|i| numbers.get(i).copied().unwrap_or(0));
    let icon_path = icon.display().to_string().replace('\\', "\\\\");
    let script = format!(
        r#"1 ICON "{icon_path}"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Michael Ring"
      VALUE "FileDescription", "rBlink"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "rblink"
      VALUE "OriginalFilename", "rblink.exe"
      VALUE "ProductName", "rBlink"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let rc = out.join("rblink.rc");
    let res = out.join("rblink.res");
    std::fs::write(&rc, script)?;
    let status = std::process::Command::new("zig")
        .arg("rc")
        .arg(&rc)
        .arg(&res)
        .status();
    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bins={}", res.display());
        }
        Ok(status) => {
            println!("cargo:warning=zig rc failed ({status}); rblink.exe has no icon");
        }
        Err(error) => {
            println!("cargo:warning=zig not found ({error}); rblink.exe has no icon");
        }
    }
    Ok(())
}
