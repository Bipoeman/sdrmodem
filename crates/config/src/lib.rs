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
    /// RTL-SDR served over the network by `rtl_tcp`; `serial` holds `host[:port]`.
    #[serde(rename = "rtl_tcp", alias = "rtltcp")]
    RtlTcp,
    /// Airspy SpyServer; `serial` holds `host[:port]`.
    SpyServer,
    /// SoapySDR device, typically SoapyRemote; `serial` holds `host[:port]` or Soapy args.
    Soapy,
}

impl std::str::FromStr for DeviceKind {
    type Err = ConfigError;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "file" => DeviceKind::File,
            "airspy" => DeviceKind::Airspy,
            "rtlsdr" | "rtl" | "rtl-sdr" => DeviceKind::Rtlsdr,
            "pluto" | "plutosdr" => DeviceKind::Pluto,
            "rtl_tcp" | "rtltcp" | "rtl-tcp" => DeviceKind::RtlTcp,
            "spyserver" | "spy" => DeviceKind::SpyServer,
            "soapy" | "soapysdr" | "soapyremote" => DeviceKind::Soapy,
            other => {
                return Err(ConfigError::Invalid(format!(
                    "unknown device kind '{other}'"
                )))
            }
        })
    }
}

/// Modulation + baud (+ framing family). More modes are added per phase (see TODO.md).
///
/// AX.25-family modes (AFSK, G3RUH, GMSK) decode plain AX.25, FX.25 and IL2P simultaneously.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Bell 202 AFSK 1200 baud (VHF APRS / packet), via FM.
    #[serde(alias = "afsk")]
    Afsk1200,
    /// HF packet: AFSK 1600/1800 Hz, 300 baud, via SSB (USB).
    Afsk300,
    /// V.23 AFSK 1300/2100 Hz, 1200 baud, via FM.
    V23,
    /// G3RUH/K9NG scrambled FSK via FM, 4800 baud.
    G3ruh4800,
    /// G3RUH/K9NG scrambled FSK via FM, 9600 baud.
    #[serde(alias = "g3ruh", alias = "9600")]
    G3ruh9600,
    /// G3RUH/K9NG scrambled FSK via FM, 19200 baud.
    G3ruh19200,
    /// GMSK/GFSK (satellites), configurable baud in the channel's `[gmsk]` table.
    #[serde(alias = "gfsk")]
    Gmsk,
    /// Dire Wolf-compatible 2400 bit/s QPSK (V.26B) on an 1800 Hz audio carrier, via FM.
    #[serde(alias = "2400")]
    Qpsk2400,
    /// BPSK directly on the RF carrier (satellites), settings in `[psk]`.
    Bpsk,
    /// Differential QPSK (V.26B mapping) directly on the RF carrier, settings in `[psk]`.
    Qpsk,
    /// Semtech SX127x / RFM9x FSK/GFSK packet mode. Parameters in the channel's `[sx127x]` table.
    #[serde(
        alias = "sx1276",
        alias = "sx1278",
        alias = "rfm9x",
        alias = "rfm95",
        alias = "rfm96",
        alias = "rfm98"
    )]
    Sx127x,
    /// LoRa chirp spread spectrum (SX127x / SX126x LoRa modem). Parameters in `[lora]`.
    #[serde(alias = "lora_sx127x", alias = "css")]
    Lora,
}

impl Mode {
    pub const ALL: [Mode; 12] = [
        Mode::Afsk1200,
        Mode::Afsk300,
        Mode::V23,
        Mode::G3ruh4800,
        Mode::G3ruh9600,
        Mode::G3ruh19200,
        Mode::Gmsk,
        Mode::Qpsk2400,
        Mode::Bpsk,
        Mode::Qpsk,
        Mode::Sx127x,
        Mode::Lora,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Mode::Afsk1200 => "afsk1200",
            Mode::Afsk300 => "afsk300",
            Mode::V23 => "v23",
            Mode::G3ruh4800 => "g3ruh4800",
            Mode::G3ruh9600 => "g3ruh9600",
            Mode::G3ruh19200 => "g3ruh19200",
            Mode::Gmsk => "gmsk",
            Mode::Qpsk2400 => "qpsk2400",
            Mode::Bpsk => "bpsk",
            Mode::Qpsk => "qpsk",
            Mode::Sx127x => "sx127x",
            Mode::Lora => "lora",
        }
    }

    /// AX.25 / FX.25 / IL2P framing (everything except SX127x FSK and LoRa).
    pub fn is_ax25(self) -> bool {
        !matches!(self, Mode::Sx127x | Mode::Lora)
    }
}

impl std::str::FromStr for Mode {
    type Err = ConfigError;
    fn from_str(s: &str) -> Result<Self> {
        let v = toml::Value::String(s.to_ascii_lowercase());
        Mode::deserialize(v).map_err(|_| {
            let all: Vec<&str> = Mode::ALL.iter().map(|m| m.label()).collect();
            ConfigError::Invalid(format!(
                "unknown mode '{s}' (available: {})",
                all.join(", ")
            ))
        })
    }
}

/// Receive framing (link layer) for the FSK/PSK modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RxFraming {
    /// AX.25 + FX.25 + IL2P (all decoded in parallel).
    #[default]
    Ax25,
    /// GomSpace AX100 mode 5: G3RUH-scrambled, length byte + CCSDS Reed-Solomon.
    #[serde(alias = "ax100-rs")]
    Ax100Rs,
    /// GomSpace AX100 mode 6: ASM + Golay length field, CCSDS scrambler + Reed-Solomon.
    #[serde(alias = "ax100-asm", alias = "ax100_asm_golay")]
    Ax100Asm,
    /// CCSDS concatenated: K=7 r=1/2 convolutional + ASM + randomizer + RS. Settings in `[ccsds]`.
    #[serde(alias = "ccsds-concat", alias = "ccsds_concatenated")]
    CcsdsConcat,
}

/// CCSDS concatenated framing settings (`framing = "ccsds_concat"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CcsdsConfig {
    /// Data bytes per frame (223 for a full RS codeword).
    pub frame_size: usize,
    /// "dual" (CCSDS standard) or "conventional".
    pub rs_basis: String,
    /// "ccsds" or "nasa-dsn" convolutional symbol order.
    pub convolutional: String,
    /// Differential precoding of the data (decoded after Viterbi).
    pub differential: bool,
    pub scrambler: bool,
    pub rs: bool,
    pub interleave: usize,
}

impl Default for CcsdsConfig {
    fn default() -> Self {
        Self {
            frame_size: 223,
            rs_basis: "dual".into(),
            convolutional: "ccsds".into(),
            differential: false,
            scrambler: true,
            rs: true,
            interleave: 1,
        }
    }
}

/// Link-layer framing used for transmission (reception always decodes all of them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TxFraming {
    #[default]
    Ax25,
    Fx25,
    Il2p,
}

/// Per-channel transmit settings (`[device.channel.tx]`). TX also requires the device to be
/// armed and the TX frequency to lie inside `tx_ranges`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TxConfig {
    /// Accept frames from KISS clients for transmission on this channel.
    pub enabled: bool,
    /// TX mode if different from the RX mode (e.g. listen 1200, send 9600).
    pub mode: Option<Mode>,
    pub framing: TxFraming,
    /// FX.25 check bytes: 16, 32 or 64.
    pub fx25_check: u8,
    /// IL2P: 16 parity symbols per block (stronger FEC).
    pub il2p_max_fec: bool,
    /// Key-up delay sent as flags/preamble before data (KISS TXDELAY).
    pub txdelay_ms: u32,
    pub txtail_ms: u32,
    /// p-persistence 0..255 (KISS PERSIST); 63 ≈ 25 %.
    pub persist: u8,
    pub slottime_ms: u32,
    /// Transmit without waiting for a clear channel (satellite operation).
    pub full_duplex: bool,
    /// FM deviation in Hz (default per mode).
    pub deviation: Option<f64>,
    /// Watchdog: longest allowed single transmission.
    pub max_tx_s: f64,
}

impl Default for TxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: None,
            framing: TxFraming::Ax25,
            fx25_check: 16,
            il2p_max_fec: true,
            txdelay_ms: 300,
            txtail_ms: 30,
            persist: 63,
            slottime_ms: 100,
            full_duplex: false,
            deviation: None,
            max_tx_s: 10.0,
        }
    }
}

/// RF-PSK settings (`mode = "bpsk"` / `"qpsk"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PskConfig {
    /// Bit rate (QPSK carries 2 bits per symbol).
    pub baud: f64,
    /// G3RUH scrambler (amateur BPSK satellites with AX.25 usually use it).
    pub scrambler: bool,
    /// RRC roll-off of the matched filter.
    pub rrc_beta: f64,
    /// Expected carrier error (residual Doppler), widens the channel filter.
    pub freq_tolerance: f64,
    /// Audio carrier (Hz) when the input is SSB audio instead of IQ.
    pub audio_carrier: f64,
    /// BPSK only: differential detection (default, robust to phase noise / fast Doppler)
    /// instead of coherent (≈1 dB better in clean conditions).
    pub differential: bool,
}

impl Default for PskConfig {
    fn default() -> Self {
        Self {
            baud: 1200.0,
            scrambler: true,
            rrc_beta: 0.35,
            freq_tolerance: 2000.0,
            audio_carrier: 1500.0,
            differential: true,
        }
    }
}

/// GMSK/GFSK settings (`mode = "gmsk"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GmskConfig {
    pub baud: f64,
    /// Deviation in Hz; default baud/4 (modulation index 0.5 = MSK).
    pub deviation: Option<f64>,
    /// Expected carrier error (Doppler residue, crystals), widens the channel filter.
    pub freq_tolerance: f64,
    /// G3RUH scrambler (most amateur GMSK satellites use it).
    pub scrambler: bool,
    pub invert: bool,
}

impl Default for GmskConfig {
    fn default() -> Self {
        Self {
            baud: 9600.0,
            deviation: None,
            freq_tolerance: 5000.0,
            scrambler: true,
            invert: false,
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
    /// Settings for `mode = "sx127x"` (defaults = SX127x power-on register values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sx127x: Option<Sx127xConfig>,
    /// Settings for `mode = "gmsk"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gmsk: Option<GmskConfig>,
    /// Settings for `mode = "lora"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lora: Option<LoraConfig>,
    /// Receive framing (default AX.25 family). Satellites with GomSpace radios use AX100.
    #[serde(default, skip_serializing_if = "is_default_framing")]
    pub framing: RxFraming,
    /// Settings for `framing = "ccsds_concat"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ccsds: Option<CcsdsConfig>,
    /// Settings for `mode = "bpsk"` / `"qpsk"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psk: Option<PskConfig>,
    /// Automatic frequency control: follow the measured carrier offset (FM modes).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub afc: bool,
    /// Maximum AFC pull from the configured frequency, Hz.
    #[serde(default = "default_afc_range")]
    pub afc_range: f64,
    /// Transmit frequency (Hz); defaults to the RX frequency (simplex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_freq: Option<f64>,
    /// rigctld-compatible server port for this channel (Gpredict Doppler control). Off if unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rigctl_port: Option<u16>,
    /// Bind address for the rigctld server (default 127.0.0.1; the protocol has no auth).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rigctl_bind: Option<IpAddr>,
    /// Transmit settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx: Option<TxConfig>,
}

fn is_default_framing(f: &RxFraming) -> bool {
    *f == RxFraming::Ax25
}

fn default_afc_range() -> f64 {
    5_000.0
}

/// LoRa modem settings, mirroring the SX127x LoRa registers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LoraConfig {
    /// Spreading factor 6..12 (SF6 needs the implicit header).
    pub sf: u8,
    /// Bandwidth in Hz: 7800, 10400, 15600, 20800, 31250, 41700, 62500, 125000, 250000, 500000.
    pub bandwidth: f64,
    /// Coding rate denominator: 5..8 for 4/5..4/8 (TX, and RX with the implicit header).
    pub coding_rate: u8,
    /// Sync word as hex ("12" private networks, "34" LoRaWAN).
    pub sync_word: String,
    /// Preamble length in symbols (TX). The receiver accepts any length from 5.
    pub preamble: u16,
    /// Implicit header: no header on air; length, coding rate and CRC must be configured.
    pub implicit_header: bool,
    /// Payload length in bytes for the implicit header.
    pub length: u16,
    /// Payload CRC (TX; RX with the implicit header).
    pub crc: bool,
    /// Low-data-rate optimisation: "auto" (symbols longer than 16 ms, like the chip), "on", "off".
    pub ldro: String,
    /// Inverted IQ (LoRaWAN downlinks).
    pub invert_iq: bool,
}

impl Default for LoraConfig {
    fn default() -> Self {
        Self {
            sf: 7,
            bandwidth: 125_000.0,
            coding_rate: 5,
            sync_word: "12".into(),
            preamble: 8,
            implicit_header: false,
            length: 16,
            crc: true,
            ldro: "auto".into(),
            invert_iq: false,
        }
    }
}

impl LoraConfig {
    pub const BANDWIDTHS: [f64; 10] = [
        7_800.0, 10_400.0, 15_600.0, 20_800.0, 31_250.0, 41_700.0, 62_500.0, 125_000.0, 250_000.0,
        500_000.0,
    ];

    pub fn sync_byte(&self) -> Result<u8> {
        let h = self.sync_word.trim().trim_start_matches("0x");
        u8::from_str_radix(h, 16).map_err(|_| {
            ConfigError::Invalid(format!(
                "lora sync_word '{}' must be one hex byte",
                self.sync_word
            ))
        })
    }

    /// Low-data-rate optimisation after resolving "auto".
    pub fn ldro_on(&self) -> bool {
        match self.ldro.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" => true,
            "off" | "false" | "0" => false,
            _ => (1u32 << self.sf.clamp(6, 12)) as f64 / self.bandwidth > 0.016,
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.sync_byte()?;
        let bad = |m: String| Err(ConfigError::Invalid(m));
        if !(6..=12).contains(&self.sf) {
            return bad(format!("lora sf {} outside 6..12", self.sf));
        }
        if self.sf == 6 && !self.implicit_header {
            return bad("lora sf 6 needs implicit_header = true".into());
        }
        if !(5..=8).contains(&self.coding_rate) {
            return bad(format!(
                "lora coding_rate {} must be 5..8 (4/5..4/8)",
                self.coding_rate
            ));
        }
        if !(7_000.0..=500_000.0).contains(&self.bandwidth) {
            return bad(format!(
                "lora bandwidth {} outside 7.8k..500k",
                self.bandwidth
            ));
        }
        if !(1..=255).contains(&self.length) {
            return bad(format!("lora length {} outside 1..255", self.length));
        }
        if !(5..=1000).contains(&self.preamble) {
            return bad(format!("lora preamble {} outside 5..1000", self.preamble));
        }
        if !["auto", "on", "off", "true", "false", "1", "0"]
            .contains(&self.ldro.to_ascii_lowercase().as_str())
        {
            return bad(format!("lora ldro '{}' must be auto, on or off", self.ldro));
        }
        Ok(())
    }
}

/// SX127x FSK packet-engine settings, mirroring the chip's registers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sx127xConfig {
    /// Bit rate in bit/s (RegBitrate). Power-on default 4800.
    pub bitrate: f64,
    /// Frequency deviation in Hz (RegFdev). Power-on default 5000.
    pub deviation: f64,
    /// Expected carrier frequency error in Hz (crystal tolerance of both ends); widens the
    /// channel filter.
    pub freq_tolerance: f64,
    /// Sync word as hex, 1–8 bytes (RegSyncValue1..8 × SyncSize+1). Default "01010101".
    pub sync_word: String,
    /// Sync-word bit errors tolerated.
    pub sync_errors: u32,
    /// "variable" (length byte) or the fixed payload length in bytes (address included).
    pub length: Sx127xLength,
    /// An address byte follows the length byte (AddressFiltering != off).
    pub address: bool,
    /// "ccitt", "ibm" or "none".
    pub crc: String,
    /// PN9 data whitening (DcFree = whitening).
    pub whitening: bool,
    /// Swap the meaning of +/- deviation.
    pub invert: bool,
    /// Alternating preamble bits required right before the sync word (like the chip's
    /// RegPreambleDetect); filters false syncs on noise. 0 disables the check.
    pub preamble_detect: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Sx127xLength {
    Fixed(u16),
    Variable(String),
}

impl Default for Sx127xConfig {
    fn default() -> Self {
        Self {
            bitrate: 4800.0,
            deviation: 5000.0,
            freq_tolerance: 10_000.0,
            sync_word: "01010101".into(),
            sync_errors: 0,
            length: Sx127xLength::Variable("variable".into()),
            address: false,
            crc: "ccitt".into(),
            whitening: false,
            invert: false,
            preamble_detect: 8,
        }
    }
}

impl Sx127xConfig {
    /// Sync word bytes.
    pub fn sync_bytes(&self) -> Result<Vec<u8>> {
        let h: String = self
            .sync_word
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '_')
            .collect();
        let h = h.trim_start_matches("0x");
        if h.is_empty() || !h.len().is_multiple_of(2) || h.len() > 16 {
            return Err(ConfigError::Invalid(format!(
                "sync_word '{}' must be 1-8 bytes of hex",
                self.sync_word
            )));
        }
        (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16))
            .collect::<std::result::Result<Vec<u8>, _>>()
            .map_err(|_| ConfigError::Invalid(format!("sync_word '{}' is not hex", self.sync_word)))
    }

    pub fn validate(&self) -> Result<()> {
        self.sync_bytes()?;
        if !(100.0..=300_000.0).contains(&self.bitrate) {
            return Err(ConfigError::Invalid(format!(
                "sx127x bitrate {} outside 100..300000",
                self.bitrate
            )));
        }
        if !(100.0..=200_000.0).contains(&self.deviation) {
            return Err(ConfigError::Invalid(format!(
                "sx127x deviation {} outside 100..200000",
                self.deviation
            )));
        }
        if !["ccitt", "ibm", "none"].contains(&self.crc.to_ascii_lowercase().as_str()) {
            return Err(ConfigError::Invalid(format!(
                "sx127x crc '{}' must be ccitt, ibm or none",
                self.crc
            )));
        }
        match &self.length {
            Sx127xLength::Variable(s) if s.eq_ignore_ascii_case("variable") => {}
            Sx127xLength::Fixed(n) if (1..=2047).contains(n) => {}
            other => {
                return Err(ConfigError::Invalid(format!(
                    "sx127x length {other:?}: use \"variable\" or 1..2047"
                )))
            }
        }
        Ok(())
    }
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
            sx127x: (mode == Mode::Sx127x).then(Sx127xConfig::default),
            gmsk: (mode == Mode::Gmsk).then(GmskConfig::default),
            lora: (mode == Mode::Lora).then(LoraConfig::default),
            psk: matches!(mode, Mode::Bpsk | Mode::Qpsk).then(PskConfig::default),
            framing: RxFraming::Ax25,
            ccsds: None,
            afc: false,
            afc_range: default_afc_range(),
            tx_freq: None,
            rigctl_port: None,
            rigctl_bind: None,
            tx: None,
        }
    }

    pub fn psk_or_default(&self) -> PskConfig {
        self.psk.clone().unwrap_or_default()
    }

    pub fn gmsk_or_default(&self) -> GmskConfig {
        self.gmsk.clone().unwrap_or_default()
    }

    pub fn lora_or_default(&self) -> LoraConfig {
        self.lora.clone().unwrap_or_default()
    }

    /// SX127x settings (defaults when the table is absent).
    pub fn sx127x_or_default(&self) -> Sx127xConfig {
        self.sx127x.clone().unwrap_or_default()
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
    /// Transmit arm for this device (tab). Off by default; nothing is transmitted unless set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tx_armed: bool,
    /// Allowed transmit ranges in Hz, e.g. [[144.0e6, 146.0e6], [430.0e6, 440.0e6]].
    /// Transmission outside these (or with none configured) is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tx_ranges: Vec<[f64; 2]>,
    /// Send transmissions to a file instead of a radio: `.wav` = modulating audio (what an FM
    /// radio's mic input would get), `.cf32` = IQ at `tx_sample_rate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_sample_rate: Option<f64>,
    /// Backend-specific settings (gains, bias-tee, ...). See `sdrmodem --list-devices -v`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, toml::Value>,
    #[serde(default, rename = "channel")]
    pub channels: Vec<ChannelConfig>,
}

impl DeviceConfig {
    /// True if `hz` lies inside one of the allowed TX ranges.
    pub fn tx_allowed(&self, hz: f64) -> bool {
        self.tx_ranges
            .iter()
            .any(|r| hz >= r[0].min(r[1]) && hz <= r[0].max(r[1]))
    }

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
            tx_armed: false,
            tx_ranges: Vec::new(),
            tx_file: None,
            tx_sample_rate: None,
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
                d.center_freq = d
                    .channels
                    .iter()
                    .find_map(|c| c.freq)
                    .map(|f| f + CENTER_OFFSET_HZ);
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
                if c.mode == Mode::Sx127x {
                    c.sx127x
                        .get_or_insert_with(Sx127xConfig::default)
                        .validate()?;
                }
                if c.mode == Mode::Lora {
                    c.lora.get_or_insert_with(LoraConfig::default).validate()?;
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
    fn sx127x_table_parses_with_defaults() {
        let text = r#"
            [[device]]
            kind = "file"
            input = "x.cu8"
            sample_rate = 1000000

            [[device.channel]]
            mode = "sx1278"
            [device.channel.sx127x]
            bitrate = 9600
            sync_word = "2D D4"
            length = 16
            whitening = true
        "#;
        let mut p: Profile = toml::from_str(text).unwrap();
        p.finalize().unwrap();
        let c = p.devices[0].channels[0].sx127x.clone().unwrap();
        assert_eq!(c.bitrate, 9600.0);
        assert_eq!(c.deviation, 5000.0);
        assert_eq!(c.sync_bytes().unwrap(), vec![0x2D, 0xD4]);
        assert_eq!(c.length, Sx127xLength::Fixed(16));
        let again: Profile = toml::from_str(&p.to_toml()).unwrap();
        assert_eq!(again, p);
        let bad = Sx127xConfig {
            sync_word: "xyz".into(),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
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
