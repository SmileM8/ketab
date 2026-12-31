//! Build script for Ketab.
//!
//! On Windows this embeds `distro/ketab.ico` and the version metadata into the
//! executable, so every fresh `cargo build` produces a `ketab.exe` whose icon
//! shows in Explorer, the taskbar, Alt-Tab and shortcuts. Other targets (and
//! cross-compiles to non-Windows targets) skip resource embedding entirely.
//!
//! Resources are compiled offline by the Windows SDK's `rc.exe` through the
//! `winresource` crate; no network access is needed.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=distro/ketab.ico");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if let Err(err) = embed_windows_resources() {
            panic!(
                "failed to embed Ketab's Windows icon and version resources: {err}\n\
                 Install the Windows SDK (which provides rc.exe) or set RC_PATH to the \
                 full path of rc.exe, then rebuild with `cargo build --offline`."
            );
        }
    }
}

#[cfg(windows)]
fn embed_windows_resources() -> Result<(), String> {
    use std::path::PathBuf;

    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| "CARGO_MANIFEST_DIR is not set; run this through Cargo".to_string())?;
    let icon = manifest_dir.join("distro").join("ketab.ico");
    if !icon.is_file() {
        return Err(format!(
            "icon {} does not exist; regenerate it with `cargo run --offline -- --icon distro/ketab.ico`",
            icon.display()
        ));
    }
    let icon = icon
        .to_str()
        .ok_or_else(|| format!("icon path {} is not valid UTF-8", icon.display()))?
        .to_string();
    let version = std::env::var("CARGO_PKG_VERSION")
        .map_err(|e| format!("CARGO_PKG_VERSION is unavailable: {e}"))?;

    let mut res = winresource::WindowsResource::new();
    res.set_icon(&icon)
        .set("ProductName", "Ketab")
        .set("FileDescription", "Ketab - fast, light document reader")
        .set("FileVersion", &version)
        .set("ProductVersion", &version)
        .set("InternalName", "ketab.exe")
        .set("OriginalFilename", "ketab.exe")
        // en-US strings, independent of the build machine's locale.
        .set_language(0x0409);
    // Give winresource an explicit rc.exe directory when we can find one.
    // (RC_PATH and WindowsSdkVerBinPath are honoured by winresource itself;
    // this also covers a Windows SDK that is installed but not registered.)
    if let Some(dir) = find_rc_dir() {
        res.set_toolkit_path(&dir.to_string_lossy());
    }

    res.compile().map_err(|err| match find_rc_dir() {
        Some(dir) => format!(
            "winresource could not compile the resource script for {icon}: {err} \
             (resource compiler: {})",
            dir.join("rc.exe").display()
        ),
        None => format!(
            "winresource could not compile the resource script for {icon}: {err} \
             (rc.exe was not found; install the Windows SDK or set RC_PATH)"
        ),
    })
}

/// Directory containing a usable `rc.exe`, if one can be located without a
/// network or a developer command prompt.
#[cfg(windows)]
fn find_rc_dir() -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};

    fn rc_in(dir: &Path) -> Option<PathBuf> {
        let rc = dir.join("rc.exe");
        rc.is_file().then_some(dir.to_path_buf())
    }

    // 1. Explicit overrides. winresource reads RC_PATH as the executable and
    //    WindowsSdkVerBinPath as the versioned bin directory.
    if let Some(rc) = std::env::var_os("RC_PATH") {
        let rc = PathBuf::from(rc);
        if rc.is_file() {
            if let Some(dir) = rc.parent().filter(|d| !d.as_os_str().is_empty()) {
                return Some(dir.to_path_buf());
            }
        }
    }
    let mut bins: Vec<PathBuf> = Vec::new();
    if let Some(bin) = std::env::var_os("WindowsSdkVerBinPath") {
        bins.push(PathBuf::from(bin));
    }

    // 2. The standard Windows 10/11 SDK layout:
    //    <Program Files (x86)>\Windows Kits\10\bin\<version>\<arch>\rc.exe
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(root) = std::env::var_os(var) else {
            continue;
        };
        let bin = PathBuf::from(root)
            .join("Windows Kits")
            .join("10")
            .join("bin");
        let Ok(entries) = std::fs::read_dir(&bin) else {
            continue;
        };
        let mut versions: Vec<(Vec<u32>, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let parts: Option<Vec<u32>> = name.split('.').map(|p| p.parse().ok()).collect();
            if let Some(parts) = parts {
                versions.push((parts, entry.path()));
            }
        }
        // Newest SDK first, like winresource itself.
        versions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        bins.extend(versions.into_iter().map(|(_, path)| path));
    }

    let arch_dirs: &[&str] = match std::env::consts::ARCH {
        "aarch64" => &["arm64", "x64", "x86"],
        "x86" => &["x86"],
        _ => &["x64", "x86"],
    };
    for bin in &bins {
        for arch in arch_dirs {
            if let Some(dir) = rc_in(&bin.join(arch)) {
                return Some(dir);
            }
        }
        if let Some(dir) = rc_in(bin) {
            return Some(dir);
        }
    }

    // 3. Last resort: an rc.exe already on PATH.
    std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).find_map(|dir| rc_in(&dir)))
}
