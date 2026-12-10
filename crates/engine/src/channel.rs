//! Per-channel receive chain.
//!
//! IQ input:    NCO shift → multi-stage decimation → FM discriminator → demod → deframer
//! Audio input: demod → deframer
//!
//! Deframer per mode: HDLC/AX.25 (AFSK) or the SX127x packet engine.

use dsp::fm::FmDiscriminator;
use dsp::nco::Nco;
use dsp::resample::MultiStageDecimator;
use dsp::C32;
use framing::hdlc::HdlcDeframer;
use framing::sx127x::{CrcType, LengthMode, Sx127xDeframer, Sx127xFormat};
use framing::Frame;
use modem::afsk::{AfskDemod, AfskParams};
use modem::fsk::{FskDemod, FskParams};
use modem::{AudioDemodulator, SoftBit};

use config::{ChannelConfig, Mode, Sx127xLength};

/// Channel plan: (minimum channel rate, one-sided passband, FM deviation used to scale the
/// discriminator).
pub fn channel_plan(cfg: &ChannelConfig) -> (f64, f64, f64) {
    match cfg.mode {
        Mode::Afsk1200 => (22_000.0, 7_000.0, 5_000.0),
        Mode::Sx127x => {
            let s = cfg.sx127x_or_default();
            // Carson half-bandwidth plus the expected carrier error.
            let passband = s.deviation + 0.75 * s.bitrate + s.freq_tolerance;
            let min_rate = (8.0 * s.bitrate).max(2.4 * passband);
            (min_rate, passband, s.deviation + s.freq_tolerance)
        }
    }
}

/// One-sided channel bandwidth in Hz (for spectrum markers).
pub fn channel_halfwidth(cfg: &ChannelConfig) -> f64 {
    channel_plan(cfg).1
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
    }
}

enum Deframer {
    Hdlc(HdlcDeframer),
    Sx127x(Sx127xDeframer),
}

impl Deframer {
    fn push(&mut self, bits: &[u8], out: &mut Vec<Frame>) {
        match self {
            Deframer::Hdlc(d) => d.push(bits, out),
            Deframer::Sx127x(d) => d.push(bits, out),
        }
    }

    fn bad(&self) -> u64 {
        match self {
            Deframer::Hdlc(d) => d.bad_fcs,
            Deframer::Sx127x(d) => d.bad_crc,
        }
    }
}

struct IqFrontEnd {
    in_rate: f64,
    nco: Nco,
    decim: MultiStageDecimator<C32>,
    disc: FmDiscriminator,
    shifted: Vec<C32>,
    baseband: Vec<C32>,
}

pub struct ChannelRx {
    front: Option<IqFrontEnd>,
    demod: Box<dyn AudioDemodulator>,
    deframer: Deframer,
    audio: Vec<f32>,
    soft: Vec<SoftBit>,
    hard: Vec<u8>,
    /// Smoothed channel power (dBFS).
    level_db: f32,
    /// Optional copy of the demodulated audio (for listening).
    audio_tap: Option<rtrb::Producer<f32>>,
}

fn db(power: f32) -> f32 {
    10.0 * power.max(1e-20).log10()
}

impl ChannelRx {
    /// Audio-input channel (WAV/FLAC or an external FM receiver).
    pub fn for_audio(cfg: &ChannelConfig, sample_rate: f64) -> Self {
        Self::build(None, cfg, sample_rate)
    }

    /// IQ-input channel at `offset_hz` from the stream centre.
    pub fn for_iq(cfg: &ChannelConfig, sample_rate: f64, offset_hz: f64) -> Self {
        let (min_rate, passband, dev) = channel_plan(cfg);
        let decim = MultiStageDecimator::design(sample_rate, min_rate, passband, 60.0);
        let rate = decim.out_rate();
        let front = IqFrontEnd {
            in_rate: sample_rate,
            nco: Nco::new(-offset_hz / sample_rate),
            disc: FmDiscriminator::new(dev / rate),
            decim,
            shifted: Vec::new(),
            baseband: Vec::new(),
        };
        Self::build(Some(front), cfg, rate)
    }

    fn build(front: Option<IqFrontEnd>, cfg: &ChannelConfig, audio_rate: f64) -> Self {
        let (demod, deframer): (Box<dyn AudioDemodulator>, Deframer) = match cfg.mode {
            Mode::Afsk1200 => (
                Box::new(AfskDemod::new(audio_rate, AfskParams::BELL202)),
                Deframer::Hdlc(HdlcDeframer::new()),
            ),
            Mode::Sx127x => {
                let s = cfg.sx127x_or_default();
                let p = FskParams {
                    bitrate: s.bitrate,
                    deviation: s.deviation,
                    invert: s.invert,
                };
                (
                    Box::new(FskDemod::new(audio_rate, p)),
                    Deframer::Sx127x(Sx127xDeframer::new(sx127x_format(cfg))),
                )
            }
        };
        Self {
            front,
            demod,
            deframer,
            audio: Vec::new(),
            soft: Vec::new(),
            hard: Vec::new(),
            level_db: -120.0,
            audio_tap: None,
        }
    }

    /// Rate the demodulator runs at.
    pub fn audio_rate(&self) -> f64 {
        self.demod.sample_rate()
    }

    pub fn bad_fcs(&self) -> u64 {
        self.deframer.bad()
    }

    pub fn level_db(&self) -> f32 {
        self.level_db
    }

    pub fn dcd(&self) -> bool {
        self.demod.dcd()
    }

    /// Retune within the stream (IQ channels only). Takes effect immediately, phase-continuous.
    pub fn set_offset(&mut self, offset_hz: f64) {
        if let Some(fe) = &mut self.front {
            fe.nco.set_freq(-offset_hz / fe.in_rate);
        }
    }

    pub fn offset(&self) -> f64 {
        self.front
            .as_ref()
            .map(|fe| -fe.nco.freq() * fe.in_rate)
            .unwrap_or(0.0)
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
        fe.disc.process(&fe.baseband, &mut self.audio);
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
        self.soft.clear();
        self.demod.process(audio, &mut self.soft);
        self.hard.clear();
        self.hard.extend(self.soft.iter().map(|&b| modem::hard(b)));
        self.deframer.push(&self.hard, out);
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
