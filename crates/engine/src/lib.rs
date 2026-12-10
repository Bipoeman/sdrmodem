//! sdrmodem engine: sources → channels → framing → KISS.
//!
//! One [`DeviceRunner`] per configured device, each on its own thread. The GUI (P1) will talk
//! to the engine only through [`EngineEvent`] (and `EngineCmd`, added with live devices).

pub mod channel;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use config::{DeviceConfig, DeviceKind, Profile};
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource, StreamKind};
use framing::ax25::Ax25Frame;
use framing::Frame;
use kiss::server::KissServer;

use crate::channel::ChannelRx;

/// Events published by the engine (log sinks, GUI, tests).
#[derive(Clone, Debug)]
pub enum EngineEvent {
    Frame {
        device: String,
        channel: String,
        data: Vec<u8>,
        tnc2: Option<String>,
    },
    SourceFinished {
        device: String,
    },
}

/// Samples per processing block.
const BLOCK: usize = 16_384;

struct ChannelSlot {
    name: String,
    rx: ChannelRx,
    kiss: KissServer,
    frames: u64,
}

/// Runs one device and its channels.
pub struct DeviceRunner {
    name: String,
    source: Box<dyn SampleSource>,
    channels: Vec<ChannelSlot>,
    realtime: bool,
    wait_for_client: bool,
}

pub struct RunnerStats {
    pub device: String,
    /// (channel name, frames decoded, frames failing FCS)
    pub channels: Vec<(String, u64, u64)>,
}

impl DeviceRunner {
    pub fn new(dev: &DeviceConfig) -> Result<Self> {
        let name = dev.name.clone().unwrap_or_else(|| "dev".into());
        let source: Box<dyn SampleSource> = match dev.kind {
            DeviceKind::File => {
                let input = dev
                    .input
                    .as_ref()
                    .context("file device needs an input path")?;
                let opts = FileOptions {
                    format: dev.format.as_deref().map(str::parse).transpose()?,
                    sample_rate: dev.sample_rate,
                    center_freq: dev.center_freq,
                    channel: dev
                        .audio_channel
                        .as_deref()
                        .map(str::parse)
                        .transpose()?
                        .unwrap_or_default(),
                };
                Box::new(
                    FileSource::open(input, &opts)
                        .with_context(|| format!("opening {}", input.display()))?,
                )
            }
            other => bail!(
                "device kind {other:?} is not implemented yet (P1: airspy, rtlsdr; P3: pluto)"
            ),
        };
        let info = source.info();
        let mut channels = Vec::new();
        for c in dev.channels.iter().filter(|c| c.enabled) {
            let cname = c.name.clone().unwrap_or_default();
            let rx = match info.kind {
                StreamKind::Audio => {
                    if c.freq.is_some() || c.offset.is_some() {
                        tracing::warn!(channel = %cname, "freq/offset ignored for audio input");
                    }
                    ChannelRx::for_audio(c.mode, info.sample_rate)
                }
                StreamKind::Iq => {
                    let offset = match (c.freq, c.offset, info.center_freq) {
                        (Some(f), _, Some(center)) => f - center,
                        (Some(_), _, None) => bail!(
                            "channel '{cname}': 'freq' needs the device center_freq; use 'offset'"
                        ),
                        (None, Some(o), _) => o,
                        (None, None, _) => 0.0,
                    };
                    if offset.abs() > info.sample_rate / 2.0 {
                        bail!("channel '{cname}': offset {offset} Hz is outside the {} Hz wide stream", info.sample_rate);
                    }
                    ChannelRx::for_iq(c.mode, info.sample_rate, offset)
                }
            };
            let port = c.kiss_port.unwrap_or(config::DEFAULT_KISS_PORT);
            let addr =
                SocketAddr::new(c.kiss_bind.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)), port);
            let (kiss, inbound) = KissServer::bind(addr, &cname)
                .with_context(|| format!("binding KISS port {addr} for '{cname}'"))?;
            drop(inbound); // TX arrives in P3; client frames are discarded until then.
            tracing::info!(device = %name, channel = %cname, mode = ?c.mode, kiss = %kiss.local_addr(),
                audio_rate = rx.audio_rate(), "channel ready");
            channels.push(ChannelSlot {
                name: cname,
                rx,
                kiss,
                frames: 0,
            });
        }
        if channels.is_empty() {
            bail!("device '{name}' has no enabled channels");
        }
        Ok(Self {
            name,
            source,
            channels,
            realtime: dev.realtime,
            wait_for_client: false,
        })
    }

    /// Hold processing until at least one KISS client is connected (useful for file input).
    pub fn set_wait_for_client(&mut self, on: bool) {
        self.wait_for_client = on;
    }

    pub fn kiss_addrs(&self) -> Vec<(String, SocketAddr)> {
        self.channels
            .iter()
            .map(|c| (c.name.clone(), c.kiss.local_addr()))
            .collect()
    }

    /// Process until the source ends or `shutdown` is set.
    pub fn run(
        mut self,
        shutdown: &AtomicBool,
        events: Option<Sender<EngineEvent>>,
    ) -> Result<RunnerStats> {
        if self.wait_for_client {
            tracing::info!(device = %self.name, "waiting for a KISS client before starting");
            while !shutdown.load(Ordering::Relaxed)
                && self.channels.iter().all(|c| c.kiss.client_count() == 0)
            {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let info = self.source.info();
        let mut buf = SampleBuf::for_kind(info.kind);
        let mut frames: Vec<Frame> = Vec::new();
        let start = Instant::now();
        let mut consumed: u64 = 0;
        while !shutdown.load(Ordering::Relaxed) {
            let n = self.source.read(BLOCK, &mut buf)?;
            if n == 0 {
                break;
            }
            consumed += n as u64;
            for ch in &mut self.channels {
                frames.clear();
                match &buf {
                    SampleBuf::Real(a) => ch.rx.process_audio(a, &mut frames),
                    SampleBuf::Complex(iq) => ch.rx.process_iq(iq, &mut frames),
                }
                for f in frames.drain(..) {
                    ch.frames += 1;
                    ch.kiss.broadcast(&f.data);
                    let tnc2 = Ax25Frame::parse(&f.data).ok().map(|a| a.to_tnc2());
                    match &tnc2 {
                        Some(t) => tracing::info!(target: "frames", "[{}] {}", ch.name, t),
                        None => {
                            tracing::info!(target: "frames", "[{}] <{} bytes, not AX.25>", ch.name, f.data.len())
                        }
                    }
                    if let Some(ev) = &events {
                        let _ = ev.send(EngineEvent::Frame {
                            device: self.name.clone(),
                            channel: ch.name.clone(),
                            data: f.data,
                            tnc2,
                        });
                    }
                }
            }
            if self.realtime {
                let due = Duration::from_secs_f64(consumed as f64 / info.sample_rate);
                if let Some(wait) = due.checked_sub(start.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
        }
        if let Some(ev) = &events {
            let _ = ev.send(EngineEvent::SourceFinished {
                device: self.name.clone(),
            });
        }
        let secs = consumed as f64 / info.sample_rate;
        let stats = RunnerStats {
            device: self.name.clone(),
            channels: self
                .channels
                .iter()
                .map(|c| (c.name.clone(), c.frames, c.rx.bad_fcs()))
                .collect(),
        };
        for (name, good, bad) in &stats.channels {
            tracing::info!(device = %self.name, channel = %name, frames = good, bad_fcs = bad,
                seconds = format!("{secs:.1}"), "channel finished");
        }
        Ok(stats)
    }
}

/// All devices of a profile.
pub struct Engine {
    runners: Vec<DeviceRunner>,
}

pub struct RunningEngine {
    shutdown: Arc<AtomicBool>,
    threads: Vec<JoinHandle<Result<RunnerStats>>>,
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
        let mut threads = Vec::new();
        for r in self.runners {
            let sd = shutdown.clone();
            let ev = events.clone();
            threads.push(
                std::thread::Builder::new()
                    .name(format!("dsp-{}", r.name))
                    .spawn(move || r.run(&sd, ev))
                    .context("spawning DSP thread")?,
            );
        }
        Ok(RunningEngine { shutdown, threads })
    }
}

impl RunningEngine {
    pub fn stop(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }

    /// Wait for all devices to finish (EOF or shutdown).
    pub fn join(self) -> Result<Vec<RunnerStats>> {
        let mut out = Vec::new();
        for t in self.threads {
            out.push(
                t.join()
                    .map_err(|_| anyhow::anyhow!("DSP thread panicked"))??,
            );
        }
        Ok(out)
    }
}
