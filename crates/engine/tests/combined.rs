//! P2 "done when": APRS 1200 + 9600 packet + a GMSK satellite recording decode simultaneously
//! in one tab (device). Three real recordings are FM-modulated onto three carriers in one IQ
//! stream, then decoded by one DeviceRunner with three channels.
//! Needs scripts/gen-reference.sh and testdata/sat/irazu.wav (gr-satellites recordings).
//! Run: cargo test --release -p sdrmodem-engine --test combined -- --ignored --nocapture

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use config::{ChannelConfig, DeviceConfig, DeviceKind, GmskConfig, Mode};
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use engine::channel::ChannelRx;
use engine::DeviceRunner;

const FS: f64 = 384_000.0;
const SECONDS: f64 = 10.0;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata")
}

fn read_audio(path: &PathBuf, max_s: f64) -> (Vec<f32>, f64) {
    let mut src = FileSource::open(path, &FileOptions::default()).unwrap();
    let rate = src.info().sample_rate;
    let mut out = Vec::new();
    let mut buf = SampleBuf::Real(Vec::new());
    while src.read(65_536, &mut buf).unwrap() > 0 && (out.len() as f64) < max_s * rate {
        let SampleBuf::Real(a) = &buf else {
            unreachable!()
        };
        out.extend_from_slice(a);
    }
    out.truncate((max_s * rate) as usize);
    (out, rate)
}

/// Frames decoded from the audio alone (reference for the combined run).
fn decode_audio(audio: &[f32], rate: f64, cfg: &ChannelConfig) -> u64 {
    let mut ch = ChannelRx::for_audio(cfg, rate);
    let mut frames = Vec::new();
    ch.process_audio(audio, &mut frames);
    frames.len() as u64
}

/// Add an FM-modulated copy of `audio` (linear-interpolated to FS) at `offset`.
fn add_fm(iq: &mut [(f64, f64)], audio: &[f32], rate: f64, offset: f64, dev: f64) {
    let peak = audio.iter().fold(0f32, |m, x| m.max(x.abs())).max(1e-6) as f64;
    let mut phase = 0.0f64;
    for (n, s) in iq.iter_mut().enumerate() {
        let t = n as f64 * rate / FS;
        let i = t as usize;
        if i + 1 >= audio.len() {
            break;
        }
        let a = audio[i] as f64 + (audio[i + 1] - audio[i]) as f64 * (t - i as f64);
        phase += std::f64::consts::TAU * (offset + dev * a / peak) / FS;
        s.0 += 0.3 * phase.cos();
        s.1 += 0.3 * phase.sin();
    }
}

#[test]
#[ignore]
fn three_modes_one_device() {
    let afsk = read_audio(&root().join("gen/afsk1200.wav"), SECONDS);
    let g3ruh = read_audio(&root().join("gen/g3ruh9600.wav"), SECONDS);
    let sat = read_audio(&root().join("sat/irazu.wav"), SECONDS);

    let mut ch_afsk = ChannelConfig::new(Mode::Afsk1200);
    ch_afsk.name = Some("aprs".into());
    ch_afsk.freq = Some(144_270_000.0);
    let mut ch_9k6 = ChannelConfig::new(Mode::G3ruh9600);
    ch_9k6.name = Some("packet9600".into());
    ch_9k6.freq = Some(144_390_000.0);
    let mut ch_sat = ChannelConfig::new(Mode::Gmsk);
    ch_sat.name = Some("irazu".into());
    ch_sat.freq = Some(144_510_000.0);
    ch_sat.gmsk = Some(GmskConfig {
        baud: 9600.0,
        deviation: Some(3000.0),
        ..Default::default()
    });

    let want = [
        decode_audio(&afsk.0, afsk.1, &ch_afsk),
        decode_audio(&g3ruh.0, g3ruh.1, &ch_9k6),
        decode_audio(&sat.0, sat.1, &ch_sat),
    ];

    let mut iq = vec![(0.0f64, 0.0f64); (FS * SECONDS) as usize];
    add_fm(&mut iq, &afsk.0, afsk.1, -120_000.0, 3_000.0);
    add_fm(&mut iq, &g3ruh.0, g3ruh.1, 0.0, 3_000.0);
    add_fm(&mut iq, &sat.0, sat.1, 120_000.0, 3_000.0);
    let mut bytes = Vec::with_capacity(iq.len() * 8);
    for (i, q) in &iq {
        bytes.extend((*i as f32).to_le_bytes());
        bytes.extend((*q as f32).to_le_bytes());
    }
    let path = std::env::temp_dir().join(format!("sdrmodem-combined-{}.cf32", std::process::id()));
    std::fs::write(&path, bytes).unwrap();

    let mut dev = DeviceConfig::new(DeviceKind::File);
    dev.input = Some(path.clone());
    dev.sample_rate = Some(FS);
    dev.center_freq = Some(144_390_000.0);
    dev.channels = vec![ch_afsk, ch_9k6, ch_sat];
    let stats = DeviceRunner::new(&dev)
        .unwrap()
        .spawn(Arc::new(AtomicBool::new(false)), None)
        .unwrap()
        .join()
        .unwrap();
    std::fs::remove_file(path).ok();

    for ((name, got, _), want) in stats.channels.iter().zip(want) {
        println!("{name:<11} {got:>3} frames (audio alone: {want})");
    }
    for ((name, got, _), want) in stats.channels.iter().zip(want) {
        assert!(want > 0, "{name}: reference decoded nothing");
        // The 9600 reference ramps noise up to the edge of decodability; re-modulating that
        // noisy audio (linear interpolation) costs a few marginal frames, so allow 90 %.
        assert!(*got * 10 >= want * 9, "{name}: {got} < 90 % of {want}");
    }
}

/// Real satellite recordings (scripts/fetch-sat-recordings.sh) decode to the expected frames.
#[test]
#[ignore]
fn real_satellite_recordings() {
    for (file, src_call) in [("us01", "QBUS01"), ("irazu", "TI0IRA")] {
        let (audio, rate) = read_audio(&root().join(format!("sat/{file}.wav")), 60.0);
        for mode in [Mode::G3ruh9600, Mode::Gmsk] {
            let mut cfg = ChannelConfig::new(mode);
            if mode == Mode::Gmsk {
                cfg.gmsk = Some(GmskConfig {
                    baud: 9600.0,
                    deviation: Some(3000.0),
                    ..Default::default()
                });
            }
            let mut ch = ChannelRx::for_audio(&cfg, rate);
            let mut frames = Vec::new();
            ch.process_audio(&audio, &mut frames);
            assert!(
                !frames.is_empty(),
                "{file} ({}): nothing decoded",
                mode.label()
            );
            let f = framing::ax25::Ax25Frame::parse(&frames[0].data).unwrap();
            // Some satellites put their call in the destination field (US01: CQ>QBUS01).
            assert!(
                f.src.to_string() == src_call || f.dest.to_string() == src_call,
                "{file}: {}",
                f.to_tnc2()
            );
            println!(
                "{file} {}: {}",
                mode.label(),
                &f.to_tnc2()[..60.min(f.to_tnc2().len())]
            );
        }
    }
}

/// Real BPSK 1200 satellites (SSB audio). Carriers measured from the recordings (squaring).
#[test]
#[ignore]
fn real_bpsk_satellites() {
    for (file, carrier, call) in [
        ("picsat", 1463.5, "PICSAT-2"),
        ("gr01", 1400.6, "SZ7DUT"),
        ("kr01", 1478.7, "ON01KR"),
    ] {
        let (audio, rate) = read_audio(&root().join(format!("sat/{file}.wav")), 60.0);
        let mut cfg = ChannelConfig::new(Mode::Bpsk);
        cfg.psk = Some(config::PskConfig {
            audio_carrier: carrier,
            ..Default::default()
        });
        let mut ch = ChannelRx::for_audio(&cfg, rate);
        let mut frames = Vec::new();
        ch.process_audio(&audio, &mut frames);
        assert!(!frames.is_empty(), "{file}: nothing decoded");
        let f = framing::ax25::Ax25Frame::parse(&frames[0].data).unwrap();
        assert!(
            f.src.to_string() == call || f.dest.to_string() == call,
            "{file}: {}",
            f.to_tnc2()
        );
        println!("{file}: {}", &f.to_tnc2()[..50.min(f.to_tnc2().len())]);
    }
}

/// Non-AX.25 satellites with GomSpace AX100 radios (P5 acceptance). Minimum frame counts are
/// what sdrmodem decoded when the test was written (every frame passes Reed-Solomon).
#[test]
#[ignore]
fn real_ax100_satellites() {
    use config::RxFraming;
    let cases: &[(&str, f64, RxFraming, usize)] = &[
        ("ty_2", 9600.0, RxFraming::Ax100Asm, 3),
        ("facsat_1", 9600.0, RxFraming::Ax100Asm, 8),
        ("aistechsat3", 9600.0, RxFraming::Ax100Asm, 5),
        ("1kuns_pf", 1200.0, RxFraming::Ax100Asm, 2),
        ("delphini1", 9600.0, RxFraming::Ax100Asm, 20),
        ("spooqy_1", 9600.0, RxFraming::Ax100Asm, 8),
        ("innosat_2", 4800.0, RxFraming::Ax100Asm, 7),
        ("ca03_9k6", 9600.0, RxFraming::Ax100Rs, 9),
        ("tw_1c", 4800.0, RxFraming::Ax100Rs, 3),
        ("gomx_3", 19200.0, RxFraming::Ax100Rs, 2),
    ];
    let mut failures = Vec::new();
    for &(file, baud, framing, min) in cases {
        let (audio, rate) = read_audio(&root().join(format!("sat/{file}.wav")), 120.0);
        let mut cfg = ChannelConfig::new(Mode::Gmsk);
        cfg.gmsk = Some(GmskConfig {
            baud,
            scrambler: false,
            ..Default::default()
        });
        cfg.framing = framing;
        let mut ch = ChannelRx::for_audio(&cfg, rate);
        let mut frames = Vec::new();
        ch.process_audio(&audio, &mut frames);
        println!("{file:<12} {baud:>6} {framing:?}: {} frames", frames.len());
        if frames.len() < min {
            failures.push(format!("{file}: {} < {min}", frames.len()));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

/// CCSDS concatenated (Viterbi + RS) satellites.
#[test]
#[ignore]
fn real_ccsds_concatenated_satellites() {
    use config::{CcsdsConfig, PskConfig, RxFraming};
    let mut failures = Vec::new();
    // TRISAT: FSK 9766, NASA-DSN code, dual basis.
    let mut trisat = ChannelConfig::new(Mode::Gmsk);
    trisat.gmsk = Some(GmskConfig {
        baud: 9766.0,
        scrambler: false,
        ..Default::default()
    });
    trisat.framing = RxFraming::CcsdsConcat;
    trisat.ccsds = Some(CcsdsConfig {
        convolutional: "nasa-dsn".into(),
        ..Default::default()
    });
    // KS-1Q: FSK 20000, CCSDS code, dual basis.
    let mut ks1q = ChannelConfig::new(Mode::Gmsk);
    ks1q.gmsk = Some(GmskConfig {
        baud: 20000.0,
        scrambler: false,
        ..Default::default()
    });
    ks1q.framing = RxFraming::CcsdsConcat;
    // BY70-1: BPSK 9600 (SSB audio, carrier ≈ 11.08 kHz), differential precoding, conventional RS, 114 B.
    let mut by701 = ChannelConfig::new(Mode::Bpsk);
    by701.psk = Some(PskConfig {
        baud: 9600.0,
        differential: false,
        scrambler: false,
        audio_carrier: 11_076.4,
        ..Default::default()
    });
    by701.framing = RxFraming::CcsdsConcat;
    by701.ccsds = Some(CcsdsConfig {
        frame_size: 114,
        rs_basis: "conventional".into(),
        differential: true,
        ..Default::default()
    });
    for (file, cfg, min) in [
        ("trisat", trisat, 5),
        ("ks_1q", ks1q, 1),
        ("by701", by701, 3),
    ] {
        let (audio, rate) = read_audio(&root().join(format!("sat/{file}.wav")), 120.0);
        let mut ch = ChannelRx::for_audio(&cfg, rate);
        let mut frames = Vec::new();
        ch.process_audio(&audio, &mut frames);
        println!("{file:<8}: {} frames", frames.len());
        if frames.len() < min {
            failures.push(format!("{file}: {} < {min}", frames.len()));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
