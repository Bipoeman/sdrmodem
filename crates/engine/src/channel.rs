//! Per-channel receive chain.
//!
//! ```text
//! IQ:    NCO shift → multi-stage decimation → front end (FM discriminator | USB) ┐
//! Audio: ───────────────────────────────────────────────────────────────────────┴→ demod
//! demod → raw bits ┬→ IL2P                                         (AX.25 family)
//!                  └→ [G3RUH descramble] → NRZI → data bits ┬→ HDLC
//!                                                           └→ FX.25
//!        raw bits  ──→ SX127x packet engine                        (sx127x)
//! ```
//! Frames from the parallel decoders are de-duplicated (a clean FX.25 frame is also valid HDLC).

use std::collections::VecDeque;

use dsp::design::{lowpass, Window};
use dsp::fir::Fir;
use dsp::fm::FmDiscriminator;
use dsp::nco::Nco;
use dsp::resample::MultiStageDecimator;
use dsp::C32;
use framing::ccsds::{Ax100Deframer, Ax100Mode};
use framing::conv::{ConcatDeframer, ConcatParams, ConvCode};
use framing::fx25::Fx25Receiver;
use framing::hdlc::HdlcDeframer;
use framing::il2p::Il2pReceiver;
use framing::scrambler::{G3ruhDescrambler, NrziDecoder};
use framing::sx127x::{CrcType, LengthMode, Sx127xDeframer, Sx127xFormat};
use framing::Frame;
use modem::afsk::{AfskDemod, AfskParams, AfskTuning};
use modem::fsk::{FskDemod, FskParams, FskTuning};
use modem::lora::{LoraDemod, LoraFrame, LoraParams};
use modem::psk::{PskDemod, PskParams};
use modem::{AudioDemodulator, SoftBit};

use config::{ChannelConfig, Mode, Sx127xLength};

/// How the channel turns complex baseband into the demodulator's real input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FrontEndKind {
    /// Complex baseband straight to the demodulator (RF-PSK).
    Complex,
    /// FM discriminator scaled so `deviation` Hz → ±1.
    Fm { deviation: f64 },
    /// Upper sideband, 300–3000 Hz audio.
    Usb,
}

/// Channel plan: minimum channel rate, one-sided passband, front end.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub min_rate: f64,
    pub passband: f64,
    pub front: FrontEndKind,
}

fn g3ruh_dev(baud: f64) -> f64 {
    // Typical ±3 kHz at 9600, scaled with the rate.
    (3000.0 * baud / 9600.0).max(2000.0)
}

pub fn channel_plan(cfg: &ChannelConfig) -> Plan {
    let fsk = |baud: f64, dev: f64, tol: f64| {
        let passband = dev + 0.75 * baud + tol;
        Plan {
            min_rate: (5.0 * baud).max(2.4 * passband),
            passband,
            front: FrontEndKind::Fm {
                deviation: dev + tol,
            },
        }
    };
    match cfg.mode {
        Mode::Afsk1200 | Mode::V23 => Plan {
            min_rate: 22_000.0,
            passband: 7_000.0,
            front: FrontEndKind::Fm { deviation: 5_000.0 },
        },
        Mode::Qpsk2400 => Plan {
            min_rate: 22_000.0,
            passband: 7_000.0,
            front: FrontEndKind::Fm { deviation: 5_000.0 },
        },
        Mode::Bpsk | Mode::Qpsk => {
            let p = cfg.psk_or_default();
            let sym = psk_symbol_rate(cfg);
            let passband = (1.0 + p.rrc_beta) / 2.0 * sym + p.freq_tolerance;
            Plan {
                min_rate: (8.0 * sym).max(2.4 * passband),
                passband,
                front: FrontEndKind::Complex,
            }
        }
        Mode::Afsk300 => Plan {
            min_rate: 8_000.0,
            passband: 3_000.0,
            front: FrontEndKind::Usb,
        },
        Mode::G3ruh4800 => fsk(4800.0, g3ruh_dev(4800.0), 1500.0),
        Mode::G3ruh9600 => fsk(9600.0, g3ruh_dev(9600.0), 1500.0),
        Mode::G3ruh19200 => fsk(19200.0, g3ruh_dev(19200.0), 1500.0),
        Mode::Gmsk => {
            let g = cfg.gmsk_or_default();
            fsk(
                g.baud,
                g.deviation.unwrap_or(g.baud / 4.0),
                g.freq_tolerance,
            )
        }
        Mode::Lora => {
            // The receiver tolerates carrier offsets up to BW/4.
            let bw = cfg.lora_or_default().bandwidth;
            Plan {
                min_rate: 4.0 * bw,
                passband: 0.75 * bw,
                front: FrontEndKind::Complex,
            }
        }
        Mode::Sx127x => {
            let s = cfg.sx127x_or_default();
            let passband = s.deviation + 0.75 * s.bitrate + s.freq_tolerance;
            Plan {
                min_rate: (8.0 * s.bitrate).max(2.4 * passband),
                passband,
                front: FrontEndKind::Fm {
                    deviation: s.deviation + s.freq_tolerance,
                },
            }
        }
    }
}

/// Symbol rate of the RF-PSK modes (QPSK carries 2 bits per symbol).
pub fn psk_symbol_rate(cfg: &ChannelConfig) -> f64 {
    let p = cfg.psk_or_default();
    if cfg.mode == Mode::Qpsk {
        p.baud / 2.0
    } else {
        p.baud
    }
}

pub fn psk_params(cfg: &ChannelConfig) -> PskParams {
    match cfg.mode {
        Mode::Qpsk2400 => PskParams::V26B,
        Mode::Qpsk => PskParams {
            symbol_rate: psk_symbol_rate(cfg),
            rrc_beta: cfg.psk_or_default().rrc_beta,
            ..PskParams::V26B
        },
        _ => {
            let p = cfg.psk_or_default();
            PskParams {
                differential: p.differential,
                rrc_beta: p.rrc_beta,
                ..PskParams::bpsk(p.baud)
            }
        }
    }
}

/// Audio carrier of a PSK signal when the input is real audio.
pub fn psk_audio_carrier(cfg: &ChannelConfig) -> f64 {
    match cfg.mode {
        Mode::Qpsk2400 => 1800.0,
        _ => cfg.psk_or_default().audio_carrier,
    }
}

/// LoRa modem parameters of a channel.
pub fn lora_params(cfg: &ChannelConfig) -> LoraParams {
    let l = cfg.lora_or_default();
    LoraParams {
        sf: l.sf.clamp(6, 12),
        bw: l.bandwidth,
        cr: l.coding_rate.clamp(5, 8) - 4,
        crc: l.crc,
        implicit: l.implicit_header || l.sf <= 6,
        implicit_len: l.length.max(1) as usize,
        ldro: l.ldro_on(),
        sync_word: l.sync_byte().unwrap_or(0x12),
        preamble: l.preamble.max(5),
        invert_iq: l.invert_iq,
    }
}

/// The demodulator: real-input (FM-audio family), the PSK chain, or LoRa.
enum Demod {
    Audio(Box<dyn AudioDemodulator>),
    Psk {
        psk: Box<PskDemod>,
        /// Real audio → complex baseband: carrier NCO + low-pass (audio inputs only).
        down: Nco,
        lpf: Fir<C32>,
        cbuf: Vec<C32>,
    },
    /// Complex baseband only; produces whole packets (no bit stream).
    Lora {
        lora: Box<LoraDemod>,
        rate: f64,
        frames: Vec<LoraFrame>,
    },
}

impl Demod {
    fn sample_rate(&self) -> f64 {
        match self {
            Demod::Audio(d) => d.sample_rate(),
            Demod::Psk { psk, .. } => psk.sample_rate(),
            Demod::Lora { rate, .. } => *rate,
        }
    }
    fn dcd(&self) -> bool {
        match self {
            Demod::Audio(d) => d.dcd(),
            Demod::Psk { psk, .. } => psk.dcd(),
            Demod::Lora { lora, .. } => lora.busy(),
        }
    }
    fn set_scope(&mut self, on: bool) {
        match self {
            Demod::Audio(d) => d.set_scope(on),
            Demod::Psk { psk, .. } => psk.set_scope(on),
            Demod::Lora { .. } => {}
        }
    }
    fn drain_scope(&mut self, out: &mut Vec<[f32; 2]>) {
        match self {
            Demod::Audio(d) => d.drain_scope(out),
            Demod::Psk { psk, .. } => psk.drain_scope(out),
            Demod::Lora { .. } => {}
        }
    }
    /// Real input (audio / discriminator output).
    fn process(&mut self, audio: &[f32], out: &mut Vec<SoftBit>) {
        match self {
            Demod::Audio(d) => d.process(audio, out),
            Demod::Psk {
                psk,
                down,
                lpf,
                cbuf,
            } => {
                cbuf.clear();
                cbuf.extend(audio.iter().map(|&a| lpf.filter(down.next_sample() * a)));
                psk.process(cbuf, out);
            }
            // LoRa needs complex baseband.
            Demod::Lora { .. } => {}
        }
    }
    /// Complex baseband input (RF-PSK).
    fn process_complex(&mut self, bb: &[C32], out: &mut Vec<SoftBit>) {
        if let Demod::Psk { psk, .. } = self {
            psk.process(bb, out);
        }
    }
}

/// One-sided channel bandwidth in Hz (for spectrum markers).
pub fn channel_halfwidth(cfg: &ChannelConfig) -> f64 {
    let p = channel_plan(cfg);
    match p.front {
        FrontEndKind::Usb => p.passband / 2.0,
        FrontEndKind::Complex => p.passband,
        _ => p.passband,
    }
}

fn sx127x_format(cfg: &ChannelConfig) -> Sx127xFormat {
    let s = cfg.sx127x_or_default();
    Sx127xFormat {
        sync: s.sync_bytes().unwrap_or_else(|_| vec![0x01; 4]),
        sync_errors: s.sync_errors,
        length: match s.length {
            Sx127xLength::Fixed(n) => LengthMode::Fixed(n as usize),
            Sx127xLength::Variable(_) => LengthMode::Variable,
        },
        address: s.address,
        crc: match s.crc.to_ascii_lowercase().as_str() {
            "ibm" => CrcType::Ibm,
            "none" => CrcType::None,
            _ => CrcType::Ccitt,
        },
        whitening: s.whitening,
        preamble_bits: s.preamble_detect,
    }
}

/// Receive-side counters.
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeStats {
    pub hdlc: u64,
    pub fx25: u64,
    pub il2p: u64,
    pub raw: u64,
    /// Candidate frames that failed CRC / FEC.
    pub bad: u64,
    /// Bytes / symbols repaired by FEC.
    pub corrected: u64,
    pub duplicates: u64,
}

enum Bits {
    Ax25 {
        descrambler: Option<G3ruhDescrambler>,
        nrzi: NrziDecoder,
        /// Input bits are already differential (DBPSK detector output = XOR of consecutive
        /// line bits): after descrambling, complement instead of NRZI-decoding.
        differential: bool,
        /// Re-integrated absolute bits for IL2P when the detector is differential.
        integ: u8,
        abs_bits: Vec<u8>,
        hdlc: HdlcDeframer,
        fx25: Fx25Receiver,
        il2p: Il2pReceiver,
        data: Vec<u8>,
    },
    Sx127x(Sx127xDeframer),
    Ax100 {
        descrambler: Option<G3ruhDescrambler>,
        deframer: Ax100Deframer,
        data: Vec<u8>,
    },
    /// Works on soft symbols (Viterbi).
    Concat(Box<ConcatDeframer>),
    /// The demodulator delivers whole frames (LoRa).
    None,
}

fn concat_params(cfg: &ChannelConfig) -> ConcatParams {
    let c = cfg.ccsds.clone().unwrap_or_default();
    ConcatParams {
        code: if c.convolutional.to_ascii_lowercase().contains("nasa") {
            ConvCode::NasaDsn
        } else {
            ConvCode::Ccsds
        },
        frame_size: c.frame_size.clamp(1, 223),
        dual_basis: !c.rs_basis.eq_ignore_ascii_case("conventional"),
        differential: c.differential,
        scrambler: c.scrambler,
        rs: c.rs,
        interleave: c.interleave.clamp(1, 8),
    }
}

struct IqFrontEnd {
    in_rate: f64,
    nco: Nco,
    decim: MultiStageDecimator<C32>,
    kind: FrontEnd,
    shifted: Vec<C32>,
    baseband: Vec<C32>,
}

enum FrontEnd {
    Complex,
    Fm(FmDiscriminator, f64),
    /// USB: shift the 300–3000 Hz band to DC, low-pass, shift back, take the real part.
    Usb {
        down: Nco,
        lpf: Fir<C32>,
        up: Nco,
    },
}

pub struct ChannelRx {
    front: Option<IqFrontEnd>,
    demod: Demod,
    bits: Bits,
    audio: Vec<f32>,
    soft: Vec<SoftBit>,
    hard: Vec<u8>,
    raw_frames: Vec<Frame>,
    /// Which decoder produced each entry of `raw_frames` (0 HDLC, 1 FX.25, 2 IL2P, 3 raw).
    raw_src: Vec<u8>,
    level_db: f32,
    /// Mean discriminator output while DCD is set (FM channels) → carrier offset.
    freq_offset: f64,
    audio_tap: Option<rtrb::Producer<f32>>,
    /// Samples processed at the demodulator rate (for de-duplication timing).
    clock: u64,
    recent: VecDeque<(u64, u64, u8)>,
    stats: DecodeStats,
}

fn db(power: f32) -> f32 {
    10.0 * power.max(1e-20).log10()
}

fn hash(data: &[u8]) -> u64 {
    // FNV-1a.
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

impl ChannelRx {
    /// Audio-input channel (WAV/FLAC, or an external receiver's audio / discriminator output).
    pub fn for_audio(cfg: &ChannelConfig, sample_rate: f64) -> Self {
        Self::build(None, cfg, sample_rate)
    }

    /// IQ-input channel at `offset_hz` from the stream centre.
    pub fn for_iq(cfg: &ChannelConfig, sample_rate: f64, offset_hz: f64) -> Self {
        let plan = channel_plan(cfg);
        let decim = MultiStageDecimator::design(sample_rate, plan.min_rate, plan.passband, 60.0);
        let rate = decim.out_rate();
        let kind = match plan.front {
            FrontEndKind::Fm { deviation } => {
                FrontEnd::Fm(FmDiscriminator::new(deviation / rate), deviation)
            }
            FrontEndKind::Complex => FrontEnd::Complex,
            FrontEndKind::Usb => {
                let center = 1650.0;
                let n = ((rate / 300.0) as usize * 4) | 1;
                FrontEnd::Usb {
                    down: Nco::new(-center / rate),
                    lpf: Fir::new(&lowpass(n, 1400.0 / rate, Window::Blackman)),
                    up: Nco::new(center / rate),
                }
            }
        };
        let front = IqFrontEnd {
            in_rate: sample_rate,
            nco: Nco::new(-offset_hz / sample_rate),
            decim,
            kind,
            shifted: Vec::new(),
            baseband: Vec::new(),
        };
        Self::build(Some(front), cfg, rate)
    }

    fn build(front: Option<IqFrontEnd>, cfg: &ChannelConfig, rate: f64) -> Self {
        let afsk = |mark: f64, space: f64, baud: f64| -> Demod {
            let p = AfskParams {
                mark_hz: mark,
                space_hz: space,
                baud,
            };
            // Narrow shifts (shift/baud ≈ 0.67: HF 300, V.23) want a wider prefilter.
            // Tuned on gen_packets references; Bell 202 keeps the WA8LMF-tuned default.
            let t = if (space - mark).abs() / baud < 0.8 {
                AfskTuning {
                    prefilter_baud: 0.3,
                    ..AfskTuning::default()
                }
            } else {
                AfskTuning::default()
            };
            Demod::Audio(Box::new(AfskDemod::with_tuning(rate, p, t)))
        };
        let fsk = |baud: f64, dev: f64, invert: bool| -> Demod {
            let p = FskParams {
                bitrate: baud,
                deviation: dev,
                invert,
            };
            let t = match cfg.mode {
                Mode::Sx127x => FskTuning::burst(),
                Mode::Gmsk => FskTuning::satellite(),
                _ => FskTuning::g3ruh(),
            };
            Demod::Audio(Box::new(FskDemod::with_tuning(rate, p, t)))
        };
        let diff_bpsk = cfg.mode == Mode::Bpsk && cfg.psk_or_default().differential;
        let ax25 = |scrambled: bool| Bits::Ax25 {
            descrambler: scrambled.then(G3ruhDescrambler::default),
            nrzi: NrziDecoder::default(),
            differential: diff_bpsk,
            integ: 0,
            abs_bits: Vec::new(),
            hdlc: HdlcDeframer::new(),
            fx25: Fx25Receiver::new(),
            il2p: Il2pReceiver::new(),
            data: Vec::new(),
        };
        let psk_chain = |cfg: &ChannelConfig| {
            let carrier = psk_audio_carrier(cfg);
            let n = ((rate / carrier) as usize * 6) | 1;
            let mut psk = PskDemod::new(rate, psk_params(cfg));
            if matches!(cfg.mode, Mode::Bpsk | Mode::Qpsk) {
                psk.set_max_offset(cfg.psk_or_default().freq_tolerance.max(50.0));
                psk.set_acquisition(true);
            }
            Demod::Psk {
                psk: Box::new(psk),
                down: Nco::new(-carrier / rate),
                lpf: Fir::new(&lowpass(
                    n,
                    (0.9 * carrier / rate).min(0.45),
                    Window::Hamming,
                )),
                cbuf: Vec::new(),
            }
        };
        let ax100 = |mode: Ax100Mode| Bits::Ax100 {
            descrambler: (mode == Ax100Mode::Rs).then(G3ruhDescrambler::default),
            deframer: Ax100Deframer::new(mode),
            data: Vec::new(),
        };
        let (demod, bits): (Demod, Bits) = match cfg.mode {
            Mode::Qpsk2400 => (psk_chain(cfg), ax25(false)),
            Mode::Bpsk | Mode::Qpsk => (psk_chain(cfg), ax25(cfg.psk_or_default().scrambler)),
            Mode::Afsk1200 => (afsk(1200.0, 2200.0, 1200.0), ax25(false)),
            Mode::V23 => (afsk(1300.0, 2100.0, 1200.0), ax25(false)),
            Mode::Afsk300 => (afsk(1600.0, 1800.0, 300.0), ax25(false)),
            Mode::G3ruh4800 => (fsk(4800.0, g3ruh_dev(4800.0), false), ax25(true)),
            Mode::G3ruh9600 => (fsk(9600.0, g3ruh_dev(9600.0), false), ax25(true)),
            Mode::G3ruh19200 => (fsk(19200.0, g3ruh_dev(19200.0), false), ax25(true)),
            Mode::Gmsk => {
                let g = cfg.gmsk_or_default();
                (
                    fsk(g.baud, g.deviation.unwrap_or(g.baud / 4.0), g.invert),
                    ax25(g.scrambler),
                )
            }
            Mode::Sx127x => {
                let s = cfg.sx127x_or_default();
                (
                    fsk(s.bitrate, s.deviation, s.invert),
                    Bits::Sx127x(Sx127xDeframer::new(sx127x_format(cfg))),
                )
            }
            Mode::Lora => (
                Demod::Lora {
                    lora: Box::new(LoraDemod::new(lora_params(cfg), rate)),
                    rate,
                    frames: Vec::new(),
                },
                Bits::None,
            ),
        };
        let bits = match (cfg.framing, cfg.mode) {
            (_, Mode::Sx127x | Mode::Lora) => bits,
            (config::RxFraming::Ax25, _) => bits,
            (config::RxFraming::Ax100Rs, _) => ax100(Ax100Mode::Rs),
            (config::RxFraming::Ax100Asm, _) => ax100(Ax100Mode::AsmGolay),
            (config::RxFraming::CcsdsConcat, _) => {
                Bits::Concat(Box::new(ConcatDeframer::new(concat_params(cfg))))
            }
        };
        Self {
            front,
            demod,
            bits,
            audio: Vec::new(),
            soft: Vec::new(),
            hard: Vec::new(),
            raw_frames: Vec::new(),
            raw_src: Vec::new(),
            level_db: -120.0,
            freq_offset: 0.0,
            audio_tap: None,
            clock: 0,
            recent: VecDeque::new(),
            stats: DecodeStats::default(),
        }
    }

    /// Rate the demodulator runs at.
    pub fn audio_rate(&self) -> f64 {
        self.demod.sample_rate()
    }

    pub fn stats(&self) -> DecodeStats {
        self.stats
    }

    pub fn bad_fcs(&self) -> u64 {
        self.stats.bad
    }

    pub fn level_db(&self) -> f32 {
        self.level_db
    }

    pub fn dcd(&self) -> bool {
        self.demod.dcd()
    }

    /// Estimated carrier offset in Hz (FM channels; measured while DCD is set).
    pub fn freq_offset(&self) -> f64 {
        self.freq_offset
    }

    /// Absolute RF frequency of the channel (LoRa predicts the transmitter's clock drift from
    /// its carrier offset).
    pub fn set_rf_freq(&mut self, hz: f64) {
        if let Demod::Lora { lora, .. } = &mut self.demod {
            lora.set_rf_freq(hz);
        }
    }

    /// Retune within the stream (IQ channels only). Takes effect immediately, phase-continuous.
    pub fn set_offset(&mut self, offset_hz: f64) {
        if let Some(fe) = &mut self.front {
            fe.nco.set_freq(-offset_hz / fe.in_rate);
        }
    }

    /// AFC retune: move the channel to `offset_hz` and hand the difference over to a PSK
    /// demodulator's carrier tracker, so the correction isn't applied twice.
    pub fn afc_retune(&mut self, offset_hz: f64) {
        let delta = offset_hz - self.offset();
        self.set_offset(offset_hz);
        if let Demod::Psk { psk, .. } = &mut self.demod {
            psk.shift_freq(-delta);
            self.freq_offset = psk.freq_offset();
        }
    }

    pub fn offset(&self) -> f64 {
        self.front
            .as_ref()
            .map(|fe| -fe.nco.freq() * fe.in_rate)
            .unwrap_or(0.0)
    }

    pub fn set_scope(&mut self, on: bool) {
        self.demod.set_scope(on);
    }

    pub fn drain_scope(&mut self, out: &mut Vec<[f32; 2]>) {
        self.demod.drain_scope(out);
    }

    pub fn set_audio_tap(&mut self, tap: Option<rtrb::Producer<f32>>) {
        self.audio_tap = tap;
    }

    pub fn process_iq(&mut self, input: &[C32], out: &mut Vec<Frame>) {
        let Some(fe) = &mut self.front else {
            return;
        };
        fe.shifted.clear();
        fe.shifted.extend_from_slice(input);
        fe.nco.mix(&mut fe.shifted);
        fe.baseband.clear();
        fe.decim.process(&fe.shifted, &mut fe.baseband);
        if !fe.baseband.is_empty() {
            let p =
                fe.baseband.iter().map(|x| x.norm_sqr()).sum::<f32>() / fe.baseband.len() as f32;
            self.level_db += 0.3 * (db(p) - self.level_db);
        }
        self.audio.clear();
        match &mut fe.kind {
            FrontEnd::Complex if matches!(self.demod, Demod::Lora { .. }) => {
                let bb = std::mem::take(&mut fe.baseband);
                self.clock += bb.len() as u64;
                self.raw_frames.clear();
                self.raw_src.clear();
                if let Demod::Lora { lora, frames, .. } = &mut self.demod {
                    frames.clear();
                    lora.process(&bb, frames);
                    self.freq_offset = lora.freq_offset();
                    for f in frames.drain(..) {
                        tracing::debug!(
                            len = f.payload.len(),
                            crc = ?f.crc_ok,
                            cr = f.cr,
                            snr_db = format!("{:.1}", f.snr_db),
                            cfo_hz = format!("{:.0}", f.cfo_hz),
                            corrected = f.corrected,
                            "lora packet"
                        );
                        self.stats.corrected += f.corrected as u64;
                        if f.crc_ok == Some(false) {
                            self.stats.bad += 1;
                            continue;
                        }
                        self.stats.raw += 1;
                        self.raw_frames.push(Frame {
                            data: f.payload,
                            end_bit: f.end_sample,
                        });
                        self.raw_src.push(3);
                    }
                }
                if let Some(f) = self.front.as_mut() {
                    f.baseband = bb;
                }
                self.dedupe(out);
                return;
            }
            FrontEnd::Complex => {
                let bb = std::mem::take(&mut fe.baseband);
                self.clock += bb.len() as u64;
                self.soft.clear();
                self.demod.process_complex(&bb, &mut self.soft);
                if let Some(f) = self.front.as_mut() {
                    f.baseband = bb;
                }
                if let Demod::Psk { psk, .. } = &self.demod {
                    self.freq_offset = psk.freq_offset();
                }
                self.decode_soft(out);
                return;
            }
            FrontEnd::Fm(disc, dev) => {
                disc.process(&fe.baseband, &mut self.audio);
                if self.demod.dcd() && !self.audio.is_empty() {
                    let mean = self.audio.iter().sum::<f32>() as f64 / self.audio.len() as f64;
                    self.freq_offset += 0.2 * (mean * *dev - self.freq_offset);
                }
            }
            FrontEnd::Usb { down, lpf, up } => {
                for &x in &fe.baseband {
                    let y = up.next_sample() * lpf.filter(x * down.next_sample());
                    self.audio.push(y.re);
                }
            }
        }
        let audio = std::mem::take(&mut self.audio);
        self.demod_audio(&audio, out);
        self.audio = audio;
    }

    pub fn process_audio(&mut self, input: &[f32], out: &mut Vec<Frame>) {
        if !input.is_empty() {
            let p = input.iter().map(|x| x * x).sum::<f32>() / input.len() as f32;
            self.level_db += 0.3 * (db(p) - self.level_db);
        }
        self.demod_audio(input, out);
    }

    fn demod_audio(&mut self, audio: &[f32], out: &mut Vec<Frame>) {
        if let Some(tap) = &mut self.audio_tap {
            let n = audio.len().min(tap.slots());
            if let Ok(mut chunk) = tap.write_chunk_uninit(n) {
                let (a, b) = chunk.as_mut_slices();
                for (slot, &x) in a.iter_mut().chain(b.iter_mut()).zip(audio) {
                    slot.write(x);
                }
                // SAFETY: all n slots written above.
                unsafe { chunk.commit_all() };
            }
        }
        self.clock += audio.len() as u64;
        self.soft.clear();
        self.demod.process(audio, &mut self.soft);
        if let Demod::Psk { psk, .. } = &self.demod {
            self.freq_offset = psk.freq_offset();
        }
        self.decode_soft(out);
    }

    /// Soft bits → hard bits → framing decoders → de-duplicated frames.
    fn decode_soft(&mut self, out: &mut Vec<Frame>) {
        self.hard.clear();
        self.hard.extend(self.soft.iter().map(|&b| modem::hard(b)));

        self.raw_frames.clear();
        self.raw_src.clear();
        match &mut self.bits {
            Bits::Concat(d) => {
                let (g0, f0, c0) = (d.good, d.failed, d.corrected);
                d.push(&self.soft, &mut self.raw_frames);
                self.raw_src.resize(self.raw_frames.len(), 3);
                self.stats.raw += d.good - g0;
                self.stats.bad += d.failed - f0;
                self.stats.corrected += d.corrected - c0;
            }
            Bits::Ax100 {
                descrambler,
                deframer,
                data,
            } => {
                let (f0, g0, c0) = (deframer.failed, deframer.good, deframer.corrected);
                data.clear();
                for &b in &self.hard {
                    data.push(match descrambler {
                        Some(d) => d.bit(b),
                        None => b,
                    });
                }
                deframer.push(data, &mut self.raw_frames);
                self.raw_src.resize(self.raw_frames.len(), 3);
                self.stats.raw += deframer.good - g0;
                self.stats.bad += deframer.failed - f0;
                self.stats.corrected += deframer.corrected - c0;
            }
            Bits::None => {}
            Bits::Sx127x(d) => {
                let before = d.bad_crc;
                d.push(&self.hard, &mut self.raw_frames);
                self.raw_src.resize(self.raw_frames.len(), 3);
                self.stats.bad += d.bad_crc - before;
                self.stats.raw += self.raw_frames.len() as u64;
            }
            Bits::Ax25 {
                descrambler,
                nrzi,
                differential,
                integ,
                abs_bits,
                hdlc,
                fx25,
                il2p,
                data,
            } => {
                let (bad0, fxf0, ilf0) = (hdlc.bad_fcs, fx25.failed, il2p.failed);
                let (fxc0, ilc0) = (fx25.corrected_bytes, il2p.corrected_symbols);
                // IL2P sees raw bits.
                let n0 = self.raw_frames.len();
                if *differential {
                    // IL2P needs absolute bits: integrate the phase flips (polarity is
                    // resolved by IL2P's inverted-sync detection).
                    abs_bits.clear();
                    for &b in &self.hard {
                        *integ ^= b;
                        abs_bits.push(*integ);
                    }
                    il2p.push(abs_bits, &mut self.raw_frames);
                } else {
                    il2p.push(&self.hard, &mut self.raw_frames);
                }
                self.raw_src.resize(self.raw_frames.len(), 2);
                self.stats.il2p += (self.raw_frames.len() - n0) as u64;
                // HDLC + FX.25 see descrambled, NRZI-decoded bits.
                data.clear();
                for &b in &self.hard {
                    let b = match descrambler {
                        Some(d) => d.bit(b),
                        None => b,
                    };
                    data.push(if *differential { 1 - b } else { nrzi.bit(b) });
                }
                let n1 = self.raw_frames.len();
                fx25.push(data, &mut self.raw_frames);
                self.raw_src.resize(self.raw_frames.len(), 1);
                self.stats.fx25 += (self.raw_frames.len() - n1) as u64;
                let n2 = self.raw_frames.len();
                for &b in data.iter() {
                    if let Some(f) = hdlc.push_data_bit(b) {
                        self.raw_frames.push(f);
                    }
                }
                self.raw_src.resize(self.raw_frames.len(), 0);
                self.stats.hdlc += (self.raw_frames.len() - n2) as u64;
                self.stats.bad +=
                    (hdlc.bad_fcs - bad0) + (fx25.failed - fxf0) + (il2p.failed - ilf0);
                self.stats.corrected +=
                    (fx25.corrected_bytes - fxc0) + (il2p.corrected_symbols - ilc0);
            }
        }

        self.dedupe(out);
    }

    /// De-duplicate `raw_frames` across decoders into `out`: a clean FX.25 block also decodes
    /// as plain HDLC (up to a block later). Identical frames from the *same* decoder are
    /// genuine repeats and kept.
    fn dedupe(&mut self, out: &mut Vec<Frame>) {
        let window = 2 * self.demod.sample_rate() as u64;
        while self
            .recent
            .front()
            .is_some_and(|&(_, t, _)| self.clock.saturating_sub(t) > window)
        {
            self.recent.pop_front();
        }
        for (f, src) in self.raw_frames.drain(..).zip(self.raw_src.drain(..)) {
            let h = hash(&f.data);
            if self.recent.iter().any(|&(rh, _, rs)| rh == h && rs != src) {
                self.stats.duplicates += 1;
                // Keep it once: later repeats from either decoder still count.
                self.recent.retain(|&(rh, _, _)| rh != h);
                continue;
            }
            self.recent.push_back((h, self.clock, src));
            out.push(f);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use framing::ax25::build_ui;
    use framing::hdlc::HdlcEncoder;
    use modem::afsk::AfskMod;
    use modem::AudioModulator;

    /// AFSK audio FM-modulated at `offset` in a 240 kS/s IQ stream.
    pub(crate) fn fm_afsk_iq(offset: f64, n: usize) -> Vec<C32> {
        let fs = 240_000.0;
        let audio_rate = 48_000.0;
        let mut bits = Vec::new();
        let mut enc = HdlcEncoder::new();
        for i in 0..n {
            enc.encode(
                &build_ui("N0CALL", "APRS", &[], format!(">test {i}").as_bytes()),
                30,
                2,
                &mut bits,
            );
        }
        let mut audio = Vec::new();
        AfskMod::new(audio_rate, AfskParams::BELL202).modulate(&bits, &mut audio);
        // Upsample 5x by sample-and-hold (fine for an FM test) and FM-modulate ±3 kHz.
        let dev = 3_000.0 / 0.5; // AfskMod amplitude 0.5
        let mut phase = 0.0f64;
        let mut iq = Vec::with_capacity(audio.len() * 5);
        for &a in &audio {
            for _ in 0..5 {
                let f = offset + dev * a as f64;
                phase += std::f64::consts::TAU * f / fs;
                iq.push(C32::new(phase.cos() as f32, phase.sin() as f32));
            }
        }
        iq
    }

    fn decode(ch: &mut ChannelRx, iq: &[C32]) -> usize {
        let mut frames = Vec::new();
        for chunk in iq.chunks(10_000) {
            ch.process_iq(chunk, &mut frames);
        }
        frames.len()
    }

    #[test]
    fn iq_fm_afsk_offset_channel() {
        let iq = fm_afsk_iq(25_000.0, 5);
        let mut ch = ChannelRx::for_iq(&ChannelConfig::new(Mode::Afsk1200), 240_000.0, 25_000.0);
        assert!(ch.audio_rate() >= 22_000.0);
        assert_eq!(decode(&mut ch, &iq), 5);
        assert!(ch.level_db() > -10.0, "level {}", ch.level_db());
    }

    #[test]
    fn retune_moves_channel() {
        let iq = fm_afsk_iq(-40_000.0, 3);
        let mut ch = ChannelRx::for_iq(&ChannelConfig::new(Mode::Afsk1200), 240_000.0, 25_000.0);
        assert_eq!(decode(&mut ch, &iq), 0, "wrong frequency must not decode");
        ch.set_offset(-40_000.0);
        assert!((ch.offset() + 40_000.0).abs() < 1e-6);
        assert_eq!(decode(&mut ch, &iq), 3);
    }

    #[test]
    fn carrier_offset_is_measured() {
        // Channel tuned 1.5 kHz off the signal.
        let iq = fm_afsk_iq(26_500.0, 5);
        let mut ch = ChannelRx::for_iq(&ChannelConfig::new(Mode::Afsk1200), 240_000.0, 25_000.0);
        assert_eq!(decode(&mut ch, &iq), 5);
        assert!(
            (ch.freq_offset() - 1_500.0).abs() < 300.0,
            "offset {}",
            ch.freq_offset()
        );
    }

    #[test]
    fn usb_afsk300_iq() {
        // Single-sideband AFSK = analytic tones (e^{jφ}) above the dial frequency.
        let fs = 48_000.0;
        let dial = 6_000.0; // channel (dial) offset in the IQ stream
        let mut bits = Vec::new();
        let mut enc = HdlcEncoder::new();
        for i in 0..4 {
            enc.encode(
                &build_ui("N0CALL", "APRS", &[], format!(">HF {i}").as_bytes()),
                20,
                2,
                &mut bits,
            );
        }
        bits.extend([1u8; 150]); // trailing idle so filters flush
        let sps = fs / 300.0;
        let mut phase = 0.0f64;
        let mut iq = Vec::new();
        let mut clock = 0.0;
        for &b in &bits {
            let tone = if b == 1 { 1600.0 } else { 1800.0 };
            clock += sps;
            while clock >= 1.0 {
                phase += std::f64::consts::TAU * (dial + tone) / fs;
                iq.push(C32::new(phase.cos() as f32, phase.sin() as f32));
                clock -= 1.0;
            }
        }
        let mut ch = ChannelRx::for_iq(&ChannelConfig::new(Mode::Afsk300), fs, dial);
        assert_eq!(decode(&mut ch, &iq), 4);
        // Lower sideband (mirror image) must NOT decode in USB.
        let mirrored: Vec<C32> = iq.iter().map(|x| x.conj()).collect();
        let mut ch = ChannelRx::for_iq(&ChannelConfig::new(Mode::Afsk300), fs, -dial);
        assert_eq!(decode(&mut ch, &mirrored), 0);
    }

    #[test]
    fn gmsk_9600_scrambled_iq() {
        use framing::scrambler::G3ruhScrambler;
        use modem::fsk::{FskMod, FskParams};
        let fs = 240_000.0;
        let baud = 9600.0;
        let mut line = Vec::new();
        let mut enc = HdlcEncoder::new();
        for i in 0..6 {
            enc.encode(
                &build_ui("SAT1", "CQ", &[], format!("GMSK telemetry {i}").as_bytes()),
                40,
                4,
                &mut line,
            );
        }
        let mut scr = G3ruhScrambler::default();
        let bits: Vec<u8> = line.iter().map(|&b| scr.bit(b)).collect();
        let mut freq = Vec::new();
        FskMod::new(
            fs,
            FskParams {
                bitrate: baud,
                deviation: baud / 4.0,
                invert: false,
            },
            Some(0.5),
        )
        .modulate(&bits, &mut freq);
        let offset = 30_000.0 + 3_000.0; // channel + residual Doppler
        let mut phase = 0.0f64;
        let mut seed = 9u32;
        // 50 ms of noise only before the burst (no squelch on an SDR).
        let freq: Vec<f32> = std::iter::repeat_n(f32::NAN, 12_000).chain(freq).collect();
        let iq: Vec<C32> = freq
            .iter()
            .map(|&f| {
                if f.is_nan() {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let a = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let b = (seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5;
                    return C32::new(a * 0.3, b * 0.3);
                }
                phase += std::f64::consts::TAU * (f as f64 + offset) / fs;
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let n = ((seed >> 9) as f32 / (1u32 << 23) as f32 - 0.5) * 0.3;
                C32::new(phase.cos() as f32 + n, phase.sin() as f32 - n)
            })
            .collect();
        let mut cfg = ChannelConfig::new(Mode::Gmsk);
        cfg.gmsk = Some(config::GmskConfig {
            baud,
            ..Default::default()
        });
        let mut ch = ChannelRx::for_iq(&cfg, fs, 30_000.0);
        let mut frames = Vec::new();
        for chunk in iq.chunks(10_000) {
            ch.process_iq(chunk, &mut frames);
        }
        let got: Vec<String> = frames
            .iter()
            .map(|f| String::from_utf8_lossy(&f.data[16..]).to_string())
            .collect();
        assert_eq!(got.len(), 6, "{got:?}");
        assert!(
            (ch.freq_offset() - 3_000.0).abs() < 500.0,
            "offset {}",
            ch.freq_offset()
        );
    }

    #[test]
    fn audio_tap_receives_audio() {
        let (prod, mut cons) = rtrb::RingBuffer::new(1 << 20);
        let iq = fm_afsk_iq(0.0, 1);
        let mut ch = ChannelRx::for_iq(&ChannelConfig::new(Mode::Afsk1200), 240_000.0, 0.0);
        ch.set_audio_tap(Some(prod));
        decode(&mut ch, &iq);
        let expected = iq.len() as f64 / 240_000.0 * ch.audio_rate();
        assert!((cons.slots() as f64 - expected).abs() < 100.0);
        assert!(cons.pop().is_ok());
    }
}
