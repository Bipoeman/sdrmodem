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

/// Candidate file names for a library across platforms.
pub fn candidates(base: &str, unix_versions: &[&str]) -> Vec<String> {
    let mut v = Vec::new();
    if cfg!(target_os = "windows") {
        v.push(format!("{base}.dll"));
        v.push(format!("lib{base}.dll"));
    } else if cfg!(target_os = "macos") {
        for dir in [
            "",
            "/opt/homebrew/lib/",
            "/usr/local/lib/",
            "/opt/local/lib/",
        ] {
            v.push(format!("{dir}lib{base}.dylib"));
            for ver in unix_versions {
                v.push(format!("{dir}lib{base}.{ver}.dylib"));
            }
        }
        // Bundled next to the executable in release archives.
        // Resolve symlinks (a CLI link in /usr/local/bin into sdrmodem.app/Contents/MacOS).
        if let Some(exe_dir) = std::env::current_exe()
            .ok()
            .map(|p| p.canonicalize().unwrap_or(p))
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        {
            v.push(
                exe_dir
                    .join(format!("lib{base}.dylib"))
                    .display()
                    .to_string(),
            );
        }
    } else {
        for ver in unix_versions {
            v.push(format!("lib{base}.so.{ver}"));
        }
        v.push(format!("lib{base}.so"));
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
