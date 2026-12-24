//! sdrmodem engine: sources → channels → framing → KISS.
//!
//! One [`DeviceRunner`] per device (= one GUI tab), each on its own DSP thread. Front-ends
//! (GUI, headless, later remote control) talk to it only through [`EngineCmd`],
//! [`EngineEvent`] and the latest-value [`DeviceTaps`].

pub mod channel;
pub mod runner;
pub mod spectrum;
pub mod tx;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use anyhow::Result;
use config::{ChannelConfig, DeviceConfig, DeviceKind, Mode, Profile};
use device::{ParamDesc, ParamValue};

pub use runner::{DeviceHandle, DeviceRunner, RunnerStats};

/// Commands to a running device.
pub enum EngineCmd {
    /// Retune the device (live) or relabel the centre of an IQ recording.
    SetCenterFreq(f64),
    /// Change the sample rate (live devices; reopens the device).
    SetSampleRate(f64),
    SetParam(String, ParamValue),
    /// Move a channel to an absolute frequency.
    SetChannelFreq {
        channel: usize,
        freq: f64,
    },
    AddChannel(Box<ChannelConfig>),
    RemoveChannel(usize),
    /// Rename a channel (used in logs, packet events and the GUI).
    RenameChannel {
        channel: usize,
        name: String,
    },
    /// Copy one channel's demodulated audio into a ring buffer (None = off).
    SetAudioTap(Option<(usize, rtrb::Producer<f32>)>),
    SetSpectrum {
        fft_size: usize,
        fps: f64,
        averaging: f32,
    },
    /// Collect eye-diagram points for one channel (None = off).
    SetScope(Option<usize>),
    /// Arm / disarm transmit for this device.
    SetTxArmed(bool),
    /// Queue a frame for transmission on a channel (GUI beacon / test).
    Transmit {
        channel: usize,
        data: Vec<u8>,
    },
    /// Reply with the device's current configuration (for saving profiles).
    GetConfig(Sender<DeviceConfig>),
    Stop,
}

/// Events published by the engine (logs, GUI packet list, tests).
#[derive(Clone, Debug)]
pub enum EngineEvent {
    Frame {
        device: String,
        channel: String,
        freq: f64,
        time: SystemTime,
        data: Vec<u8>,
        tnc2: Option<String>,
    },
    Error {
        device: String,
        message: String,
    },
    Info {
        device: String,
        message: String,
    },
    SourceFinished {
        device: String,
    },
}

#[derive(Clone, Debug, Default)]
pub struct SpectrumFrame {
    /// Incremented on every new frame.
    pub seq: u64,
    pub center: f64,
    pub rate: f64,
    /// Power in dBFS, DC in the middle (bin `n/2`).
    pub db: Vec<f32>,
}

#[derive(Clone, Debug)]
pub struct ChannelStatus {
    pub name: String,
    pub mode: Mode,
    pub freq: f64,
    pub offset: f64,
    pub halfwidth: f64,
    pub kiss: SocketAddr,
    pub clients: usize,
    pub frames: u64,
    pub bad_fcs: u64,
    pub level_db: f32,
    pub dcd: bool,
    pub in_band: bool,
    /// Rate of the demodulated audio (for the audio tap).
    pub audio_rate: f64,
    /// Measured carrier offset (Hz) relative to the channel frequency.
    pub freq_offset: f64,
    /// AFC correction currently applied (Hz).
    pub afc_shift: f64,
    pub decode: channel::DecodeStats,
    pub tx_freq: f64,
    pub tx_enabled: bool,
    pub tx_active: bool,
    pub tx_sent: u64,
    pub tx_refused: u64,
    /// rigctld server address and connected clients (Gpredict).
    pub rigctl: Option<(SocketAddr, usize)>,
}

#[derive(Clone, Debug)]
pub struct DeviceStatus {
    pub name: String,
    pub kind: DeviceKind,
    pub running: bool,
    pub finished: bool,
    pub error: Option<String>,
    pub center: f64,
    pub sample_rate: f64,
    /// IQ stream (spectrum is two-sided, channels are tunable).
    pub iq: bool,
    pub dropped: u64,
    /// Fraction played, for files.
    pub progress: Option<f32>,
    pub seconds: f64,
    pub params: Vec<(ParamDesc, ParamValue)>,
    pub sample_rates: Vec<f64>,
    pub channels: Vec<ChannelStatus>,
    /// The device has a TX sink (Pluto, or `tx_file`).
    pub can_tx: bool,
    pub tx_armed: bool,
    /// A transmission is in progress (always-visible TX indicator).
    pub transmitting: bool,
}

impl Default for DeviceStatus {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: DeviceKind::File,
            running: false,
            finished: false,
            error: None,
            center: 0.0,
            sample_rate: 0.0,
            iq: false,
            dropped: 0,
            progress: None,
            seconds: 0.0,
            params: Vec::new(),
            sample_rates: Vec::new(),
            channels: Vec::new(),
            can_tx: false,
            tx_armed: false,
            transmitting: false,
        }
    }
}

/// Recent eye-diagram points of the scoped channel.
#[derive(Clone, Debug, Default)]
pub struct ScopeFrame {
    pub seq: u64,
    pub channel: Option<usize>,
    /// PSK channels deliver constellation points (I, Q); others eye-diagram points.
    pub constellation: bool,
    /// [position within the symbol 0..1 (sampling instant at 0.5), value ≈ -1..1]
    pub points: Vec<[f32; 2]>,
}

/// Latest-value display taps shared with front-ends.
#[derive(Default)]
pub struct DeviceTaps {
    pub spectrum: Mutex<SpectrumFrame>,
    pub scope: Mutex<ScopeFrame>,
    pub status: Mutex<DeviceStatus>,
    /// Spectrum is only computed while someone is looking.
    pub spectrum_enabled: AtomicBool,
}

/// All devices of a profile (headless).
pub struct Engine {
    runners: Vec<DeviceRunner>,
}

pub struct RunningEngine {
    shutdown: Arc<AtomicBool>,
    pub handles: Vec<DeviceHandle>,
}

impl Engine {
    /// Open sources and bind all KISS ports (fails early on conflicts), without processing.
    pub fn new(profile: &Profile) -> Result<Self> {
        let runners = profile
            .devices
            .iter()
            .map(DeviceRunner::new)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { runners })
    }

    pub fn set_wait_for_client(&mut self, on: bool) {
        self.runners
            .iter_mut()
            .for_each(|r| r.set_wait_for_client(on));
    }

    pub fn kiss_addrs(&self) -> Vec<(String, SocketAddr)> {
        self.runners.iter().flat_map(|r| r.kiss_addrs()).collect()
    }

    pub fn start(
        self,
        shutdown: Arc<AtomicBool>,
        events: Option<Sender<EngineEvent>>,
    ) -> Result<RunningEngine> {
        let mut handles = Vec::new();
        for r in self.runners {
            handles.push(r.spawn(shutdown.clone(), events.clone())?);
        }
        Ok(RunningEngine { shutdown, handles })
    }
}

impl RunningEngine {
    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    pub fn all_finished(&self) -> bool {
        self.handles.iter().all(|h| h.is_finished())
    }

    /// Wait for all devices to finish (EOF, Stop or shutdown).
    pub fn join(self) -> Result<Vec<RunnerStats>> {
        self.handles.into_iter().map(|h| h.join()).collect()
    }
}
