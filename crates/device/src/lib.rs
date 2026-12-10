//! Sample sources for sdrmodem. P0: files (WAV/FLAC audio, raw IQ, SigMF).
//! SDR hardware backends (Airspy, RTL-SDR, Pluto) arrive in P1/P3 behind the same trait.

pub mod file;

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
