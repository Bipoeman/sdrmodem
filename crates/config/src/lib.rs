//! TOML profiles for sdrmodem.
//!
//! A profile holds one or more devices (one GUI tab each); every device has channels, and every
//! channel has a mode and its own KISS TCP port.
//!
//! ```toml
//! [[device]]
//! name = "2m"
//! kind = "file"
//! input = "recording.cu8"
//! sample_rate = 2400000
//! center_freq = 144800000
//!
//! [[device.channel]]
//! name = "aprs"
//! mode = "afsk1200"
//! freq = 144390000
//! kiss_port = 8001
//! ```

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_KISS_PORT: u16 = 8001;
pub const APP_DIR: &str = "sdrmodem";
/// Default distance between the device centre and the first channel (live devices).
pub const CENTER_OFFSET_HZ: f64 = 250_000.0;

#[derive(thiserror::Error, Debug)]
pub enum ConfigError {
    #[error("cannot read profile {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid profile {path}: {source}")]
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("invalid profile: {0}")]
    Invalid(String),
    #[error("no configuration directory found for this platform")]
    NoConfigDir,
}

pub type Result<T> = std::result::Result<T, ConfigError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    File,
    Airspy,
    Rtlsdr,
    Pluto,
}

impl std::str::FromStr for DeviceKind {
    type Err = ConfigError;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "file" => DeviceKind::File,
            "airspy" => DeviceKind::Airspy,
            "rtlsdr" | "rtl" | "rtl-sdr" => DeviceKind::Rtlsdr,
            "pluto" | "plutosdr" => DeviceKind::Pluto,
            other => {
                return Err(ConfigError::Invalid(format!(
                    "unknown device kind '{other}'"
                )))
            }
        })
    }
}

/// Modulation + baud. More modes are added per phase (see TODO.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Bell 202 AFSK, 1200 baud (APRS).
    Afsk1200,
}

impl std::str::FromStr for Mode {
    type Err = ConfigError;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "afsk1200" | "afsk" | "1200" => Ok(Mode::Afsk1200),
            other => Err(ConfigError::Invalid(format!(
                "unknown or not yet supported mode '{other}' (available: afsk1200)"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfig {
    #[serde(default)]
    pub name: Option<String>,
    pub mode: Mode,
    /// Absolute channel frequency in Hz (IQ sources).
    #[serde(default)]
    pub freq: Option<f64>,
    /// Offset from the device centre in Hz (IQ sources); used when `freq` is absent.
    #[serde(default)]
    pub offset: Option<f64>,
    /// KISS TCP port; assigned sequentially from 8001 when omitted.
    #[serde(default)]
    pub kiss_port: Option<u16>,
    /// Bind address for the KISS server. Defaults to localhost: KISS has no authentication.
    #[serde(default)]
    pub kiss_bind: Option<IpAddr>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl ChannelConfig {
    pub fn new(mode: Mode) -> Self {
        Self {
            name: None,
            mode,
            freq: None,
            offset: None,
            kiss_port: None,
            kiss_bind: None,
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    #[serde(default)]
    pub name: Option<String>,
    pub kind: DeviceKind,
    /// File source: input path.
    #[serde(default)]
    pub input: Option<PathBuf>,
    /// File source: format override (wav, flac, cu8, cs8, cs16, cf32, sigmf).
    #[serde(default)]
    pub format: Option<String>,
    /// File source: audio channel (left, right, mix, iq).
    #[serde(default)]
    pub audio_channel: Option<String>,
    /// File source: pace playback at the real sample rate instead of as fast as possible.
    #[serde(default)]
    pub realtime: bool,
    #[serde(default)]
    pub sample_rate: Option<f64>,
    #[serde(default)]
    pub center_freq: Option<f64>,
    /// Live devices: select by serial number (exact or suffix match).
    #[serde(default)]
    pub serial: Option<String>,
    /// Live devices: select by enumeration index (when no serial is given).
    #[serde(default)]
    pub index: Option<u32>,
    /// Backend-specific settings (gains, bias-tee, ...). See `sdrmodem --list-devices -v`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, toml::Value>,
    #[serde(default, rename = "channel")]
    pub channels: Vec<ChannelConfig>,
}

impl DeviceConfig {
    pub fn new(kind: DeviceKind) -> Self {
        Self {
            name: None,
            kind,
            input: None,
            format: None,
            audio_channel: None,
            realtime: false,
            sample_rate: None,
            center_freq: None,
            serial: None,
            index: None,
            params: BTreeMap::new(),
            channels: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    #[serde(default, rename = "device")]
    pub devices: Vec<DeviceConfig>,
}

impl Profile {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let mut p: Profile = toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: path.to_path_buf(),
            source: Box::new(e),
        })?;
        // Relative input paths are relative to the profile file.
        if let Some(dir) = path.parent() {
            for d in &mut p.devices {
                if let Some(input) = &d.input {
                    if input.is_relative() && !dir.as_os_str().is_empty() {
                        d.input = Some(dir.join(input));
                    }
                }
            }
        }
        Ok(p)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("profile serialises")
    }

    /// Fill defaults (names, sequential KISS ports) and check consistency.
    pub fn finalize(&mut self) -> Result<()> {
        if self.devices.is_empty() {
            return Err(ConfigError::Invalid("no [[device]] defined".into()));
        }
        let mut used: Vec<u16> = self
            .devices
            .iter()
            .flat_map(|d| d.channels.iter().filter_map(|c| c.kiss_port))
            .collect();
        let mut next = DEFAULT_KISS_PORT;
        for (di, d) in self.devices.iter_mut().enumerate() {
            if d.name.is_none() {
                d.name = Some(format!("dev{di}"));
            }
            if d.channels.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "device '{}' has no channels",
                    d.name.as_deref().unwrap_or("")
                )));
            }
            if d.kind == DeviceKind::File && d.input.is_none() {
                return Err(ConfigError::Invalid("file device needs 'input'".into()));
            }
            if d.kind != DeviceKind::File && d.center_freq.is_none() {
                // Default the centre 250 kHz above the first channel, so the channel stays clear
                // of the DC spike that zero-IF receivers (RTL-SDR) have at the centre.
                d.center_freq = d.channels.iter().find_map(|c| c.freq).map(|f| f + CENTER_OFFSET_HZ);
                if d.center_freq.is_none() {
                    return Err(ConfigError::Invalid(format!(
                        "device '{}' needs center_freq (or a channel freq)",
                        d.name.as_deref().unwrap_or("")
                    )));
                }
            }
            let dname = d.name.clone().unwrap_or_default();
            for (ci, c) in d.channels.iter_mut().enumerate() {
                if c.name.is_none() {
                    c.name = Some(format!("{dname}-ch{ci}"));
                }
                if c.kiss_port.is_none() {
                    while used.contains(&next) {
                        next += 1;
                    }
                    c.kiss_port = Some(next);
                    used.push(next);
                }
            }
        }
        let mut ports: Vec<(u16, Option<IpAddr>)> = self
            .devices
            .iter()
            .flat_map(|d| {
                d.channels
                    .iter()
                    .map(|c| (c.kiss_port.unwrap(), c.kiss_bind))
            })
            .collect();
        ports.sort();
        if let Some(w) = ports.windows(2).find(|w| w[0].0 == w[1].0) {
            return Err(ConfigError::Invalid(format!(
                "KISS port {} used by more than one channel",
                w[0].0
            )));
        }
        Ok(())
    }
}

/// Platform configuration directory: `~/.config/sdrmodem`, `~/Library/Application Support/sdrmodem`,
/// `%APPDATA%\sdrmodem`.
pub fn config_dir() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|b| b.config_dir().join(APP_DIR))
        .ok_or(ConfigError::NoConfigDir)
}

/// Resolve a `-c` argument: a bare name (`aprs`) maps to `<config_dir>/profiles/aprs.toml`;
/// anything containing a path separator or ending in `.toml` is used as given.
pub fn resolve_profile(arg: &str) -> Result<PathBuf> {
    resolve_profile_in(arg, &config_dir()?)
}

pub fn resolve_profile_in(arg: &str, config_dir: &Path) -> Result<PathBuf> {
    let is_path =
        arg.contains('/') || arg.contains(std::path::MAIN_SEPARATOR) || arg.ends_with(".toml");
    if is_path {
        Ok(PathBuf::from(arg))
    } else {
        Ok(config_dir.join("profiles").join(format!("{arg}.toml")))
    }
}

/// Parse a frequency with optional suffix: `144390000`, `144.39M`, `144390k`, `2.4G`, `1.5e6`.
pub fn parse_freq(s: &str) -> Option<f64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1e3),
        'm' | 'M' => (&s[..s.len() - 1], 1e6),
        'g' | 'G' => (&s[..s.len() - 1], 1e9),
        _ => (s, 1.0),
    };
    num.trim()
        .parse::<f64>()
        .ok()
        .map(|v| v * mult)
        .filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_name_resolution() {
        let dir = Path::new("/cfg/sdrmodem");
        assert_eq!(
            resolve_profile_in("aprs", dir).unwrap(),
            dir.join("profiles").join("aprs.toml")
        );
        assert_eq!(
            resolve_profile_in("./aprs.toml", dir).unwrap(),
            PathBuf::from("./aprs.toml")
        );
        assert_eq!(
            resolve_profile_in("aprs.toml", dir).unwrap(),
            PathBuf::from("aprs.toml")
        );
        assert_eq!(
            resolve_profile_in("/etc/x", dir).unwrap(),
            PathBuf::from("/etc/x")
        );
    }

    #[test]
    fn freq_parsing() {
        assert_eq!(parse_freq("144.39M"), Some(144_390_000.0));
        assert_eq!(parse_freq("2400k"), Some(2_400_000.0));
        assert_eq!(parse_freq("1.5e6"), Some(1_500_000.0));
        assert_eq!(parse_freq("2.4G"), Some(2_400_000_000.0));
        assert_eq!(parse_freq("abc"), None);
    }

    #[test]
    fn parse_and_finalize() {
        let text = r#"
            [[device]]
            kind = "file"
            input = "x.cu8"
            sample_rate = 2400000
            center_freq = 144800000

            [[device.channel]]
            mode = "afsk1200"
            freq = 144390000

            [[device.channel]]
            mode = "afsk1200"
            offset = 25000
            kiss_port = 8001
        "#;
        let mut p: Profile = toml::from_str(text).unwrap();
        p.finalize().unwrap();
        let ch = &p.devices[0].channels;
        assert_eq!(ch[1].kiss_port, Some(8001));
        assert_eq!(
            ch[0].kiss_port,
            Some(8002),
            "auto port skips explicitly used ones"
        );
        assert_eq!(ch[0].name.as_deref(), Some("dev0-ch0"));
        // Round trip.
        let again: Profile = toml::from_str(&p.to_toml()).unwrap();
        assert_eq!(again, p);
    }

    #[test]
    fn live_center_defaults_off_channel() {
        let mut d = DeviceConfig::new(DeviceKind::Rtlsdr);
        let mut c = ChannelConfig::new(Mode::Afsk1200);
        c.freq = Some(144_390_000.0);
        d.channels.push(c);
        let mut p = Profile { devices: vec![d] };
        p.finalize().unwrap();
        assert_eq!(p.devices[0].center_freq, Some(144_640_000.0));
    }

    #[test]
    fn duplicate_ports_rejected() {
        let mut d = DeviceConfig::new(DeviceKind::File);
        d.input = Some("a.wav".into());
        let mut c = ChannelConfig::new(Mode::Afsk1200);
        c.kiss_port = Some(9000);
        d.channels = vec![c.clone(), c];
        let mut p = Profile { devices: vec![d] };
        assert!(p.finalize().is_err());
    }

    #[test]
    fn unknown_keys_rejected() {
        assert!(toml::from_str::<Profile>("[[device]]\nkind=\"file\"\nbogus=1\n").is_err());
    }
}
