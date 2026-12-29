//! Linux desktop integration for the AppImage: a menu entry, icons and a `sdrmodem` command in
//! `~/.local`, all pointing at the AppImage file (which self-update replaces in place, so the
//! entry keeps working). Plus the udev rule text for USB access without root.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

/// udev rule giving logged-in users access to RTL-SDR, Airspy and Pluto USB devices.
pub const UDEV_RULES: &str = include_str!("../../../packaging/linux/60-sdrmodem.rules");

const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon/sdrmodem-256.png");
const ICON_SVG: &[u8] = include_bytes!("../../../assets/icon/sdrmodem.svg");
const DESKTOP: &str = include_str!("../../../packaging/linux/sdrmodem.desktop");

struct Paths {
    desktop: PathBuf,
    png: PathBuf,
    svg: PathBuf,
    bin: PathBuf,
}

fn paths() -> Result<Paths> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))?;
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let icons = data.join("icons/hicolor");
    Ok(Paths {
        desktop: data.join("applications/sdrmodem.desktop"),
        png: icons.join("256x256/apps/sdrmodem.png"),
        svg: icons.join("scalable/apps/sdrmodem.svg"),
        bin: home.join(".local/bin/sdrmodem"),
    })
}

/// The running AppImage, if any.
pub fn appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
}

/// AppImageLauncher already integrated this AppImage (its `appimagekit_*` menu entry points at it).
pub fn integrated_by_launcher() -> bool {
    let (Ok(p), Some(img)) = (paths(), appimage()) else {
        return false;
    };
    let img = img.to_string_lossy().into_owned();
    let Some(dir) = p.desktop.parent() else {
        return false;
    };
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("appimagekit_"))
        .any(|e| {
            fs::read_to_string(e.path())
                .map(|s| {
                    s.lines()
                        .any(|l| l.starts_with("Exec=") && l.contains(&img))
                })
                .unwrap_or(false)
        })
}

/// A menu entry for this AppImage exists.
pub fn installed() -> bool {
    let (Ok(p), Some(img)) = (paths(), appimage()) else {
        return false;
    };
    fs::read_to_string(&p.desktop)
        .map(|s| s.contains(&*img.to_string_lossy()))
        .unwrap_or(false)
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Quote for a desktop-entry Exec key.
fn exec_quote(p: &Path) -> String {
    let s = p.to_string_lossy();
    let mut out = String::from("\"");
    for c in s.chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn refresh(p: &Paths) {
    if let Some(apps) = p.desktop.parent() {
        let _ = std::process::Command::new("update-desktop-database")
            .arg("-q")
            .arg(apps)
            .status();
    }
}

/// Add the menu entry, icons and `~/.local/bin/sdrmodem` for the running AppImage.
/// Returns what was done, for the user.
pub fn install() -> Result<Vec<String>> {
    let img = appimage().ok_or_else(|| anyhow!("only available when running the AppImage"))?;
    if integrated_by_launcher() {
        bail!("AppImageLauncher already added this AppImage to the applications menu");
    }
    let p = paths()?;
    // Don't take over the entry of an archive install (install.sh): two copies, one menu entry.
    if let Ok(old) = fs::read_to_string(&p.desktop) {
        if !old.contains(".AppImage") {
            bail!(
                "{} belongs to another sdrmodem installation (install.sh); \
                 remove that first (install.sh --uninstall) or keep using it",
                p.desktop.display()
            );
        }
    }
    let mut done = Vec::new();
    let entry: String = DESKTOP
        .lines()
        .map(|l| {
            if l.starts_with("Exec=") {
                format!("Exec={}", exec_quote(&img))
            } else {
                l.to_string()
            }
        })
        .chain([format!("TryExec={}", img.display())])
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    write(&p.desktop, entry.as_bytes())?;
    write(&p.png, ICON_PNG)?;
    write(&p.svg, ICON_SVG)?;
    done.push(format!("menu entry {}", p.desktop.display()));
    // Command-line link, unless something else (e.g. an archive install) already owns the name.
    match fs::symlink_metadata(&p.bin) {
        Ok(m) if !m.file_type().is_symlink() => done.push(format!(
            "kept the existing {} (not a link); remove it to use the AppImage from a terminal",
            p.bin.display()
        )),
        _ => {
            if let Some(d) = p.bin.parent() {
                fs::create_dir_all(d)?;
            }
            let _ = fs::remove_file(&p.bin);
            #[cfg(unix)]
            std::os::unix::fs::symlink(&img, &p.bin)
                .with_context(|| format!("linking {}", p.bin.display()))?;
            done.push(format!("command {} -> {}", p.bin.display(), img.display()));
        }
    }
    refresh(&p);
    Ok(done)
}

/// Remove what [`install`] added (only links that point at an AppImage).
pub fn uninstall() -> Result<Vec<String>> {
    let p = paths()?;
    let mut done = Vec::new();
    for f in [&p.desktop, &p.png, &p.svg] {
        if f.exists() {
            fs::remove_file(f).with_context(|| format!("removing {}", f.display()))?;
            done.push(format!("removed {}", f.display()));
        }
    }
    if let Ok(target) = fs::read_link(&p.bin) {
        if target.to_string_lossy().ends_with(".AppImage") {
            fs::remove_file(&p.bin)?;
            done.push(format!("removed {}", p.bin.display()));
        }
    }
    if done.is_empty() {
        bail!("nothing to remove");
    }
    refresh(&p);
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(
            exec_quote(Path::new("/home/a b/$x.AppImage")),
            "\"/home/a b/\\$x.AppImage\""
        );
        assert!(DESKTOP.contains("Exec="));
        assert!(UDEV_RULES.contains("SUBSYSTEM"));
    }
}
