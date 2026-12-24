//! Sample sources for sdrmodem: files (WAV/FLAC audio, raw IQ, SigMF) and live SDRs: local
//! RTL-SDR, Airspy and Pluto, and network SDRs (rtl_tcp, SpyServer, SoapySDR / SoapyRemote).
//! Native SDR libraries are loaded at runtime.

pub mod airspy;
mod dynlib;
pub mod file;
pub mod live;
mod net;
pub mod params;
pub mod pluto;
pub mod rtlsdr;
pub mod rtltcp;
pub mod soapy;
pub mod spyserver;
pub mod tx;

pub use live::{DeviceControl, DeviceListing, LiveOptions, OpenedDevice};
pub use params::{ParamDesc, ParamKind, ParamValue};

pub use num_complex::Complex32 as C32;

#[derive(thiserror::Error, Debug)]
pub enum DeviceError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("unsupported file format: {0}")]
    Format(String),
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Library(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Driver(String),
    /// No samples arrived within the read timeout (live sources); not fatal.
    #[error("no samples from device (timeout)")]
    Timeout,
}

pub type Result<T> = std::result::Result<T, DeviceError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    /// Real-valued baseband audio (e.g. FM receiver discriminator output, recordings).
    Audio,
    /// Complex IQ samples.
    Iq,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamInfo {
    pub kind: StreamKind,
    pub sample_rate: f64,
    /// RF centre frequency of an IQ stream, if known.
    pub center_freq: Option<f64>,
    /// Total length in samples, if known.
    pub len: Option<u64>,
}

/// Buffer a source fills; the variant matches `StreamInfo::kind`.
#[derive(Clone, Debug)]
pub enum SampleBuf {
    Real(Vec<f32>),
    Complex(Vec<C32>),
}

impl SampleBuf {
    pub fn for_kind(kind: StreamKind) -> Self {
        match kind {
            StreamKind::Audio => SampleBuf::Real(Vec::new()),
            StreamKind::Iq => SampleBuf::Complex(Vec::new()),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            SampleBuf::Real(v) => v.len(),
            SampleBuf::Complex(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Anything that produces samples: files now, SDRs later.
pub trait SampleSource: Send {
    fn info(&self) -> StreamInfo;
    /// Replace `buf`'s contents with up to `max` samples. Returns the count; 0 means end of
    /// stream.
    fn read(&mut self, max: usize, buf: &mut SampleBuf) -> Result<usize>;
}

/// Live device backends known to this build.
pub const LIVE_KINDS: &[&str] = &["rtlsdr", "airspy", "pluto", "rtl_tcp", "spyserver", "soapy"];

/// Enumerate attached devices of every backend (and SoapyRemote servers on the network).
/// Backends whose library is missing are reported in the second list instead of failing the
/// whole call. rtl_tcp and SpyServer have no discovery: they are opened by address.
pub fn list_devices() -> (Vec<DeviceListing>, Vec<String>) {
    let mut found = Vec::new();
    let mut problems = Vec::new();
    // Scans run in parallel: the Pluto and SoapyRemote ones wait on the network.
    type Scan = fn() -> Result<Vec<DeviceListing>>;
    let scans: [(&str, Scan); 4] = [
        ("rtlsdr", rtlsdr::list),
        ("airspy", airspy::list),
        ("pluto", pluto::list),
        ("soapy", soapy::list),
    ];
    let handles: Vec<_> = scans
        .into_iter()
        .map(|(kind, f)| (kind, std::thread::spawn(f)))
        .collect();
    for (kind, h) in handles {
        match h.join() {
            Ok(Ok(v)) => found.extend(v),
            // A missing SoapySDR is normal; only mention it when someone uses it.
            Ok(Err(DeviceError::Library(_))) if kind == "soapy" => {}
            Ok(Err(e)) => problems.push(format!("{kind}: {e}")),
            Err(_) => problems.push(format!("{kind}: device scan crashed")),
        }
    }
    if !found
        .iter()
        .any(|d| d.kind == "pluto" && d.serial.starts_with("usb:"))
    {
        problems.extend(pluto::usb_access_hint());
    }
    (found, problems)
}

/// Open a live device by backend kind.
pub fn open_live(kind: &str, opts: &LiveOptions) -> Result<OpenedDevice> {
    match kind {
        "rtlsdr" => rtlsdr::open(opts),
        "airspy" => airspy::open(opts),
        "pluto" => pluto::open(opts),
        "rtl_tcp" => rtltcp::open(opts),
        "spyserver" => spyserver::open(opts),
        "soapy" => soapy::open(opts),
        other => Err(DeviceError::Config(format!(
            "unknown live device kind '{other}'"
        ))),
    }
}
