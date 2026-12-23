//! Runtime loading of native SDR libraries, so sdrmodem builds and runs without them and only
//! fails when a device that needs one is used.

use libloading::Library;

use crate::DeviceError;

/// Try each candidate name / path in turn.
pub fn open_first(what: &str, candidates: &[&str]) -> Result<Library, DeviceError> {
    let mut errors = Vec::new();
    for name in candidates {
        // SAFETY: loading a well-known C library; its initialisers have no Rust-side invariants.
        match unsafe { Library::new(name) } {
            Ok(lib) => {
                tracing::debug!("loaded {what} from {name}");
                return Ok(lib);
            }
            Err(e) => errors.push(format!("{name}: {e}")),
        }
    }
    Err(DeviceError::Library(format!(
        "{what} not found (install it, e.g. the {what} package). Tried: {}",
        errors.join("; ")
    )))
}

/// Directories holding libraries bundled with sdrmodem, searched before the system:
/// next to the executable (Windows, unpacked archives), `lib/` beside it (Linux archive),
/// `../lib/sdrmodem` (Linux install) and `../Frameworks` (macOS app bundle).
/// Symlinks are resolved (e.g. a CLI link in /usr/local/bin into the app).
pub fn bundle_dirs() -> Vec<std::path::PathBuf> {
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .map(|p| p.canonicalize().unwrap_or(p))
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
    else {
        return Vec::new();
    };
    [
        exe_dir.clone(),
        exe_dir.join("lib"),
        exe_dir.join("../lib/sdrmodem"),
        exe_dir.join("../Frameworks"),
    ]
    .into_iter()
    .filter(|d| d.is_dir())
    .collect()
}

/// Bare file names a library may have on this platform.
fn file_names(base: &str, unix_versions: &[&str]) -> Vec<String> {
    let mut v = Vec::new();
    if cfg!(target_os = "windows") {
        v.push(format!("{base}.dll"));
        v.push(format!("lib{base}.dll"));
    } else if cfg!(target_os = "macos") {
        v.push(format!("lib{base}.dylib"));
        for ver in unix_versions {
            v.push(format!("lib{base}.{ver}.dylib"));
        }
    } else {
        for ver in unix_versions {
            v.push(format!("lib{base}.so.{ver}"));
        }
        v.push(format!("lib{base}.so"));
    }
    v
}

/// Candidate paths for a library: bundled copies first (consistent, tested versions), then
/// the system's search path and, on macOS, the usual Homebrew / MacPorts prefixes.
pub fn candidates(base: &str, unix_versions: &[&str]) -> Vec<String> {
    let names = file_names(base, unix_versions);
    let mut v = Vec::new();
    for dir in bundle_dirs() {
        for n in &names {
            let p = dir.join(n);
            if p.is_file() {
                v.push(p.display().to_string());
            }
        }
    }
    v.extend(names.iter().cloned());
    if cfg!(target_os = "macos") {
        for dir in ["/opt/homebrew/lib/", "/usr/local/lib/", "/opt/local/lib/"] {
            v.extend(names.iter().map(|n| format!("{dir}{n}")));
        }
    }
    v
}

/// Load a symbol as a plain function pointer.
///
/// # Safety
/// `T` must match the C signature of `name`, and the pointer must not outlive `lib`.
pub unsafe fn sym<T: Copy>(lib: &Library, name: &str) -> Result<T, DeviceError> {
    let cname = format!("{name}\0");
    lib.get::<T>(cname.as_bytes())
        .map(|s| *s)
        .map_err(|e| DeviceError::Library(format!("symbol {name}: {e}")))
}
