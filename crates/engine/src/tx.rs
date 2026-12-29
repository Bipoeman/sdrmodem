//! Transmit path: framing → line bits → modulation → TX sink, with TNC-style channel access.
//!
//! One [`TxWorker`] thread per TX-capable device. Frames arrive from KISS clients; each channel
//! has its own queue and parameters (TXDELAY, PERSIST, SLOTTIME, TXTAIL, full duplex).
//! Safety: nothing is sent unless the device is armed, the TX frequency is inside an allowed
//! range, and the transmission fits within the watchdog limit.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use config::{ChannelConfig, Mode, TxConfig, TxFraming};
use device::tx::{TxKind, TxSink};
use dsp::fm::FmModulator;
use dsp::C32;
use framing::hdlc::HdlcEncoder;
use framing::scrambler::G3ruhScrambler;
use framing::sx127x::{encode as sx_encode, CrcType, LengthMode, Sx127xFormat};
use modem::afsk::{AfskMod, AfskParams};
use modem::fsk::{FskMod, FskParams};
use modem::AudioModulator;

/// Per-channel state shared between the RX runner, the TX worker and status reporting.
#[derive(Default, Debug)]
pub struct TxShared {
    /// Data carrier detect from the receiver (channel busy).
    pub dcd: AtomicBool,
    /// TX frequency in Hz (f64 bits); read at the start of each transmission.
    pub tx_freq: AtomicU64,
    pub active: AtomicBool,
    pub sent: AtomicU64,
    pub refused: AtomicU64,
}

impl TxShared {
    pub fn set_freq(&self, hz: f64) {
        self.tx_freq.store(hz.to_bits(), Ordering::Relaxed);
    }
    pub fn freq(&self) -> f64 {
        f64::from_bits(self.tx_freq.load(Ordering::Relaxed))
    }
}

pub enum TxRequest {
    Frame {
        channel: usize,
        data: Vec<u8>,
    },
    /// Replace a channel's TX parameters (KISS parameter commands / GUI).
    Params {
        channel: usize,
        tx: TxConfig,
    },
    Arm(bool),
    AddChannel {
        mode: Mode,
        cfg: Box<ChannelConfig>,
        shared: Arc<TxShared>,
    },
    RemoveChannel(usize),
    /// Replace the device's TX sink (device reopened, e.g. new sample rate). The old sink is
    /// dropped (transmitter off, handles released) before `done` is signalled. Handled between
    /// transmissions, never during one.
    SwapSink {
        sink: Box<dyn TxSink>,
        done: std::sync::mpsc::SyncSender<()>,
    },
    Stop,
}

fn baud_of(mode: Mode, cfg: &ChannelConfig) -> f64 {
    match mode {
        Mode::Afsk1200 | Mode::V23 => 1200.0,
        Mode::Afsk300 => 300.0,
        Mode::G3ruh4800 => 4800.0,
        Mode::G3ruh9600 => 9600.0,
        Mode::G3ruh19200 => 19200.0,
        Mode::Gmsk => cfg.gmsk_or_default().baud,
        Mode::Sx127x => cfg.sx127x_or_default().bitrate,
        // Chip rate (only used for timing estimates; LoRa has its own air-time formula).
        Mode::Lora => cfg.lora_or_default().bandwidth,
        Mode::Qpsk2400 => 2400.0,
        Mode::Bpsk | Mode::Qpsk => cfg.psk_or_default().baud,
    }
}

fn default_deviation(mode: Mode, cfg: &ChannelConfig) -> f64 {
    match mode {
        Mode::Afsk1200 | Mode::V23 | Mode::Afsk300 => 3000.0,
        Mode::G3ruh4800 | Mode::G3ruh9600 | Mode::G3ruh19200 => {
            (3000.0 * baud_of(mode, cfg) / 9600.0).max(2000.0)
        }
        Mode::Gmsk => {
            let g = cfg.gmsk_or_default();
            g.deviation.unwrap_or(g.baud / 4.0)
        }
        Mode::Sx127x => cfg.sx127x_or_default().deviation,
        Mode::Lora => 0.0,
        Mode::Qpsk2400 => 3000.0,
        Mode::Bpsk | Mode::Qpsk => 0.0,
    }
}

fn sx_format(cfg: &ChannelConfig) -> Sx127xFormat {
    let s = cfg.sx127x_or_default();
    Sx127xFormat {
        sync: s.sync_bytes().unwrap_or_else(|_| vec![0x01; 4]),
        sync_errors: 0,
        length: match s.length {
            config::Sx127xLength::Fixed(n) => LengthMode::Fixed(n as usize),
            config::Sx127xLength::Variable(_) => LengthMode::Variable,
        },
        address: s.address,
        crc: match s.crc.to_ascii_lowercase().as_str() {
            "ibm" => CrcType::Ibm,
            "none" => CrcType::None,
            _ => CrcType::Ccitt,
        },
        whitening: s.whitening,
        preamble_bits: 0,
    }
}

/// NRZI encoder for FX.25 data bits (0 = transition).
struct Nrzi(u8);

impl Nrzi {
    fn put(&mut self, bit: u8, out: &mut Vec<u8>) {
        if bit & 1 == 0 {
            self.0 ^= 1;
        }
        out.push(self.0);
    }
}

/// Line bits for one transmission of `frames` (AX.25 frames without FCS, or raw payloads for
/// SX127x). Includes TXDELAY preamble and TXTAIL; scrambled for G3RUH-family modes.
pub fn transmission_bits(
    mode: Mode,
    cfg: &ChannelConfig,
    tx: &TxConfig,
    frames: &[Vec<u8>],
) -> Vec<u8> {
    let baud = baud_of(mode, cfg);
    let delay_bytes = ((tx.txdelay_ms as f64 / 1000.0 * baud / 8.0).ceil() as usize).max(1);
    let tail_bytes = ((tx.txtail_ms as f64 / 1000.0 * baud / 8.0).ceil() as usize).max(1);
    let mut bits = Vec::new();

    if mode == Mode::Lora {
        // LoRa is modulated straight from the payloads (see `modulate_frames`).
        return bits;
    }
    if mode == Mode::Sx127x {
        let fmt = sx_format(cfg);
        // A receiving SX127x has to finish the previous packet, restart RX and detect the
        // preamble again: give back-to-back packets >= 4 ms of preamble (3 bytes minimum).
        let between = ((cfg.sx127x_or_default().bitrate * 0.004 / 8.0).ceil() as usize).max(3);
        for (i, f) in frames.iter().enumerate() {
            bits.extend(sx_encode(
                &fmt,
                f,
                if i == 0 { delay_bytes.max(3) } else { between },
            ));
        }
        bits.extend(std::iter::repeat_n(0u8, 8 * tail_bytes.min(4)));
        return bits;
    }

    let scrambled = match mode {
        Mode::G3ruh4800 | Mode::G3ruh9600 | Mode::G3ruh19200 => true,
        Mode::Gmsk => cfg.gmsk_or_default().scrambler,
        Mode::Bpsk | Mode::Qpsk => cfg.psk_or_default().scrambler,
        _ => false,
    };
    match tx.framing {
        TxFraming::Ax25 => {
            let mut enc = HdlcEncoder::new();
            for (i, f) in frames.iter().enumerate() {
                let pre = if i == 0 { delay_bytes } else { 1 };
                let post = if i + 1 == frames.len() { tail_bytes } else { 0 };
                enc.encode(f, pre, post, &mut bits);
            }
        }
        TxFraming::Fx25 => {
            let mut nrzi = Nrzi(0);
            let flag = |n: usize, nrzi: &mut Nrzi, bits: &mut Vec<u8>| {
                for _ in 0..n {
                    for i in 0..8 {
                        nrzi.put((0x7E >> i) & 1, bits);
                    }
                }
            };
            flag(delay_bytes, &mut nrzi, &mut bits);
            for f in frames {
                match framing::fx25::encode(f, tx.fx25_check as usize) {
                    Some(data) => data.iter().for_each(|&b| nrzi.put(b, &mut bits)),
                    None => {
                        // Too long for FX.25: fall back to plain AX.25 for this frame.
                        let mut enc = HdlcEncoder::new();
                        let mut plain = Vec::new();
                        enc.encode(f, 1, 1, &mut plain);
                        // Re-express as NRZI-continuous: decode plain's transitions.
                        let mut prev = 0u8;
                        for b in plain {
                            nrzi.put((b == prev) as u8, &mut bits);
                            prev = b;
                        }
                    }
                }
                flag(2, &mut nrzi, &mut bits);
            }
            flag(tail_bytes, &mut nrzi, &mut bits);
        }
        TxFraming::Il2p => {
            // IL2P: preamble bytes 0x55 (MSB first), no NRZI, never G3RUH-scrambled.
            let pre = |n: usize, bits: &mut Vec<u8>| {
                for _ in 0..n {
                    for i in (0..8).rev() {
                        bits.push((0x55u8 >> i) & 1);
                    }
                }
            };
            pre(delay_bytes, &mut bits);
            for f in frames {
                if let Some(b) = framing::il2p::encode(f, tx.il2p_max_fec) {
                    bits.extend(b);
                }
            }
            pre(tail_bytes, &mut bits);
            return bits;
        }
    }
    if scrambled {
        let mut s = G3ruhScrambler::default();
        bits.iter_mut().for_each(|b| *b = s.bit(*b));
    }
    bits
}

/// Silence between back-to-back LoRa packets (the receiving chip restarts RX).
const LORA_GAP_S: f64 = 0.01;

/// Air time of one transmission of `frames`, seconds.
pub fn tx_seconds(mode: Mode, cfg: &ChannelConfig, tx: &TxConfig, frames: &[Vec<u8>]) -> f64 {
    if mode == Mode::Lora {
        let p = crate::channel::lora_params(cfg);
        let n = frames.len() as f64;
        return frames.iter().map(|f| p.airtime(f.len())).sum::<f64>()
            + LORA_GAP_S * (n - 1.0).max(0.0);
    }
    transmission_bits(mode, cfg, tx, frames).len() as f64 / baud_of(mode, cfg)
}

/// Frames → modulated samples for a sink of `kind` at `rate`, carrier `offset` Hz from the
/// sink centre. `None` if the mode cannot be sent through this kind of sink.
pub fn modulate_frames(
    mode: Mode,
    cfg: &ChannelConfig,
    tx: &TxConfig,
    frames: &[Vec<u8>],
    kind: TxKind,
    rate: f64,
    offset: f64,
) -> Option<Modulated> {
    if mode == Mode::Lora {
        if kind != TxKind::Iq {
            return None;
        }
        let p = crate::channel::lora_params(cfg);
        let mut iq = modem::lora::modulate(&p, frames, rate, offset, LORA_GAP_S);
        iq.iter_mut().for_each(|x| *x *= 0.7);
        return Some(Modulated::Iq(iq));
    }
    let bits = transmission_bits(mode, cfg, tx, frames);
    Some(modulate(mode, cfg, tx, &bits, kind, rate, offset))
}

/// Modulated output of one transmission.
pub enum Modulated {
    Audio(Vec<f32>),
    Iq(Vec<C32>),
}

/// Modulate line bits for a sink of `kind` at `rate`, carrier `offset` Hz from the sink centre.
pub fn modulate(
    mode: Mode,
    cfg: &ChannelConfig,
    tx: &TxConfig,
    bits: &[u8],
    kind: TxKind,
    rate: f64,
    offset: f64,
) -> Modulated {
    let baud = baud_of(mode, cfg);
    let dev = tx.deviation.unwrap_or_else(|| default_deviation(mode, cfg));
    if matches!(mode, Mode::Qpsk2400 | Mode::Bpsk | Mode::Qpsk) {
        return modulate_psk(mode, cfg, dev, bits, kind, rate, offset);
    }
    let mod_rate = if kind == TxKind::Audio {
        rate
    } else {
        (48_000.0f64).max(10.0 * baud)
    };
    // Modulating signal (normalised to ±1) at mod_rate.
    let (signal, ssb) = match mode {
        Mode::Afsk1200 | Mode::V23 | Mode::Afsk300 => {
            let p = match mode {
                Mode::Afsk1200 => AfskParams::BELL202,
                Mode::V23 => AfskParams {
                    mark_hz: 1300.0,
                    space_hz: 2100.0,
                    baud: 1200.0,
                },
                _ => AfskParams {
                    mark_hz: 1600.0,
                    space_hz: 1800.0,
                    baud: 300.0,
                },
            };
            let mut m = AfskMod::new(mod_rate, p);
            m.amplitude = 1.0;
            let mut a = Vec::new();
            m.modulate(bits, &mut a);
            (a, mode == Mode::Afsk300)
        }
        _ => {
            let bt = match mode {
                Mode::Sx127x => None,
                _ => Some(0.5),
            };
            let p = FskParams {
                bitrate: baud,
                deviation: 1.0,
                invert: false,
            };
            let mut f = Vec::new();
            FskMod::new(mod_rate, p, bt).modulate(bits, &mut f);
            (f, false)
        }
    };
    match kind {
        TxKind::Audio => Modulated::Audio(signal.iter().map(|x| 0.5 * x).collect()),
        TxKind::Iq if ssb => {
            // HF packet: upper sideband = the audio tones as an analytic signal above the dial.
            let mut fm = FmModulator::new(mod_rate, rate);
            let mut out = Vec::new();
            // Instantaneous frequency of the tones: recover from the AFSK bits directly.
            let p = AfskParams {
                mark_hz: 1600.0,
                space_hz: 1800.0,
                baud: 300.0,
            };
            let sps = mod_rate / p.baud;
            let mut freq = Vec::with_capacity(signal.len());
            let mut clock = 0.0;
            for &b in bits {
                let f = if b & 1 == 1 { p.mark_hz } else { p.space_hz } as f32;
                clock += sps;
                while clock >= 1.0 {
                    freq.push(f);
                    clock -= 1.0;
                }
            }
            fm.process(&freq, offset, &mut out);
            Modulated::Iq(out)
        }
        TxKind::Iq => {
            let freq: Vec<f32> = signal.iter().map(|x| x * dev as f32).collect();
            let mut out = Vec::new();
            FmModulator::new(mod_rate, rate).process(&freq, offset, &mut out);
            Modulated::Iq(out)
        }
    }
}

/// PSK transmit: shaped symbols at baseband, then
/// - audio sinks: real signal on the audio carrier (1800 Hz for qpsk2400),
/// - IQ sinks: qpsk2400 FM-modulates that audio; RF bpsk/qpsk is shifted to `offset` directly.
fn modulate_psk(
    mode: Mode,
    cfg: &ChannelConfig,
    dev: f64,
    bits: &[u8],
    kind: TxKind,
    rate: f64,
    offset: f64,
) -> Modulated {
    use crate::channel::{psk_audio_carrier, psk_params};
    use modem::psk::PskMod;
    let mut p = psk_params(cfg);
    // BPSK is always sent as plain (coherent) BPSK like the satellites do; "differential" is a
    // receiver detection choice only.
    if mode == Mode::Bpsk {
        p.differential = false;
    }
    let audio_domain = kind == TxKind::Audio || mode == Mode::Qpsk2400;
    let bb_rate = if audio_domain && kind == TxKind::Iq {
        48_000.0
    } else {
        rate
    };
    let mut bb = Vec::new();
    let mut m = PskMod::new(bb_rate, p);
    m.modulate(bits, &mut bb);
    m.flush(&mut bb);
    if audio_domain {
        let fc = psk_audio_carrier(cfg);
        let w = std::f64::consts::TAU * fc / bb_rate;
        let audio: Vec<f32> = bb
            .iter()
            .enumerate()
            .map(|(n, x)| 0.45 * (*x * C32::from_polar(1.0, (w * n as f64) as f32)).re)
            .collect();
        if kind == TxKind::Audio {
            return Modulated::Audio(audio);
        }
        let freq: Vec<f32> = audio.iter().map(|a| a / 0.45 * dev as f32).collect();
        let mut out = Vec::new();
        FmModulator::new(bb_rate, rate).process(&freq, offset, &mut out);
        return Modulated::Iq(out);
    }
    let w = std::f64::consts::TAU * offset / rate;
    Modulated::Iq(
        bb.iter()
            .enumerate()
            .map(|(n, x)| *x * 0.7 * C32::from_polar(1.0, (w * n as f64) as f32))
            .collect(),
    )
}

struct TxChannel {
    mode: Mode,
    cfg: ChannelConfig,
    tx: TxConfig,
    shared: Arc<TxShared>,
    queue: VecDeque<Vec<u8>>,
    next_try: Instant,
}

/// Simple xorshift for p-persistence.
struct Rng(u64);
impl Rng {
    fn next_u8(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u8
    }
}

/// Device-wide TX context handed to the worker.
pub struct TxSetup {
    pub device: String,
    pub sink: Box<dyn TxSink>,
    pub armed: bool,
    pub ranges: Vec<[f64; 2]>,
    pub events: Option<Sender<crate::EngineEvent>>,
    pub transmitting: Arc<AtomicBool>,
}

pub fn spawn_worker(
    setup: TxSetup,
    rx: Receiver<TxRequest>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("tx-{}", setup.device))
        .spawn(move || run_worker(setup, rx))
}

fn allowed(ranges: &[[f64; 2]], hz: f64) -> bool {
    ranges
        .iter()
        .any(|r| hz >= r[0].min(r[1]) && hz <= r[0].max(r[1]))
}

fn run_worker(mut s: TxSetup, rx: Receiver<TxRequest>) {
    let mut chans: Vec<TxChannel> = Vec::new();
    let mut rng = Rng(0x2545_F491_4F6C_DD1D ^ std::process::id() as u64);
    let note = |s: &TxSetup, msg: String, error: bool| {
        if error {
            tracing::warn!(device = %s.device, "{msg}");
        } else {
            tracing::info!(device = %s.device, "{msg}");
        }
        if let Some(ev) = &s.events {
            let ev2 = if error {
                crate::EngineEvent::Error {
                    device: s.device.clone(),
                    message: msg,
                }
            } else {
                crate::EngineEvent::Info {
                    device: s.device.clone(),
                    message: msg,
                }
            };
            let _ = ev.send(ev2);
        }
    };
    loop {
        // Wait for work, but wake up for pending channel-access retries.
        let timeout = chans
            .iter()
            .filter(|c| !c.queue.is_empty())
            .map(|c| c.next_try.saturating_duration_since(Instant::now()))
            .min()
            .unwrap_or(Duration::from_millis(500));
        match rx.recv_timeout(timeout) {
            Ok(TxRequest::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(TxRequest::Arm(a)) => {
                s.armed = a;
                note(
                    &s,
                    format!("transmit {}", if a { "ARMED" } else { "disarmed" }),
                    false,
                );
            }
            Ok(TxRequest::AddChannel { mode, cfg, shared }) => {
                let tx = cfg.tx.clone().unwrap_or_default();
                chans.push(TxChannel {
                    mode,
                    cfg: *cfg,
                    tx,
                    shared,
                    queue: VecDeque::new(),
                    next_try: Instant::now(),
                });
            }
            Ok(TxRequest::SwapSink { sink, done }) => {
                drop(std::mem::replace(&mut s.sink, sink));
                let _ = done.send(());
            }
            Ok(TxRequest::RemoveChannel(i)) => {
                if i < chans.len() {
                    chans.remove(i);
                }
            }
            Ok(TxRequest::Params { channel, tx }) => {
                if let Some(c) = chans.get_mut(channel) {
                    c.tx = tx;
                }
            }
            Ok(TxRequest::Frame { channel, data }) => {
                let Some(c) = chans.get_mut(channel) else {
                    continue;
                };
                if !c.tx.enabled {
                    c.shared.refused.fetch_add(1, Ordering::Relaxed);
                    note(
                        &s,
                        format!("channel {channel}: TX not enabled, frame dropped"),
                        true,
                    );
                    continue;
                }
                if !s.armed {
                    c.shared.refused.fetch_add(1, Ordering::Relaxed);
                    note(&s, "transmit is not armed; frame dropped".into(), true);
                    continue;
                }
                if c.queue.len() >= 64 {
                    c.shared.refused.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                if c.queue.is_empty() {
                    c.next_try = Instant::now();
                }
                c.queue.push_back(data);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        // Channel access for every channel with queued frames.
        let now = Instant::now();
        for (i, c) in chans.iter_mut().enumerate() {
            if c.queue.is_empty() || c.next_try > now {
                continue;
            }
            let clear = c.tx.full_duplex || !c.shared.dcd.load(Ordering::Relaxed);
            let go = c.tx.full_duplex || (clear && rng.next_u8() <= c.tx.persist);
            if !go {
                c.next_try = now + Duration::from_millis(c.tx.slottime_ms.max(10) as u64);
                continue;
            }
            // TX frequency is sampled here, i.e. only changes between transmissions.
            let freq = c.shared.freq();
            if !allowed(&s.ranges, freq) {
                let n = c.queue.len() as u64;
                c.queue.clear();
                c.shared.refused.fetch_add(n, Ordering::Relaxed);
                note(
                    &s,
                    format!(
                        "TX refused: {:.4} MHz is outside the allowed ranges (tx_ranges){}",
                        freq / 1e6,
                        if s.ranges.is_empty() {
                            " — none configured"
                        } else {
                            ""
                        }
                    ),
                    true,
                );
                continue;
            }
            // Take as many frames as fit in the watchdog limit.
            let max_payload = if c.mode == Mode::Lora {
                255
            } else {
                usize::MAX
            };
            let mut batch = Vec::new();
            while let Some(f) = c.queue.front() {
                if f.len() > max_payload {
                    c.queue.pop_front();
                    c.shared.refused.fetch_add(1, Ordering::Relaxed);
                    note(
                        &s,
                        "LoRa payload longer than 255 bytes; dropped".into(),
                        true,
                    );
                    continue;
                }
                batch.push(f.clone());
                if tx_seconds(c.mode, &c.cfg, &c.tx, &batch) > c.tx.max_tx_s {
                    batch.pop();
                    if batch.is_empty() {
                        c.queue.pop_front();
                        c.shared.refused.fetch_add(1, Ordering::Relaxed);
                        note(
                            &s,
                            format!(
                                "frame longer than the {} s TX watchdog; dropped",
                                c.tx.max_tx_s
                            ),
                            true,
                        );
                    }
                    break;
                }
                c.queue.pop_front();
            }
            if batch.is_empty() {
                continue;
            }
            let seconds = tx_seconds(c.mode, &c.cfg, &c.tx, &batch);
            // Radios with a tunable TX LO follow the channel TX frequency between transmissions.
            if let Err(e) = s.sink.tune(freq) {
                let n = batch.len() as u64;
                c.shared.refused.fetch_add(n, Ordering::Relaxed);
                note(&s, format!("TX tune failed: {e}"), true);
                continue;
            }
            let Some(m) = modulate_frames(
                c.mode,
                &c.cfg,
                &c.tx,
                &batch,
                s.sink.kind(),
                s.sink.sample_rate(),
                freq - s.sink.center(),
            ) else {
                c.shared
                    .refused
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
                note(
                    &s,
                    format!(
                        "{} needs an IQ transmitter (SDR), not audio",
                        c.mode.label()
                    ),
                    true,
                );
                continue;
            };
            c.shared.active.store(true, Ordering::Relaxed);
            s.transmitting.store(true, Ordering::Relaxed);
            let r = (|| -> device::Result<()> {
                s.sink.key_up()?;
                match &m {
                    Modulated::Audio(a) => s.sink.write_audio(a)?,
                    Modulated::Iq(iq) => s.sink.write_iq(iq)?,
                }
                s.sink.key_down()
            })();
            c.shared.active.store(false, Ordering::Relaxed);
            s.transmitting.store(false, Ordering::Relaxed);
            match r {
                Ok(()) => {
                    c.shared
                        .sent
                        .fetch_add(batch.len() as u64, Ordering::Relaxed);
                    tracing::info!(device = %s.device, channel = i, frames = batch.len(),
                        seconds = format!("{seconds:.2}"), freq, "transmitted");
                }
                Err(e) => note(&s, format!("TX error: {e}"), true),
            }
            c.next_try = Instant::now() + Duration::from_millis(c.tx.slottime_ms as u64);
        }
    }
    // Stop: drop anything queued; the sink's Drop finishes files / releases the radio.
    for c in &chans {
        c.shared.active.store(false, Ordering::Relaxed);
    }
    s.transmitting.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::ChannelRx;
    use framing::ax25::build_ui;

    fn frames(n: usize) -> Vec<Vec<u8>> {
        (0..n)
            .map(|i| {
                build_ui(
                    "N0CALL-5",
                    "APZ001",
                    &["WIDE1-1"],
                    format!(">TX test {i}").as_bytes(),
                )
            })
            .collect()
    }

    /// TX (audio) → RX (audio) for every mode/framing combination.
    #[test]
    fn audio_loopback_all_modes() {
        let rate = 96_000.0;
        for mode in [
            Mode::Afsk1200,
            Mode::V23,
            Mode::Afsk300,
            Mode::G3ruh4800,
            Mode::G3ruh9600,
            Mode::G3ruh19200,
            Mode::Gmsk,
            Mode::Qpsk2400,
            Mode::Bpsk,
            Mode::Qpsk,
        ] {
            for framing in [TxFraming::Ax25, TxFraming::Fx25, TxFraming::Il2p] {
                let cfg = ChannelConfig::new(mode);
                let tx = TxConfig {
                    framing,
                    ..Default::default()
                };
                let sent = frames(3);
                let bits = transmission_bits(mode, &cfg, &tx, &sent);
                let Modulated::Audio(mut audio) =
                    modulate(mode, &cfg, &tx, &bits, TxKind::Audio, rate, 0.0)
                else {
                    panic!()
                };
                audio.extend(std::iter::repeat_n(0.0, 20_000));
                let mut rx = ChannelRx::for_audio(&cfg, rate);
                let mut got = Vec::new();
                rx.process_audio(&audio, &mut got);
                let got: Vec<Vec<u8>> = got.into_iter().map(|f| f.data).collect();
                assert_eq!(got, sent, "{} {:?}", mode.label(), framing);
            }
        }
    }

    /// TX (IQ at an offset) → RX channel on that offset.
    #[test]
    fn iq_loopback() {
        let rate = 480_000.0;
        for (mode, off) in [
            (Mode::Afsk1200, 25_000.0),
            (Mode::G3ruh9600, -60_000.0),
            (Mode::Afsk300, 10_000.0),
            (Mode::Qpsk2400, 40_000.0),
            (Mode::Bpsk, -30_000.0),
            (Mode::Qpsk, 70_000.0),
        ] {
            let cfg = ChannelConfig::new(mode);
            let tx = TxConfig::default();
            let sent = frames(2);
            let bits = transmission_bits(mode, &cfg, &tx, &sent);
            let Modulated::Iq(mut iq) = modulate(mode, &cfg, &tx, &bits, TxKind::Iq, rate, off)
            else {
                panic!()
            };
            iq.extend(std::iter::repeat_n(C32::new(0.0, 0.0), 50_000));
            let mut rx = ChannelRx::for_iq(&cfg, rate, off);
            let mut got = Vec::new();
            for chunk in iq.chunks(20_000) {
                rx.process_iq(chunk, &mut got);
            }
            assert_eq!(got.len(), 2, "{}", mode.label());
        }
    }

    #[test]
    fn sx127x_tx_roundtrip() {
        let rate = 96_000.0;
        let cfg = ChannelConfig::new(Mode::Sx127x);
        let tx = TxConfig::default();
        let payloads = vec![b"hello sx".to_vec(), b"second".to_vec()];
        let bits = transmission_bits(Mode::Sx127x, &cfg, &tx, &payloads);
        let Modulated::Audio(mut audio) =
            modulate(Mode::Sx127x, &cfg, &tx, &bits, TxKind::Audio, rate, 0.0)
        else {
            panic!()
        };
        audio.extend(std::iter::repeat_n(0.0, 20_000));
        let mut rx = ChannelRx::for_audio(&cfg, rate);
        let mut got = Vec::new();
        rx.process_audio(&audio, &mut got);
        assert_eq!(
            got.into_iter().map(|f| f.data).collect::<Vec<_>>(),
            payloads
        );
    }

    #[test]
    fn lora_tx_roundtrip_through_channel() {
        let rate = 2_400_000.0;
        let off = 100_000.0;
        for (sf, bw) in [(7u8, 125_000.0), (9, 250_000.0), (11, 62_500.0)] {
            let mut cfg = ChannelConfig::new(Mode::Lora);
            let l = cfg.lora.as_mut().unwrap();
            l.sf = sf;
            l.bandwidth = bw;
            let tx = TxConfig::default();
            let sent = vec![b"lora one".to_vec(), vec![0x5A; 100]];
            assert!(
                modulate_frames(Mode::Lora, &cfg, &tx, &sent, TxKind::Audio, rate, off).is_none()
            );
            let Some(Modulated::Iq(mut iq)) =
                modulate_frames(Mode::Lora, &cfg, &tx, &sent, TxKind::Iq, rate, off)
            else {
                panic!()
            };
            let secs = tx_seconds(Mode::Lora, &cfg, &tx, &sent);
            assert!(
                (iq.len() as f64 / rate - secs).abs() < 0.01,
                "airtime {secs} vs {}",
                iq.len() as f64 / rate
            );
            iq.extend(std::iter::repeat_n(C32::new(0.0, 0.0), 100_000));
            let mut rx = ChannelRx::for_iq(&cfg, rate, off);
            let mut got = Vec::new();
            for chunk in iq.chunks(65_536) {
                rx.process_iq(chunk, &mut got);
            }
            let got: Vec<Vec<u8>> = got.into_iter().map(|f| f.data).collect();
            assert_eq!(got, sent, "sf {sf} bw {bw}");
        }
    }
}
