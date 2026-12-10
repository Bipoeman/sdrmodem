//! Loopback packet-error-rate regression: modulator → AWGN (+ carrier and clock offset) →
//! channel receiver, over a range of Eb/N0. Floors are set a little below measured values so
//! demodulator regressions fail CI. Print the curves with `-- --nocapture`.

use config::{ChannelConfig, GmskConfig, Mode};
use dsp::C32;
use engine::channel::ChannelRx;
use framing::ax25::build_ui;
use framing::hdlc::HdlcEncoder;
use framing::scrambler::G3ruhScrambler;
use modem::afsk::{AfskMod, AfskParams};
use modem::fsk::{FskMod, FskParams};
use modem::AudioModulator;

const FRAMES: usize = 40;
const FS: f64 = 192_000.0;

struct Rng(u64);

impl Rng {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let (u1, u2) = (self.uniform().max(1e-12), self.uniform());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

/// HDLC line bits for FRAMES test frames.
fn line_bits(scramble: bool) -> Vec<u8> {
    let mut enc = HdlcEncoder::new();
    let mut bits = Vec::new();
    for i in 0..FRAMES {
        let info = format!("!4903.50N/07201.75W-PER test frame number {i:03} with some payload");
        enc.encode(
            &build_ui("N0CALL-1", "APRS", &["WIDE1-1"], info.as_bytes()),
            32,
            4,
            &mut bits,
        );
    }
    bits.extend(std::iter::repeat_n(0u8, 200));
    if scramble {
        let mut s = G3ruhScrambler::default();
        bits.iter_mut().for_each(|b| *b = s.bit(*b));
    }
    bits
}

/// Instantaneous frequency (Hz) per sample at FS for the mode.
fn modulate(mode: Mode, bits: &[u8], clock_ppm: f64) -> (Vec<f32>, f64) {
    // A clock error is modelled as a slightly wrong transmit sample rate.
    let fs_tx = FS * (1.0 + clock_ppm * 1e-6);
    match mode {
        Mode::Afsk1200 => {
            let mut audio = Vec::new();
            let mut m = AfskMod::new(fs_tx, AfskParams::BELL202);
            m.amplitude = 1.0;
            m.modulate(bits, &mut audio);
            // FM: ±3 kHz deviation.
            (audio.iter().map(|a| a * 3000.0).collect(), 1200.0)
        }
        Mode::G3ruh9600 => {
            let mut f = Vec::new();
            FskMod::new(
                fs_tx,
                FskParams {
                    bitrate: 9600.0,
                    deviation: 3000.0,
                    invert: false,
                },
                Some(0.5),
            )
            .modulate(bits, &mut f);
            (f, 9600.0)
        }
        Mode::Gmsk => {
            let mut f = Vec::new();
            FskMod::new(
                fs_tx,
                FskParams {
                    bitrate: 9600.0,
                    deviation: 2400.0,
                    invert: false,
                },
                Some(0.5),
            )
            .modulate(bits, &mut f);
            (f, 9600.0)
        }
        _ => unreachable!(),
    }
}

/// Frames decoded at a given Eb/N0 (dB), with a 1.2 kHz carrier offset and 50 ppm clock error.
fn run(mode: Mode, ebn0_db: f64) -> usize {
    let bits = line_bits(mode != Mode::Afsk1200);
    let (freq, baud) = modulate(mode, &bits, 50.0);
    let offset = 20_000.0 + 1_200.0;
    // Unit-amplitude carrier: Es = 1 per sample; Eb/N0 → per-sample noise variance.
    let sps = FS / baud;
    let n0 = sps / 10f64.powf(ebn0_db / 10.0);
    let sigma = (n0 / 2.0).sqrt();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut phase = 0.0f64;
    let iq: Vec<C32> = freq
        .iter()
        .map(|&f| {
            phase += std::f64::consts::TAU * (f as f64 + offset) / FS;
            C32::new(
                (phase.cos() + sigma * rng.gauss()) as f32,
                (phase.sin() + sigma * rng.gauss()) as f32,
            )
        })
        .collect();
    let mut cfg = ChannelConfig::new(mode);
    if mode == Mode::Gmsk {
        cfg.gmsk = Some(GmskConfig {
            baud: 9600.0,
            ..Default::default()
        });
    }
    let mut ch = ChannelRx::for_iq(&cfg, FS, 20_000.0);
    let mut frames = Vec::new();
    let mut n = 0;
    for chunk in iq.chunks(8192) {
        ch.process_iq(chunk, &mut frames);
        n += frames.len();
        frames.clear();
    }
    n
}

/// (mode, [(Eb/N0, minimum frames out of FRAMES)])
fn floors() -> Vec<(Mode, Vec<(f64, usize)>)> {
    vec![
        // Measured (P2): limiter-discriminator receivers; see TODO for coherent GMSK.
        (Mode::Afsk1200, vec![(20.0, 32), (22.0, 39), (24.0, 40)]),
        (Mode::G3ruh9600, vec![(16.0, 25), (18.0, 37), (24.0, 38)]),
        (Mode::Gmsk, vec![(20.0, 32), (22.0, 37), (24.0, 39)]),
    ]
}

#[test]
fn per_curves_meet_floors() {
    let mut failures = Vec::new();
    for (mode, points) in floors() {
        let mut line = format!("{:<10}", mode.label());
        for (ebn0, floor) in points {
            let got = run(mode, ebn0);
            line += &format!("  {ebn0:>4.0} dB: {got:>2}/{FRAMES}");
            if got < floor {
                failures.push(format!("{} @ {ebn0} dB: {got} < {floor}", mode.label()));
            }
        }
        println!("{line}");
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// Full curves for tuning work: cargo test --release --test per -- --ignored --nocapture
#[test]
#[ignore]
fn per_curves_full() {
    for mode in [Mode::Afsk1200, Mode::G3ruh9600, Mode::Gmsk] {
        let mut line = format!("{:<10}", mode.label());
        for ebn0 in (4..=24).step_by(2) {
            line += &format!(" {ebn0:>2}:{:>2}", run(mode, ebn0 as f64));
        }
        println!("{line}");
    }
}
