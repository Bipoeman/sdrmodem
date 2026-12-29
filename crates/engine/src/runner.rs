//! One device and its channels, running on a dedicated DSP thread.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use config::{ChannelConfig, DeviceConfig, DeviceKind};
use device::file::{FileOptions, FileSource};
use device::{
    DeviceControl, DeviceError, LiveOptions, ParamValue, SampleBuf, SampleSource, StreamInfo,
    StreamKind,
};
use framing::ax25::Ax25Frame;
use framing::Frame;
use kiss::server::KissServer;

use crate::channel::{channel_halfwidth, ChannelRx};
use crate::spectrum::SpectrumAnalyzer;
use crate::tx::{TxRequest, TxSetup, TxShared};
use crate::{ChannelStatus, DeviceStatus, DeviceTaps, EngineCmd, EngineEvent};

/// Samples per processing block for file sources.
const FILE_BLOCK: usize = 16_384;

struct ChannelSlot {
    cfg: ChannelConfig,
    /// Frames and parameter commands from KISS clients.
    inbound: Receiver<kiss::server::Inbound>,
    tx_shared: Arc<TxShared>,
    tx_freq: f64,
    rig: Option<(
        rigctl::RigServer,
        std::sync::mpsc::Receiver<rigctl::RigEvent>,
    )>,
    /// AFC correction added to `freq` (Hz).
    afc_shift: f64,
    /// Absolute channel frequency (IQ sources); `center + offset` when only an offset is set.
    freq: f64,
    rx: ChannelRx,
    kiss: KissServer,
    frames: u64,
    in_band: bool,
}

/// Runs one device and its channels.
pub struct DeviceRunner {
    name: String,
    cfg: DeviceConfig,
    source: Box<dyn SampleSource>,
    control: Option<Arc<dyn DeviceControl>>,
    info: StreamInfo,
    channels: Vec<ChannelSlot>,
    wait_for_client: bool,
    taps: Arc<DeviceTaps>,
    spectrum: Option<SpectrumAnalyzer>,
    spectrum_cfg: (usize, f64, f32),
    scope_channel: Option<usize>,
    scope_buf: Vec<[f32; 2]>,
    /// TX: request channel to the worker, sink waiting to be handed over at `run`, worker.
    tx_req: Option<Sender<TxRequest>>,
    tx_pending: Option<(Box<dyn device::tx::TxSink>, Receiver<TxRequest>)>,
    tx_worker: Option<JoinHandle<()>>,
    tx_armed: bool,
    transmitting: Arc<AtomicBool>,
    warned_no_tx: bool,
    cmd_tx: Sender<EngineCmd>,
    cmd_rx: Receiver<EngineCmd>,
}

pub struct RunnerStats {
    pub device: String,
    /// (channel name, frames decoded, frames failing FCS)
    pub channels: Vec<(String, u64, u64)>,
}

/// Handle to a running device (one GUI tab).
pub struct DeviceHandle {
    pub name: String,
    pub cmd: Sender<EngineCmd>,
    pub taps: Arc<DeviceTaps>,
    thread: Option<JoinHandle<Result<RunnerStats>>>,
}

impl DeviceHandle {
    pub fn send(&self, cmd: EngineCmd) {
        let _ = self.cmd.send(cmd);
    }

    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .map(|t| t.is_finished())
            .unwrap_or(true)
    }

    /// Ask the runner to stop and wait for it.
    pub fn stop(mut self) -> Result<RunnerStats> {
        let _ = self.cmd.send(EngineCmd::Stop);
        self.join_inner()
    }

    pub fn join(mut self) -> Result<RunnerStats> {
        self.join_inner()
    }

    fn join_inner(&mut self) -> Result<RunnerStats> {
        match self.thread.take() {
            Some(t) => t
                .join()
                .map_err(|_| anyhow::anyhow!("DSP thread panicked"))?,
            None => bail!("already joined"),
        }
    }
}

impl Drop for DeviceHandle {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.cmd.send(EngineCmd::Stop);
            let _ = self.join_inner();
        }
    }
}

fn param_from_toml(v: &toml::Value) -> Option<ParamValue> {
    Some(match v {
        toml::Value::Boolean(b) => ParamValue::Bool(*b),
        toml::Value::Integer(i) => ParamValue::Int(*i),
        toml::Value::Float(f) => ParamValue::Float(*f),
        toml::Value::String(s) => ParamValue::Text(s.clone()),
        _ => return None,
    })
}

fn param_to_toml(v: &ParamValue) -> toml::Value {
    match v {
        ParamValue::Bool(b) => toml::Value::Boolean(*b),
        ParamValue::Int(i) => toml::Value::Integer(*i),
        ParamValue::Float(f) => toml::Value::Float(*f),
        ParamValue::Text(s) => toml::Value::String(s.clone()),
    }
}

fn live_kind(k: DeviceKind) -> Option<&'static str> {
    match k {
        DeviceKind::Rtlsdr => Some("rtlsdr"),
        DeviceKind::Airspy => Some("airspy"),
        DeviceKind::Pluto => Some("pluto"),
        DeviceKind::RtlTcp => Some("rtl_tcp"),
        DeviceKind::SpyServer => Some("spyserver"),
        DeviceKind::Soapy => Some("soapy"),
        _ => None,
    }
}

type Opened = (
    Box<dyn SampleSource>,
    Option<Arc<dyn DeviceControl>>,
    Option<Box<dyn device::tx::TxSink>>,
);

fn open_source(dev: &DeviceConfig) -> Result<Opened> {
    match dev.kind {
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
            let src = FileSource::open(input, &opts)
                .with_context(|| format!("opening {}", input.display()))?;
            Ok((Box::new(src), None, None))
        }

        k => {
            let kind = live_kind(k).unwrap();
            let mut params = Vec::new();
            for (k, v) in &dev.params {
                let pv = param_from_toml(v)
                    .with_context(|| format!("parameter '{k}' has an unsupported type"))?;
                params.push((k.clone(), pv));
            }
            let opts = LiveOptions {
                serial: dev.serial.clone(),
                index: dev.index,
                sample_rate: dev.sample_rate,
                center_freq: dev.center_freq.context("live device needs center_freq")?,
                params,
            };
            let opened = device::open_live(kind, &opts)?;
            Ok((opened.source, Some(opened.control), opened.tx))
        }
    }
}

impl DeviceRunner {
    /// Open the source and bind all KISS ports (fails early on conflicts), without processing.
    pub fn new(dev: &DeviceConfig) -> Result<Self> {
        let name = dev.name.clone().unwrap_or_else(|| "dev".into());
        let (source, control, dev_tx) = open_source(dev)?;
        let info = source.info();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let mut r = Self {
            name: name.clone(),
            cfg: dev.clone(),
            source,
            control,
            info,
            channels: Vec::new(),
            wait_for_client: false,
            taps: Arc::new(DeviceTaps::default()),
            spectrum: None,
            spectrum_cfg: (2048, 25.0, 0.6),
            scope_channel: None,
            scope_buf: Vec::new(),
            tx_req: None,
            tx_pending: None,
            tx_worker: None,
            tx_armed: dev.tx_armed,
            transmitting: Arc::new(AtomicBool::new(false)),
            warned_no_tx: false,
            cmd_tx,
            cmd_rx,
        };
        if let Some(path) = &dev.tx_file {
            let rate =
                dev.tx_sample_rate
                    .unwrap_or(if path.extension().is_some_and(|e| e == "wav") {
                        48_000.0
                    } else {
                        1_000_000.0
                    });
            let sink = device::tx::FileTxSink::create(path, rate, r.center())
                .with_context(|| format!("creating TX file {}", path.display()))?;
            let (tx, rx) = mpsc::channel();
            r.tx_req = Some(tx);
            r.tx_pending = Some((Box::new(sink), rx));
            tracing::info!(device = %name, file = %path.display(), rate, "TX goes to file (no RF)");
        } else if let Some(sink) = dev_tx {
            let (tx, rx) = mpsc::channel();
            r.tx_req = Some(tx);
            r.tx_pending = Some((sink, rx));
            tracing::info!(device = %name, armed = dev.tx_armed, "device can transmit");
        }
        let chans: Vec<ChannelConfig> =
            dev.channels.iter().filter(|c| c.enabled).cloned().collect();
        for c in chans {
            r.add_channel(c)?;
        }
        if r.channels.is_empty() && dev.kind == DeviceKind::File {
            bail!("device '{name}' has no enabled channels");
        }
        r.publish_status(0, None);
        Ok(r)
    }

    fn center(&self) -> f64 {
        self.info.center_freq.unwrap_or(0.0)
    }

    fn build_rx(&self, cfg: &ChannelConfig, freq: f64) -> ChannelRx {
        match self.info.kind {
            StreamKind::Audio => ChannelRx::for_audio(cfg, self.info.sample_rate),
            StreamKind::Iq => {
                let mut rx = ChannelRx::for_iq(cfg, self.info.sample_rate, freq - self.center());
                if self.info.center_freq.is_some() {
                    rx.set_rf_freq(freq);
                }
                rx
            }
        }
    }

    fn in_band(&self, freq: f64) -> bool {
        self.info.kind == StreamKind::Audio
            || (freq - self.center()).abs() < self.info.sample_rate / 2.0
    }

    fn add_channel(&mut self, mut c: ChannelConfig) -> Result<()> {
        let idx = self.channels.len();
        if c.name.is_none() {
            c.name = Some(format!("{}-ch{idx}", self.name));
        }
        let cname = c.name.clone().unwrap();
        let center = self.center();
        let freq = match (c.freq, c.offset) {
            (Some(f), _) => {
                if self.info.kind == StreamKind::Iq && self.info.center_freq.is_none() {
                    bail!("channel '{cname}': 'freq' needs the device center_freq; use 'offset'");
                }
                f
            }
            (None, Some(o)) => center + o,
            (None, None) => center,
        };
        if self.info.kind == StreamKind::Audio && (c.freq.is_some() || c.offset.is_some()) {
            tracing::warn!(channel = %cname, "freq/offset ignored for audio input");
        }
        if !self.in_band(freq) {
            tracing::warn!(channel = %cname, freq, "channel is outside the device bandwidth; muted until retuned");
        }
        let rx = self.build_rx(&c, freq);
        let bind = c.kiss_bind.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let (kiss, inbound) = match c.kiss_port {
            Some(port) => {
                let addr = SocketAddr::new(bind, port);
                KissServer::bind(addr, &cname)
                    .with_context(|| format!("binding KISS port {addr} for '{cname}'"))?
            }
            None => {
                // First free port from 8001.
                let mut found = None;
                for port in config::DEFAULT_KISS_PORT..config::DEFAULT_KISS_PORT + 200 {
                    if let Ok(k) = KissServer::bind(SocketAddr::new(bind, port), &cname) {
                        found = Some(k);
                        break;
                    }
                }
                let k = found.context("no free KISS port found")?;
                c.kiss_port = Some(k.0.local_addr().port());
                k
            }
        };
        // TX arrives in P3; frames sent by clients are discarded until then.
        tracing::info!(device = %self.name, channel = %cname, mode = ?c.mode, kiss = %kiss.local_addr(),
            audio_rate = rx.audio_rate(), "channel ready");
        let in_band = self.in_band(freq);
        let tx_freq = c.tx_freq.unwrap_or(freq);
        let rig = match c.rigctl_port {
            Some(port) => {
                let addr = SocketAddr::new(
                    c.rigctl_bind.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                    port,
                );
                let r = rigctl::RigServer::bind(addr, &cname, freq, tx_freq)
                    .with_context(|| format!("binding rigctl port {addr} for '{cname}'"))?;
                tracing::info!(channel = %cname, rigctl = %r.0.local_addr(), "rigctld server ready");
                Some(r)
            }
            None => None,
        };
        let tx_shared = Arc::new(TxShared::default());
        tx_shared.set_freq(tx_freq);
        if let Some(req) = &self.tx_req {
            let mode = c.tx.as_ref().and_then(|t| t.mode).unwrap_or(c.mode);
            let _ = req.send(TxRequest::AddChannel {
                mode,
                cfg: Box::new(c.clone()),
                shared: tx_shared.clone(),
            });
        }
        self.channels.push(ChannelSlot {
            inbound,
            tx_shared,
            cfg: c,
            tx_freq,
            rig,
            afc_shift: 0.0,
            freq,
            rx,
            kiss,
            frames: 0,
            in_band,
        });
        Ok(())
    }

    /// Hold processing until at least one KISS client is connected (useful for file input).
    pub fn set_wait_for_client(&mut self, on: bool) {
        self.wait_for_client = on;
    }

    pub fn kiss_addrs(&self) -> Vec<(String, SocketAddr)> {
        self.channels
            .iter()
            .map(|c| (c.cfg.name.clone().unwrap_or_default(), c.kiss.local_addr()))
            .collect()
    }

    /// Command sender, usable before `spawn` (commands queue until the thread starts).
    pub fn sender(&self) -> Sender<EngineCmd> {
        self.cmd_tx.clone()
    }

    pub fn taps(&self) -> Arc<DeviceTaps> {
        self.taps.clone()
    }

    /// Start the DSP thread.
    pub fn spawn(
        self,
        shutdown: Arc<AtomicBool>,
        events: Option<Sender<EngineEvent>>,
    ) -> Result<DeviceHandle> {
        let name = self.name.clone();
        let cmd = self.cmd_tx.clone();
        let taps = self.taps.clone();
        let thread = std::thread::Builder::new()
            .name(format!("dsp-{name}"))
            .spawn(move || self.run(&shutdown, events))
            .context("spawning DSP thread")?;
        Ok(DeviceHandle {
            name,
            cmd,
            taps,
            thread: Some(thread),
        })
    }

    fn current_config(&self) -> DeviceConfig {
        let mut d = self.cfg.clone();
        d.center_freq = self.info.center_freq.or(d.center_freq);
        if self.control.is_some() {
            d.sample_rate = Some(self.info.sample_rate);
        }
        if let Some(ctl) = &self.control {
            d.params.clear();
            for p in ctl.params() {
                if let Some(v) = ctl.get_param(p.id) {
                    if v != p.default {
                        d.params.insert(p.id.to_string(), param_to_toml(&v));
                    }
                }
            }
        }
        d.channels = self
            .channels
            .iter()
            .map(|c| {
                let mut cc = c.cfg.clone();
                if self.info.kind == StreamKind::Iq {
                    if self.info.center_freq.is_some() {
                        cc.freq = Some(c.freq);
                        cc.offset = None;
                    } else {
                        cc.offset = Some(c.freq - self.center());
                        cc.freq = None;
                    }
                }
                cc
            })
            .collect();
        d
    }

    fn publish_status(&self, consumed: u64, error: Option<String>) {
        let st = DeviceStatus {
            name: self.name.clone(),
            kind: self.cfg.kind,
            running: true,
            finished: false,
            error,
            center: self.center(),
            sample_rate: self.info.sample_rate,
            iq: self.info.kind == StreamKind::Iq,
            dropped: self
                .control
                .as_ref()
                .map(|c| c.dropped_samples())
                .unwrap_or(0),
            progress: self.info.len.map(|len| consumed as f32 / len.max(1) as f32),
            seconds: consumed as f64 / self.info.sample_rate,
            params: self
                .control
                .as_ref()
                .map(|c| {
                    c.params()
                        .into_iter()
                        .map(|p| {
                            let v = c.get_param(p.id).unwrap_or_else(|| p.default.clone());
                            (p, v)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            can_tx: self.tx_req.is_some() || self.tx_worker.is_some(),
            tx_armed: self.tx_armed,
            transmitting: self.transmitting.load(Ordering::Relaxed),
            sample_rates: self
                .control
                .as_ref()
                .map(|c| c.sample_rates())
                .unwrap_or_default(),
            channels: self
                .channels
                .iter()
                .map(|c| ChannelStatus {
                    name: c.cfg.name.clone().unwrap_or_default(),
                    mode: c.cfg.mode,
                    freq: c.freq,
                    offset: c.freq - self.center(),
                    halfwidth: channel_halfwidth(&c.cfg),
                    kiss: c.kiss.local_addr(),
                    clients: c.kiss.client_count(),
                    frames: c.frames,
                    bad_fcs: c.rx.bad_fcs(),
                    level_db: c.rx.level_db(),
                    dcd: c.rx.dcd(),
                    in_band: c.in_band,
                    audio_rate: c.rx.audio_rate(),
                    freq_offset: c.rx.freq_offset(),
                    afc_shift: c.afc_shift,
                    decode: c.rx.stats(),
                    tx_freq: c.tx_freq,
                    tx_enabled: c.cfg.tx.as_ref().is_some_and(|t| t.enabled),
                    tx_active: c.tx_shared.active.load(Ordering::Relaxed),
                    tx_sent: c.tx_shared.sent.load(Ordering::Relaxed),
                    tx_refused: c.tx_shared.refused.load(Ordering::Relaxed),
                    rigctl: c.rig.as_ref().map(|(r, _)| (r.local_addr(), r.clients())),
                })
                .collect(),
        };
        *self.taps.status.lock().unwrap() = st;
    }

    fn retune_channels(&mut self) {
        let center = self.center();
        let rate = self.info.sample_rate;
        let iq = self.info.kind == StreamKind::Iq;
        for c in &mut self.channels {
            c.rx.set_offset(c.freq + c.afc_shift - center);
            c.in_band = !iq || (c.freq - center).abs() < rate / 2.0;
        }
    }

    /// Apply a command. Returns false when the runner should stop.
    fn handle(&mut self, cmd: EngineCmd, events: &Option<Sender<EngineEvent>>) -> bool {
        let name = self.name.clone();
        let err = |e: String| {
            tracing::warn!("{e}");
            if let Some(ev) = events {
                let _ = ev.send(EngineEvent::Error {
                    device: name.clone(),
                    message: e,
                });
            }
        };
        match cmd {
            EngineCmd::Stop => return false,
            EngineCmd::SetCenterFreq(f) => {
                let result = match &self.control {
                    Some(ctl) => ctl.set_center_freq(f).map_err(|e| e.to_string()),
                    None if self.info.kind == StreamKind::Iq => Ok(f), // relabel a recording
                    None => Err("audio input has no centre frequency".into()),
                };
                match result {
                    Ok(actual) => {
                        self.info.center_freq = Some(actual);
                        self.retune_channels();
                    }
                    Err(e) => err(format!("retune failed: {e}")),
                }
            }
            EngineCmd::SetParam(id, v) => match &self.control {
                Some(ctl) => {
                    if let Err(e) = ctl.set_param(&id, &v) {
                        err(format!("{id}: {e}"));
                    }
                }
                None => err("this source has no adjustable parameters".into()),
            },
            EngineCmd::SetSampleRate(rate) => {
                if self.control.is_none() {
                    err("sample rate can only be changed on live devices".into());
                } else if let Err(e) = self.reopen_with_rate(rate) {
                    err(format!("sample rate change failed: {e:#}"));
                }
            }
            EngineCmd::RenameChannel { channel, name } => {
                if let Some(c) = self.channels.get_mut(channel) {
                    let old = c.cfg.name.replace(name.clone()).unwrap_or_default();
                    tracing::info!(device = %self.name, from = %old, to = %name, "channel renamed");
                }
            }
            EngineCmd::SetChannelFreq { channel, freq } => {
                let center = self.center();
                let rate = self.info.sample_rate;
                if let Some(c) = self.channels.get_mut(channel) {
                    if c.cfg.tx_freq.is_none() {
                        c.tx_freq = freq; // simplex follows RX
                    }
                    c.freq = freq;
                    c.afc_shift = 0.0;
                    if let Some((r, _)) = &c.rig {
                        r.update(freq, c.tx_freq);
                    }
                    c.rx.set_offset(freq - center);
                    c.in_band = (freq - center).abs() < rate / 2.0;
                }
            }
            EngineCmd::AddChannel(c) => {
                if let Err(e) = self.add_channel(*c) {
                    err(format!("add channel: {e:#}"));
                }
            }
            EngineCmd::RemoveChannel(i) => {
                if self.scope_channel == Some(i) {
                    self.scope_channel = None;
                }
                if i < self.channels.len() {
                    if let Some(req) = &self.tx_req {
                        let _ = req.send(TxRequest::RemoveChannel(i));
                    }
                    let c = self.channels.remove(i);
                    c.kiss.shutdown();
                }
            }
            EngineCmd::SetAudioTap(tap) => {
                for c in &mut self.channels {
                    c.rx.set_audio_tap(None);
                }
                if let Some((i, prod)) = tap {
                    if let Some(c) = self.channels.get_mut(i) {
                        c.rx.set_audio_tap(Some(prod));
                    }
                }
            }
            EngineCmd::SetSpectrum {
                fft_size,
                fps,
                averaging,
            } => {
                self.spectrum_cfg = (fft_size, fps, averaging);
                self.spectrum = None; // rebuilt lazily
            }
            EngineCmd::Transmit { channel, data } => match &self.tx_req {
                Some(req) => {
                    let _ = req.send(TxRequest::Frame { channel, data });
                }
                None => err("this device cannot transmit (no TX sink: Pluto or tx_file)".into()),
            },
            EngineCmd::SetTxArmed(on) => {
                self.tx_armed = on;
                match &self.tx_req {
                    Some(req) => {
                        let _ = req.send(TxRequest::Arm(on));
                    }
                    None if on => {
                        err("this device cannot transmit (no TX sink: Pluto or tx_file)".into())
                    }
                    None => {}
                }
            }
            EngineCmd::SetScope(ch) => {
                for c in &mut self.channels {
                    c.rx.set_scope(false);
                }
                self.scope_channel = ch.filter(|&i| i < self.channels.len());
                if let Some(i) = self.scope_channel {
                    self.channels[i].rx.set_scope(true);
                }
                let mut sc = self.taps.scope.lock().unwrap();
                sc.channel = self.scope_channel;
                sc.constellation = self.scope_channel.is_some_and(|i| {
                    matches!(
                        self.channels[i].cfg.mode,
                        config::Mode::Bpsk | config::Mode::Qpsk | config::Mode::Qpsk2400
                    )
                });
                sc.points.clear();
            }
            EngineCmd::GetConfig(reply) => {
                let _ = reply.send(self.current_config());
            }
        }
        true
    }

    /// Hand the TX worker a new sink and wait until the old one has been dropped (the worker
    /// finishes a transmission in progress first, bounded by the TX watchdog).
    fn swap_tx_sink(&mut self, sink: Box<dyn device::tx::TxSink>) -> Result<()> {
        let Some(req) = &self.tx_req else {
            return Ok(());
        };
        let (done, wait) = std::sync::mpsc::sync_channel(1);
        req.send(TxRequest::SwapSink { sink, done })
            .map_err(|_| anyhow::anyhow!("TX worker has stopped"))?;
        wait.recv_timeout(Duration::from_secs(30))
            .map_err(|_| anyhow::anyhow!("TX worker did not release the transmitter"))?;
        Ok(())
    }

    fn reopen_with_rate(&mut self, rate: f64) -> Result<()> {
        let mut cfg = self.current_config();
        cfg.sample_rate = Some(rate);
        // A device transmitter owned by the TX worker must be released too (it holds the same
        // device handle); file TX sinks are independent of the device and stay.
        let device_tx = self.tx_worker.is_some() && self.cfg.tx_file.is_none();
        if device_tx {
            self.swap_tx_sink(Box::new(device::tx::UnavailableSink {
                rate: self.info.sample_rate,
                center: self.center(),
            }))?;
        }
        // Close the old device first: the USB device can only be opened once.
        let placeholder: Box<dyn SampleSource> = Box::new(NullSource(self.info.clone()));
        drop(std::mem::replace(&mut self.source, placeholder));
        self.control = None;
        let (source, control, tx) = match open_source(&cfg) {
            Ok(x) => x,
            Err(e) => {
                // Try to get back to the previous rate.
                let mut old = cfg.clone();
                old.sample_rate = Some(self.info.sample_rate);
                let (s, c, tx) = open_source(&old)
                    .context("could not reopen the device at the previous rate")?;
                self.source = s;
                self.control = c;
                if let (true, Some(tx)) = (device_tx, tx) {
                    self.swap_tx_sink(tx)?;
                }
                return Err(e);
            }
        };
        self.source = source;
        self.control = control;
        if device_tx {
            match tx {
                Some(tx) => self.swap_tx_sink(tx)?,
                None => {
                    tracing::warn!(device = %self.name, "device reopened without a transmitter")
                }
            }
        }
        self.info = self.source.info();
        self.cfg.sample_rate = Some(self.info.sample_rate);
        let rebuilt: Vec<ChannelRx> = self
            .channels
            .iter()
            .map(|c| self.build_rx(&c.cfg, c.freq))
            .collect();
        for (c, rx) in self.channels.iter_mut().zip(rebuilt) {
            c.rx = rx;
        }
        self.retune_channels();
        self.spectrum = None;
        Ok(())
    }

    /// Process until the source ends, `shutdown` is set, or a Stop command arrives.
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
        if let Some((sink, rx)) = self.tx_pending.take() {
            let setup = TxSetup {
                device: self.name.clone(),
                sink,
                armed: self.tx_armed,
                ranges: self.cfg.tx_ranges.clone(),
                events: events.clone(),
                transmitting: self.transmitting.clone(),
            };
            match crate::tx::spawn_worker(setup, rx) {
                Ok(h) => self.tx_worker = Some(h),
                Err(e) => tracing::error!("TX worker: {e}"),
            }
        }
        let mut buf = SampleBuf::for_kind(self.info.kind);
        let mut frames: Vec<Frame> = Vec::new();
        let mut start = Instant::now();
        let mut paced: u64 = 0;
        let mut consumed: u64 = 0;
        let mut last_status = Instant::now();
        let mut last_sample = Instant::now();
        let mut error: Option<String> = None;
        let block = if self.control.is_some() {
            1 << 18
        } else {
            FILE_BLOCK
        };
        'outer: while !shutdown.load(Ordering::Relaxed) {
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                let rate_before = self.info.sample_rate;
                if !self.handle(cmd, &events) {
                    break 'outer;
                }
                if self.info.sample_rate != rate_before {
                    buf = SampleBuf::for_kind(self.info.kind);
                    start = Instant::now();
                    paced = 0;
                }
            }
            let n = match self.source.read(block, &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    last_sample = Instant::now();
                    if error.take().is_some() {
                        tracing::info!(device = %self.name, "samples flowing again");
                    }
                    n
                }
                Err(DeviceError::Timeout) => {
                    if last_sample.elapsed() > Duration::from_secs(3) && error.is_none() {
                        let msg = "no samples from the device for 3 s".to_string();
                        tracing::warn!(device = %self.name, "{msg}");
                        error = Some(msg);
                    }
                    0
                }
                Err(e) => return Err(e.into()),
            };
            consumed += n as u64;
            paced += n as u64;

            if n > 0 {
                self.process_block(&buf, &mut frames, &events);
                self.afc_step();
                self.scope_step();
                self.rig_step(&events);
                self.tx_step(&events);
            }

            if self.taps.spectrum_enabled.load(Ordering::Relaxed) && n > 0 {
                let (size, fps, avg) = self.spectrum_cfg;
                let rate = self.info.sample_rate;
                let center = self.center();
                let sa = self
                    .spectrum
                    .get_or_insert_with(|| SpectrumAnalyzer::new(size, rate, fps));
                sa.averaging = avg;
                let frame = match &buf {
                    SampleBuf::Complex(iq) => sa.push(iq),
                    SampleBuf::Real(a) => sa.push_real(a),
                };
                if let Some(db) = frame {
                    let mut sp = self.taps.spectrum.lock().unwrap();
                    sp.seq += 1;
                    sp.center = center;
                    sp.rate = rate;
                    sp.db.clear();
                    sp.db.extend_from_slice(db);
                }
            }

            if last_status.elapsed() > Duration::from_millis(100) {
                last_status = Instant::now();
                self.publish_status(consumed, error.clone());
            }

            if self.cfg.realtime && self.control.is_none() {
                let due = Duration::from_secs_f64(paced as f64 / self.info.sample_rate);
                if let Some(wait) = due.checked_sub(start.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
        }

        // TX stops first (spec: clean shutdown with TX stopped before anything else).
        if let Some(req) = self.tx_req.take() {
            let _ = req.send(TxRequest::Stop);
        }
        if let Some(h) = self.tx_worker.take() {
            let _ = h.join();
        }
        if let Some(ev) = &events {
            let _ = ev.send(EngineEvent::SourceFinished {
                device: self.name.clone(),
            });
        }
        self.publish_status(consumed, error);
        {
            let mut st = self.taps.status.lock().unwrap();
            st.running = false;
            st.finished = true;
        }
        let secs = consumed as f64 / self.info.sample_rate;
        let stats = RunnerStats {
            device: self.name.clone(),
            channels: self
                .channels
                .iter()
                .map(|c| {
                    (
                        c.cfg.name.clone().unwrap_or_default(),
                        c.frames,
                        c.rx.bad_fcs(),
                    )
                })
                .collect(),
        };
        for (name, good, bad) in &stats.channels {
            tracing::info!(device = %self.name, channel = %name, frames = good, bad_fcs = bad,
                seconds = format!("{secs:.1}"), "channel finished");
        }
        Ok(stats)
    }

    /// Forward KISS client frames / parameter commands to the TX worker; publish DCD and TX
    /// frequency for channel access.
    fn tx_step(&mut self, events: &Option<Sender<EngineEvent>>) {
        use kiss::Command;
        for (i, c) in self.channels.iter_mut().enumerate() {
            c.tx_shared.dcd.store(c.rx.dcd(), Ordering::Relaxed);
            c.tx_shared.set_freq(c.tx_freq);
            while let Ok(inb) = c.inbound.try_recv() {
                let f = inb.frame;
                let Some(req) = &self.tx_req else {
                    if !self.warned_no_tx {
                        self.warned_no_tx = true;
                        let msg = format!(
                            "{}: KISS client sent a frame but this device cannot transmit",
                            self.name
                        );
                        tracing::warn!("{msg}");
                        if let Some(ev) = events {
                            let _ = ev.send(EngineEvent::Error {
                                device: self.name.clone(),
                                message: msg,
                            });
                        }
                    }
                    continue;
                };
                let txc = c.cfg.tx.get_or_insert_with(Default::default);
                let v = f.data.first().copied().unwrap_or(0) as u32;
                let params_changed = match f.command {
                    Command::Data => {
                        let _ = req.send(TxRequest::Frame {
                            channel: i,
                            data: f.data,
                        });
                        false
                    }
                    Command::TxDelay => {
                        txc.txdelay_ms = v * 10;
                        true
                    }
                    Command::Persistence => {
                        txc.persist = v as u8;
                        true
                    }
                    Command::SlotTime => {
                        txc.slottime_ms = v * 10;
                        true
                    }
                    Command::TxTail => {
                        txc.txtail_ms = v * 10;
                        true
                    }
                    Command::FullDuplex => {
                        txc.full_duplex = v != 0;
                        true
                    }
                    _ => false,
                };
                if params_changed {
                    let _ = req.send(TxRequest::Params {
                        channel: i,
                        tx: txc.clone(),
                    });
                }
            }
        }
    }

    /// Apply frequency changes from rigctld clients (Gpredict Doppler control).
    fn rig_step(&mut self, events: &Option<Sender<EngineEvent>>) {
        let mut retune: Option<f64> = None;
        let center = self.center();
        let rate = self.info.sample_rate;
        for c in &mut self.channels {
            let Some((_, rx)) = &c.rig else { continue };
            let mut new_rx = None;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    rigctl::RigEvent::SetRx(f) => new_rx = Some(f),
                    rigctl::RigEvent::SetTx(f) => {
                        // TX applies it at the next frame boundary (P3 TX path).
                        c.tx_freq = f;
                    }
                }
            }
            if let Some(f) = new_rx {
                c.freq = f;
                c.afc_shift = 0.0;
                let inside = (f - center).abs() < rate / 2.0 - channel_halfwidth(&c.cfg);
                if inside || self.control.is_none() {
                    c.rx.set_offset(f - center);
                    c.in_band = (f - center).abs() < rate / 2.0;
                } else {
                    retune = Some(f);
                }
            }
        }
        if let Some(f) = retune {
            // Channel left the captured band: retune the SDR (keeps the DC spike off the channel).
            let new_center = f + config::CENTER_OFFSET_HZ.min(rate / 4.0);
            let name = self.name.clone();
            if let Some(ev) = events {
                let _ = ev.send(EngineEvent::Info {
                    device: name,
                    message: format!("rigctl: retuning SDR to {:.4} MHz", new_center / 1e6),
                });
            }
            self.handle(EngineCmd::SetCenterFreq(new_center), events);
        }
    }

    /// Publish the newest eye-diagram points (keep the last few thousand).
    fn scope_step(&mut self) {
        let Some(i) = self.scope_channel else { return };
        self.scope_buf.clear();
        self.channels[i].rx.drain_scope(&mut self.scope_buf);
        if self.scope_buf.is_empty() {
            return;
        }
        const KEEP: usize = 6000;
        let mut sc = self.taps.scope.lock().unwrap();
        sc.points.extend_from_slice(&self.scope_buf);
        let excess = sc.points.len().saturating_sub(KEEP);
        sc.points.drain(..excess);
        sc.seq += 1;
    }

    /// Nudge AFC-enabled channels toward their measured carrier offset (only while DCD).
    fn afc_step(&mut self) {
        let center = self.center();
        for c in &mut self.channels {
            // LoRa measures the carrier of every packet itself (up to ±BW/4); retuning
            // mid-packet would break its lock.
            if !c.cfg.afc
                || !c.rx.dcd()
                || self.info.kind != StreamKind::Iq
                || c.cfg.mode == config::Mode::Lora
            {
                continue;
            }
            // The measured offset is relative to the current (already shifted) channel.
            let err = c.rx.freq_offset();
            if err.abs() < 50.0 {
                continue;
            }
            let range = c.cfg.afc_range.abs();
            c.afc_shift = (c.afc_shift + 0.25 * err).clamp(-range, range);
            c.rx.afc_retune(c.freq + c.afc_shift - center);
        }
    }

    fn process_block(
        &mut self,
        buf: &SampleBuf,
        frames: &mut Vec<Frame>,
        events: &Option<Sender<EngineEvent>>,
    ) {
        for ch in &mut self.channels {
            if !ch.in_band {
                continue;
            }
            frames.clear();
            match buf {
                SampleBuf::Real(a) => ch.rx.process_audio(a, frames),
                SampleBuf::Complex(iq) => ch.rx.process_iq(iq, frames),
            }
            let cname = ch.cfg.name.as_deref().unwrap_or("");
            for f in frames.drain(..) {
                ch.frames += 1;
                ch.kiss.broadcast(&f.data);
                let tnc2 = if ch.cfg.mode.is_ax25() && ch.cfg.framing == config::RxFraming::Ax25 {
                    Ax25Frame::parse(&f.data).ok().map(|a| a.to_tnc2())
                } else {
                    None
                };
                match &tnc2 {
                    Some(t) => tracing::info!(target: "frames", "[{cname}] {t}"),
                    None => tracing::info!(target: "frames", "[{cname}] {}", describe_raw(&f.data)),
                }
                if let Some(ev) = events {
                    let _ = ev.send(EngineEvent::Frame {
                        device: self.name.clone(),
                        channel: cname.to_string(),
                        freq: ch.freq,
                        time: std::time::SystemTime::now(),
                        data: f.data,
                        tnc2,
                    });
                }
            }
        }
    }
}

/// Hex dump plus printable ASCII for frames that are not AX.25.
pub fn describe_raw(data: &[u8]) -> String {
    let hex: Vec<String> = data.iter().map(|b| format!("{b:02x}")).collect();
    let ascii: String = data
        .iter()
        .map(|&b| {
            if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    format!("{} bytes: {} |{}|", data.len(), hex.join(" "), ascii)
}

/// Stand-in while a device is being reopened.
struct NullSource(StreamInfo);

impl SampleSource for NullSource {
    fn info(&self) -> StreamInfo {
        self.0.clone()
    }
    fn read(&mut self, _max: usize, _buf: &mut SampleBuf) -> device::Result<usize> {
        Err(DeviceError::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::tests::fm_afsk_iq;
    use config::Mode;

    fn write_cf32(path: &std::path::Path, iq: &[dsp::C32]) {
        let mut b = Vec::with_capacity(iq.len() * 8);
        for x in iq {
            b.extend(x.re.to_le_bytes());
            b.extend(x.im.to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn commands_retune_and_report_config() {
        let path =
            std::env::temp_dir().join(format!("sdrmodem-runner-{}.cf32", std::process::id()));
        write_cf32(&path, &fm_afsk_iq(30_000.0, 4));
        let mut dev = DeviceConfig::new(DeviceKind::File);
        dev.name = Some("t".into());
        dev.input = Some(path.clone());
        dev.sample_rate = Some(240_000.0);
        dev.center_freq = Some(144_000_000.0);
        let mut ch = ChannelConfig::new(Mode::Afsk1200);
        ch.freq = Some(144_000_000.0); // wrong on purpose
        ch.kiss_port = None; // auto-assign
        dev.channels.push(ch);

        let runner = DeviceRunner::new(&dev).unwrap();
        let cmd = runner.sender();
        cmd.send(EngineCmd::SetChannelFreq {
            channel: 0,
            freq: 144_030_000.0,
        })
        .unwrap();
        let (tx, rx) = mpsc::channel();
        cmd.send(EngineCmd::GetConfig(tx)).unwrap();
        let (ev_tx, ev_rx) = mpsc::channel();
        let h = runner
            .spawn(Arc::new(AtomicBool::new(false)), Some(ev_tx))
            .unwrap();
        let cfg = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(cfg.channels[0].freq, Some(144_030_000.0));
        assert!(cfg.channels[0].kiss_port.is_some());
        let stats = h.join().unwrap();
        assert_eq!(stats.channels[0].1, 4);
        let frames = ev_rx
            .try_iter()
            .filter(|e| matches!(e, EngineEvent::Frame { .. }))
            .count();
        assert_eq!(frames, 4);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn spectrum_tap_fills_when_enabled() {
        let path = std::env::temp_dir().join(format!("sdrmodem-spec-{}.cf32", std::process::id()));
        write_cf32(&path, &fm_afsk_iq(-50_000.0, 2));
        let mut dev = DeviceConfig::new(DeviceKind::File);
        dev.input = Some(path.clone());
        dev.sample_rate = Some(240_000.0);
        dev.channels.push(ChannelConfig::new(Mode::Afsk1200));
        let runner = DeviceRunner::new(&dev).unwrap();
        let taps = runner.taps();
        taps.spectrum_enabled.store(true, Ordering::Relaxed);
        runner
            .sender()
            .send(EngineCmd::SetSpectrum {
                fft_size: 1024,
                fps: 1000.0,
                averaging: 0.0,
            })
            .unwrap();
        runner
            .spawn(Arc::new(AtomicBool::new(false)), None)
            .unwrap()
            .join()
            .unwrap();
        let sp = taps.spectrum.lock().unwrap().clone();
        assert!(sp.seq > 0);
        assert_eq!(sp.db.len(), 1024);
        assert_eq!(sp.rate, 240_000.0);
        // Carrier energy sits around -50 kHz → bin 512 - 50/240*1024 ≈ 299.
        let peak = sp
            .db
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap()
            .0;
        assert!((peak as i32 - 299).abs() < 25, "peak bin {peak}");
        let st = taps.status.lock().unwrap();
        assert!(st.finished);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn sx127x_gfsk_iq_end_to_end() {
        use framing::sx127x::{encode, CrcType, LengthMode, Sx127xFormat};
        use modem::fsk::{FskMod, FskParams};
        use modem::AudioModulator;

        let fs = 1_000_000.0;
        let offset = 150_000.0 + 7_000.0; // channel offset + crystal error
        let fmt = Sx127xFormat {
            sync: vec![0x2D, 0xD4],
            length: LengthMode::Variable,
            crc: CrcType::Ibm,
            whitening: true,
            ..Default::default()
        };
        let p = FskParams {
            bitrate: 9_600.0,
            deviation: 4_800.0,
            invert: false,
        };
        let mut iq = Vec::new();
        let mut phase = 0.0f64;
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut sent = Vec::new();
        for i in 0..6 {
            // ~20 ms of noise only, then a burst.
            for _ in 0..20_000 {
                iq.push(dsp::C32::new(0.2 * noise(), 0.2 * noise()));
            }
            let body = format!("SX1278 telemetry #{i}").into_bytes();
            let mut bits = encode(&fmt, &body, 5);
            bits.extend([0u8; 8]);
            sent.push(body);
            let mut freq = Vec::new();
            FskMod::new(fs, p, Some(0.5)).modulate(&bits, &mut freq);
            for f in freq {
                phase += std::f64::consts::TAU * (f as f64 + offset) / fs;
                iq.push(dsp::C32::new(
                    0.5 * phase.cos() as f32 + 0.2 * noise(),
                    0.5 * phase.sin() as f32 + 0.2 * noise(),
                ));
            }
        }
        let path = std::env::temp_dir().join(format!("sdrmodem-sx-{}.cf32", std::process::id()));
        write_cf32(&path, &iq);

        let mut dev = DeviceConfig::new(DeviceKind::File);
        dev.input = Some(path.clone());
        dev.sample_rate = Some(fs);
        dev.center_freq = Some(433_000_000.0);
        let mut ch = ChannelConfig::new(Mode::Sx127x);
        ch.freq = Some(433_150_000.0);
        ch.sx127x = Some(config::Sx127xConfig {
            bitrate: 9_600.0,
            deviation: 4_800.0,
            sync_word: "2DD4".into(),
            crc: "ibm".into(),
            whitening: true,
            ..Default::default()
        });
        dev.channels.push(ch);
        let (ev_tx, ev_rx) = mpsc::channel();
        let h = DeviceRunner::new(&dev)
            .unwrap()
            .spawn(Arc::new(AtomicBool::new(false)), Some(ev_tx))
            .unwrap();
        h.join().unwrap();
        let got: Vec<Vec<u8>> = ev_rx
            .try_iter()
            .filter_map(|e| match e {
                EngineEvent::Frame { data, tnc2, .. } => {
                    assert!(tnc2.is_none());
                    Some(data)
                }
                _ => None,
            })
            .collect();
        assert_eq!(got, sent);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn afc_follows_offset_carrier() {
        let path = std::env::temp_dir().join(format!("sdrmodem-afc-{}.cf32", std::process::id()));
        write_cf32(&path, &fm_afsk_iq(27_500.0, 12));
        let mut dev = DeviceConfig::new(DeviceKind::File);
        dev.input = Some(path.clone());
        dev.sample_rate = Some(240_000.0);
        dev.center_freq = Some(144_000_000.0);
        let mut ch = ChannelConfig::new(Mode::Afsk1200);
        ch.freq = Some(144_025_000.0); // 2.5 kHz below the signal
        ch.afc = true;
        dev.channels.push(ch);
        let runner = DeviceRunner::new(&dev).unwrap();
        let taps = runner.taps();
        let stats = runner
            .spawn(Arc::new(AtomicBool::new(false)), None)
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(stats.channels[0].1, 12);
        let st = taps.status.lock().unwrap();
        let shift = st.channels[0].afc_shift;
        assert!((shift - 2_500.0).abs() < 400.0, "AFC shift {shift}");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn rigctl_client_moves_channel() {
        use std::io::{Read, Write};
        let path = std::env::temp_dir().join(format!("sdrmodem-rig-{}.cf32", std::process::id()));
        write_cf32(&path, &fm_afsk_iq(40_000.0, 4));
        let mut dev = DeviceConfig::new(DeviceKind::File);
        dev.input = Some(path.clone());
        dev.sample_rate = Some(240_000.0);
        dev.center_freq = Some(145_000_000.0);
        let mut ch = ChannelConfig::new(Mode::Afsk1200);
        ch.freq = Some(145_010_000.0); // wrong: signal is at +40 kHz
        ch.rigctl_port = Some(0); // ephemeral
        dev.channels.push(ch);
        let runner = DeviceRunner::new(&dev).unwrap();
        let addr = runner.channels[0].rig.as_ref().unwrap().0.local_addr();
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        c.write_all(b"F 145040000\n").unwrap();
        let mut buf = [0u8; 16];
        let n = c.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"RPRT 0\n");
        let taps = runner.taps();
        let stats = runner
            .spawn(Arc::new(AtomicBool::new(false)), None)
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(stats.channels[0].1, 4);
        assert_eq!(taps.status.lock().unwrap().channels[0].freq, 145_040_000.0);
        std::fs::remove_file(path).ok();
    }
}
