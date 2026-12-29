//! Update check and self-update from the project's GitHub Releases.
//!
//! [`check`] asks the GitHub API for the latest published release and compares it with this
//! build. [`install`] downloads the package for the way this copy was installed, verifies it
//! against the release's `SHA256SUMS` (and GitHub's own asset digest when present), then:
//!
//! - **Linux AppImage:** replaces the AppImage file in place (`$APPIMAGE`).
//! - **macOS app:** mounts the `.dmg`, copies `sdrmodem.app` next to the running one and swaps it in.
//! - **Windows installer:** runs the new `setup.exe` silently; the app exits so it can replace files.
//!
//! Other installs (tar.gz / zip archives, source builds, distro packages) only get the notice and
//! a link to the release page. Nothing is checked or downloaded unless the caller asks:
//! the GUI checks at startup when [`Settings::check_at_startup`] is on; headless runs never do.
//!
//! The checksum protects against a damaged or truncated download, not against a compromised
//! GitHub release: the package and its checksum come from the same place.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod desktop;

/// Version of this build.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

/// Name of the checksum file attached to every release.
pub const SUMS_ASSET: &str = "SHA256SUMS";

/// `owner/repo` on GitHub, from the workspace `repository` URL.
pub fn repo() -> &'static str {
    let url = env!("CARGO_PKG_REPOSITORY");
    url.trim_end_matches('/')
        .trim_end_matches(".git")
        .strip_prefix("https://github.com/")
        .unwrap_or("Bipoeman/sdrmodem")
}

/// Release page for people to download by hand.
pub fn releases_page() -> String {
    format!("https://github.com/{}/releases/latest", repo())
}

fn api_base() -> String {
    // For testing against a local server; not documented as a user setting.
    std::env::var("SDRMODEM_UPDATE_API")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://api.github.com".into())
}

// ---------------------------------------------------------------------------------------------
// Versions

/// `major.minor.patch[-pre]`, ordered like semver (a pre-release sorts before its release).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    /// Parse `1.2.3`, `v1.2.3` or `1.2.3-rc.1` (build metadata after `+` is ignored).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('v');
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some(_) => return None,
            None => (s, None),
        };
        let mut it = core.split('.');
        let major = it.next()?.parse().ok()?;
        let minor = it.next()?.parse().ok()?;
        let patch = it.next()?.parse().ok()?;
        if it.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn current() -> Self {
        Self::parse(CURRENT).expect("crate version is semver")
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(o.major, o.minor, o.patch))
            .then_with(|| match (&self.pre, &o.pre) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => cmp_pre(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

/// Semver pre-release order: dot-separated identifiers, numeric ones compared as numbers and
/// sorting before alphanumeric ones.
fn cmp_pre(a: &str, b: &str) -> std::cmp::Ordering {
    let mut x = a.split('.');
    let mut y = b.split('.');
    loop {
        match (x.next(), y.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(p), Some(q)) => {
                let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                    (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                    (Err(_), Err(_)) => p.cmp(q),
                };
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(p) = &self.pre {
            write!(f, "-{p}")?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Release lookup

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// GitHub's own checksum, `sha256:<hex>` (present on assets uploaded since mid 2025).
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub version: Version,
    pub tag: String,
    /// Release notes (Markdown).
    pub notes: String,
    pub page: String,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// Result of an update check.
#[derive(Debug, Clone)]
pub enum Status {
    UpToDate(Release),
    Available(Release),
}

fn agent(body_timeout: Option<Duration>) -> ureq::Agent {
    // ring: builds everywhere without cmake/NASM (aws-lc-rs, ureq's default, needs them on
    // Windows). Its provider is marked deprecated only for lacking post-quantum key exchange.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(provider))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(body_timeout)
        .user_agent(format!("sdrmodem/{CURRENT}"))
        .build()
        .into()
}

/// Ask GitHub for the latest published release (drafts and pre-releases are never offered).
pub fn check() -> Result<Status> {
    let url = format!("{}/repos/{}/releases/latest", api_base(), repo());
    let text = agent(Some(Duration::from_secs(30)))
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => anyhow!("no published release found"),
            ureq::Error::StatusCode(403) | ureq::Error::StatusCode(429) => {
                anyhow!("GitHub refused the request (rate limit); try again later")
            }
            e => anyhow!("{e}"),
        })
        .with_context(|| format!("checking {url}"))?
        .body_mut()
        .read_to_string()
        .context("reading the release information")?;
    let r: ApiRelease = serde_json::from_str(&text).context("unexpected reply from GitHub")?;
    if r.draft || r.prerelease {
        bail!("the latest release is marked draft/pre-release");
    }
    let version = Version::parse(&r.tag_name)
        .ok_or_else(|| anyhow!("release tag {:?} is not a version", r.tag_name))?;
    let release = Release {
        version,
        tag: r.tag_name,
        notes: r.body.unwrap_or_default().trim().replace("\r\n", "\n"),
        page: r.html_url,
        assets: r.assets,
    };
    Ok(if release.version > Version::current() {
        Status::Available(release)
    } else {
        Status::UpToDate(release)
    })
}

// ---------------------------------------------------------------------------------------------
// How this copy was installed

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installation {
    /// Running from an AppImage at this path.
    AppImage(PathBuf),
    /// Running from this macOS `.app` bundle.
    MacApp(PathBuf),
    /// Installed on Windows by the setup program into this folder.
    WindowsInstaller { dir: PathBuf, per_user: bool },
    /// Anything else: only a notice and the release page.
    Manual(String),
}

impl Installation {
    pub fn detect() -> Self {
        let exe = match std::env::current_exe() {
            Ok(p) => p.canonicalize().unwrap_or(p),
            Err(e) => return Self::Manual(format!("cannot locate the program: {e}")),
        };
        if cfg!(target_os = "linux") {
            if let Some(p) = std::env::var_os("APPIMAGE").map(PathBuf::from) {
                if p.is_file() {
                    return Self::AppImage(p);
                }
            }
            return Self::Manual(
                "not running as an AppImage (archive, source or distribution install)".into(),
            );
        }
        if cfg!(target_os = "macos") {
            return match mac_bundle(&exe) {
                Some(app) => Self::MacApp(app),
                None => Self::Manual("not running from sdrmodem.app".into()),
            };
        }
        if cfg!(windows) {
            let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
            if dir.join("unins000.exe").is_file() {
                let per_user = std::env::var_os("LOCALAPPDATA")
                    .map(|l| {
                        let l = PathBuf::from(l);
                        let l = l.canonicalize().unwrap_or(l);
                        exe.starts_with(l)
                    })
                    .unwrap_or(false);
                return Self::WindowsInstaller { dir, per_user };
            }
            return Self::Manual("not installed with the setup program (zip copy)".into());
        }
        Self::Manual("self-update is not supported on this platform".into())
    }

    pub fn can_self_update(&self) -> bool {
        !matches!(self, Self::Manual(_))
    }

    /// Release asset name this installation updates from.
    pub fn asset_name(&self, tag: &str) -> Option<String> {
        match self {
            Self::AppImage(_) => Some(format!(
                "sdrmodem-{tag}-linux-{}.AppImage",
                std::env::consts::ARCH
            )),
            Self::MacApp(_) => (std::env::consts::ARCH == "aarch64")
                .then(|| format!("sdrmodem-{tag}-macos-arm64.dmg")),
            Self::WindowsInstaller { .. } => (std::env::consts::ARCH == "x86_64")
                .then(|| format!("sdrmodem-{tag}-windows-x86_64-setup.exe")),
            Self::Manual(_) => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::AppImage(p) => format!("AppImage {}", p.display()),
            Self::MacApp(p) => format!("app {}", p.display()),
            Self::WindowsInstaller { dir, .. } => format!("installed in {}", dir.display()),
            Self::Manual(why) => why.clone(),
        }
    }
}

/// `…/X.app` for an executable at `…/X.app/Contents/MacOS/<exe>`.
fn mac_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app")
        .then(|| app.to_path_buf())
}

// ---------------------------------------------------------------------------------------------
// Download, verify, apply

/// Download progress, shared with the UI. Set `cancel` to stop the download.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

/// What to do once [`install`] has succeeded.
#[derive(Debug, Clone)]
pub enum Restart {
    /// The new version is in place: start `program args` and exit.
    Relaunch { program: PathBuf, args: Vec<String> },
    /// Start the installer and exit at once so it can replace the files (Windows).
    RunInstaller { program: PathBuf, args: Vec<String> },
}

impl Restart {
    /// Start the new version / the installer. The caller should exit afterwards.
    pub fn spawn(&self) -> Result<()> {
        let (program, args) = match self {
            Self::Relaunch { program, args } | Self::RunInstaller { program, args } => {
                (program, args)
            }
        };
        std::process::Command::new(program)
            .args(args)
            .spawn()
            .with_context(|| format!("starting {}", program.display()))?;
        Ok(())
    }
}

/// Parse a `sha256sum`-style file: `<hex>  <name>` (or `<hex> *<name>`) per line.
pub fn parse_sums(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (hash, name) = l.trim().split_once(char::is_whitespace)?;
            let name = name.trim_start().trim_start_matches('*');
            (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && !name.is_empty())
                .then(|| (hash.to_ascii_lowercase(), name.to_string()))
        })
        .collect()
}

/// Download `release`'s package for `inst`, verify it, and put it in place.
/// The running program keeps working; follow up with [`Restart::spawn`] and exit.
pub fn install(release: &Release, inst: &Installation, progress: &Progress) -> Result<Restart> {
    let name = inst
        .asset_name(&release.tag)
        .ok_or_else(|| anyhow!("no self-update for this installation ({})", inst.describe()))?;
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| anyhow!("release {} has no {name}", release.tag))?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == SUMS_ASSET)
        .ok_or_else(|| anyhow!("release {} has no {SUMS_ASSET}; not updating", release.tag))?;
    let sums = fetch_text(&sums_asset.browser_download_url).context("downloading SHA256SUMS")?;
    let want = parse_sums(&sums)
        .into_iter()
        .find(|(_, n)| *n == name)
        .map(|(h, _)| h)
        .ok_or_else(|| anyhow!("{SUMS_ASSET} has no entry for {name}"))?;
    if let Some(d) = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    {
        if !d.eq_ignore_ascii_case(&want) {
            bail!("{SUMS_ASSET} and GitHub disagree on the checksum of {name}; not updating");
        }
    }
    match inst {
        Installation::AppImage(path) => apply_appimage(asset, &want, path, progress),
        Installation::MacApp(app) => apply_mac(asset, &want, app, progress),
        Installation::WindowsInstaller { per_user, .. } => {
            apply_windows(asset, &want, *per_user, progress)
        }
        Installation::Manual(why) => bail!("no self-update for this installation ({why})"),
    }
}

fn fetch_text(url: &str) -> Result<String> {
    Ok(agent(Some(Duration::from_secs(60)))
        .get(url)
        .call()?
        .body_mut()
        .read_to_string()?)
}

/// Download `asset` to `dest`, checking its SHA-256 against `want`. Removes `dest` on failure.
fn download(asset: &Asset, want: &str, dest: &Path, progress: &Progress) -> Result<()> {
    let r = (|| -> Result<()> {
        let resp = agent(None).get(&asset.browser_download_url).call()?;
        let total = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(asset.size);
        progress.total.store(total, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);
        let mut body = resp.into_body();
        let mut reader = body.with_config().limit(4 << 30).reader();
        let mut file =
            fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if progress.cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let n = reader.read(&mut buf).context("download interrupted")?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            file.write_all(&buf[..n])
                .with_context(|| format!("writing {}", dest.display()))?;
            progress.done.fetch_add(n as u64, Ordering::Relaxed);
        }
        file.sync_all()?;
        let got = hex(&hash.finalize());
        if got != want {
            bail!(
                "checksum mismatch for {} (got {got}, expected {want})",
                asset.name
            );
        }
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(dest);
    }
    r
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Arguments the program was started with (for the relaunch).
fn own_args() -> Vec<String> {
    std::env::args().skip(1).collect()
}

fn apply_appimage(asset: &Asset, want: &str, path: &Path, progress: &Progress) -> Result<Restart> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("AppImage path has no folder"))?;
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    // Same folder, so the final rename is atomic and never crosses file systems.
    let tmp = dir.join(format!(".{file}.update"));
    download(asset, want, &tmp, progress)?;
    let r = (|| -> Result<()> {
        let mut magic = [0u8; 4];
        fs::File::open(&tmp)?.read_exact(&mut magic)?;
        if &magic != b"\x7fELF" {
            bail!("downloaded file is not an AppImage");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r?;
    tracing::info!("updated {} to {}", path.display(), asset.name);
    Ok(Restart::Relaunch {
        program: path.to_path_buf(),
        args: own_args(),
    })
}

fn run(cmd: &str, args: &[&std::ffi::OsStr]) -> Result<()> {
    let out = std::process::Command::new(cmd)
        .args(args)
        .output()
        .with_context(|| format!("running {cmd}"))?;
    if !out.status.success() {
        bail!(
            "{cmd} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn apply_mac(asset: &Asset, want: &str, app: &Path, progress: &Progress) -> Result<Restart> {
    let parent = app
        .parent()
        .ok_or_else(|| anyhow!("app path has no folder"))?
        .to_path_buf();
    let work = std::env::temp_dir().join(format!("sdrmodem-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let r = (|| -> Result<()> {
        let dmg = work.join(&asset.name);
        download(asset, want, &dmg, progress)?;
        let mnt = work.join("mnt");
        fs::create_dir_all(&mnt)?;
        run(
            "hdiutil",
            &[
                "attach".as_ref(),
                "-nobrowse".as_ref(),
                "-readonly".as_ref(),
                "-noautoopen".as_ref(),
                "-mountpoint".as_ref(),
                mnt.as_os_str(),
                dmg.as_os_str(),
            ],
        )?;
        let copied = (|| -> Result<()> {
            let src = mnt.join("sdrmodem.app");
            if !src.join("Contents/MacOS/sdrmodem").is_file() {
                bail!("the disk image has no sdrmodem.app");
            }
            let new = parent.join(".sdrmodem-update.app");
            let _ = fs::remove_dir_all(&new);
            run("ditto", &[src.as_os_str(), new.as_os_str()])
                .with_context(|| format!("copying into {} (is it writable?)", parent.display()))?;
            let old = parent.join(".sdrmodem-old.app");
            let _ = fs::remove_dir_all(&old);
            fs::rename(app, &old).with_context(|| format!("moving {} aside", app.display()))?;
            if let Err(e) = fs::rename(&new, app) {
                let _ = fs::rename(&old, app);
                let _ = fs::remove_dir_all(&new);
                return Err(e).context("putting the new app in place");
            }
            let _ = fs::remove_dir_all(&old);
            Ok(())
        })();
        let _ = run(
            "hdiutil",
            &["detach".as_ref(), mnt.as_os_str(), "-quiet".as_ref()],
        );
        copied
    })();
    let _ = fs::remove_dir_all(&work);
    r?;
    tracing::info!("updated {} to {}", app.display(), asset.name);
    Ok(Restart::Relaunch {
        program: "open".into(),
        args: vec!["-n".into(), app.to_string_lossy().into_owned()],
    })
}

fn apply_windows(
    asset: &Asset,
    want: &str,
    per_user: bool,
    progress: &Progress,
) -> Result<Restart> {
    let setup = std::env::temp_dir().join(&asset.name);
    download(asset, want, &setup, progress)?;
    // /UPDATE=1 makes the installer start sdrmodem again when it is done (see sdrmodem.iss).
    let mut args: Vec<String> = [
        "/SILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
        "/UPDATE=1",
    ]
    .map(String::from)
    .to_vec();
    args.push(
        if per_user {
            "/CURRENTUSER"
        } else {
            "/ALLUSERS"
        }
        .into(),
    );
    Ok(Restart::RunInstaller {
        program: setup,
        args,
    })
}

// ---------------------------------------------------------------------------------------------
// Settings

/// Stored in `<config_dir>/update.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    /// Check for a new release when the GUI starts.
    pub check_at_startup: bool,
    /// A release the user chose to skip (no startup notice for it).
    pub skip_version: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            check_at_startup: true,
            skip_version: None,
        }
    }
}

impl Settings {
    fn path() -> Option<PathBuf> {
        config::config_dir().ok().map(|d| d.join("update.toml"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let p = Self::path().ok_or_else(|| anyhow!("no configuration folder"))?;
        if let Some(d) = p.parent() {
            fs::create_dir_all(d)?;
        }
        fs::write(&p, toml::to_string(self)?)?;
        Ok(())
    }

    /// Startup check wanted: the setting is on and `SDRMODEM_NO_UPDATE_CHECK` is not set
    /// (for packagers and locked-down machines).
    pub fn startup_check(&self) -> bool {
        self.check_at_startup && std::env::var_os("SDRMODEM_NO_UPDATE_CHECK").is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versions() {
        assert_eq!(v("v0.1.9"), v("0.1.9"));
        assert!(v("0.1.10") > v("0.1.9"));
        assert!(v("0.2.0") > v("0.1.99"));
        assert!(v("1.0.0") > v("1.0.0-rc.2"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.2"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha"));
        assert!(v("1.0.0-alpha.1") > v("1.0.0-alpha"));
        assert_eq!(v("1.2.3+build5"), v("1.2.3"));
        for bad in ["", "1.2", "1.2.3.4", "x.y.z", "1.2.3-", "release-test"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
        assert!(Version::parse(CURRENT).is_some());
    }

    #[test]
    fn sums() {
        let h = "a".repeat(64);
        let text = format!(
            "{h}  sdrmodem-v0.2.0-linux-x86_64.AppImage\n{} *sdrmodem-v0.2.0-macos-arm64.dmg\nbad line\n\n",
            "B".repeat(64)
        );
        let s = parse_sums(&text);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], (h, "sdrmodem-v0.2.0-linux-x86_64.AppImage".into()));
        assert_eq!(s[1].0, "b".repeat(64));
        assert_eq!(s[1].1, "sdrmodem-v0.2.0-macos-arm64.dmg");
    }

    #[test]
    fn bundle_path() {
        assert_eq!(
            mac_bundle(Path::new(
                "/Applications/sdrmodem.app/Contents/MacOS/sdrmodem"
            )),
            Some(PathBuf::from("/Applications/sdrmodem.app"))
        );
        assert_eq!(mac_bundle(Path::new("/usr/local/bin/sdrmodem")), None);
    }

    #[test]
    fn asset_names() {
        let a = Installation::AppImage("/x/sdrmodem.AppImage".into());
        assert_eq!(
            a.asset_name("v0.2.0").unwrap(),
            format!("sdrmodem-v0.2.0-linux-{}.AppImage", std::env::consts::ARCH)
        );
        assert!(Installation::Manual("x".into())
            .asset_name("v0.2.0")
            .is_none());
    }

    #[test]
    fn repo_from_manifest() {
        assert_eq!(repo(), "Bipoeman/sdrmodem");
    }

    #[test]
    fn settings_roundtrip() {
        let s = Settings {
            check_at_startup: false,
            skip_version: Some("0.2.0".into()),
        };
        let t: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, t);
        let d: Settings = toml::from_str("").unwrap();
        assert!(d.check_at_startup);
    }
}
