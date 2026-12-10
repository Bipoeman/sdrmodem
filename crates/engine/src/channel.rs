//! Per-channel receive chain.
//!
//! IQ input:    NCO shift → multi-stage decimation → FM discriminator → audio demod → HDLC
//! Audio input: audio demod → HDLC

use dsp::fm::FmDiscriminator;
use dsp::nco::Nco;
use dsp::resample::MultiStageDecimator;
use dsp::C32;
use framing::hdlc::HdlcDeframer;
use framing::Frame;
use modem::afsk::{AfskDemod, AfskParams};
use modem::{AudioDemodulator, SoftBit};

use config::Mode;

/// Minimum audio rate after channel decimation, and the one-sided channel passband.
fn channel_plan(mode: Mode) -> (f64, f64, f64) {
    match mode {
        // (min rate, passband, peak FM deviation incl. modulation for discriminator scaling)
        Mode::Afsk1200 => (22_000.0, 7_000.0, 5_000.0),
    }
}

struct IqFrontEnd {
    nco: Nco,
    decim: MultiStageDecimator<C32>,
    disc: FmDiscriminator,
    shifted: Vec<C32>,
    baseband: Vec<C32>,
}

pub struct ChannelRx {
    front: Option<IqFrontEnd>,
    demod: Box<dyn AudioDemodulator>,
    deframer: HdlcDeframer,
    audio: Vec<f32>,
    soft: Vec<SoftBit>,
    hard: Vec<u8>,
}

impl ChannelRx {
    /// Audio-input channel (WAV/FLAC or an external FM receiver).
    pub fn for_audio(mode: Mode, sample_rate: f64) -> Self {
        Self::build(None, mode, sample_rate)
    }

    /// IQ-input channel at `offset_hz` from the stream centre.
    pub fn for_iq(mode: Mode, sample_rate: f64, offset_hz: f64) -> Self {
        let (min_rate, passband, dev) = channel_plan(mode);
        let decim = MultiStageDecimator::design(sample_rate, min_rate, passband, 60.0);
        let rate = decim.out_rate();
        let front = IqFrontEnd {
            nco: Nco::new(-offset_hz / sample_rate),
            disc: FmDiscriminator::new(dev / rate),
            decim,
            shifted: Vec::new(),
            baseband: Vec::new(),
        };
        Self::build(Some(front), mode, rate)
    }

    fn build(front: Option<IqFrontEnd>, mode: Mode, audio_rate: f64) -> Self {
        let demod: Box<dyn AudioDemodulator> = match mode {
            Mode::Afsk1200 => Box::new(AfskDemod::new(audio_rate, AfskParams::BELL202)),
        };
        Self {
            front,
            demod,
            deframer: HdlcDeframer::new(),
            audio: Vec::new(),
            soft: Vec::new(),
            hard: Vec::new(),
        }
    }

    /// Rate the demodulator runs at.
    pub fn audio_rate(&self) -> f64 {
        self.demod.sample_rate()
    }

    pub fn bad_fcs(&self) -> u64 {
        self.deframer.bad_fcs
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
        self.audio.clear();
        fe.disc.process(&fe.baseband, &mut self.audio);
        let audio = std::mem::take(&mut self.audio);
        self.demod_audio(&audio, out);
        self.audio = audio;
    }

    pub fn process_audio(&mut self, input: &[f32], out: &mut Vec<Frame>) {
        self.demod_audio(input, out);
    }

    fn demod_audio(&mut self, audio: &[f32], out: &mut Vec<Frame>) {
        self.soft.clear();
        self.demod.process(audio, &mut self.soft);
        self.hard.clear();
        self.hard.extend(self.soft.iter().map(|&b| modem::hard(b)));
        self.deframer.push(&self.hard, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use framing::ax25::build_ui;
    use framing::hdlc::HdlcEncoder;
    use modem::afsk::AfskMod;
    use modem::AudioModulator;

    /// AFSK audio → FM modulate onto an IQ carrier at `offset` → channel must decode it.
    #[test]
    fn iq_fm_afsk_offset_channel() {
        let fs = 240_000.0;
        let offset = 25_000.0;
        let audio_rate = 48_000.0;
        let mut bits = Vec::new();
        let mut enc = HdlcEncoder::new();
        for i in 0..5 {
            enc.encode(
                &build_ui("N0CALL", "APRS", &[], format!(">test {i}").as_bytes()),
                30,
                2,
                &mut bits,
            );
        }
        let mut audio = Vec::new();
        AfskMod::new(audio_rate, AfskParams::BELL202).modulate(&bits, &mut audio);
        // Upsample audio 5x by sample-and-hold (fine for an FM test) and FM-modulate ±3 kHz.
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
        let mut ch = ChannelRx::for_iq(Mode::Afsk1200, fs, offset);
        assert!(ch.audio_rate() >= 22_000.0);
        let mut frames = Vec::new();
        for chunk in iq.chunks(10_000) {
            ch.process_iq(chunk, &mut frames);
        }
        assert_eq!(frames.len(), 5);
    }
}
