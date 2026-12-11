//! Frame counts on the real BPSK satellite recordings (testdata/sat) at the measured carrier,
//! at a nominal carrier (offset the receiver must find itself), and with added noise.
//! usage: bpsk_acq_compare [TESTDATA_DIR]
use config::{ChannelConfig, Mode, PskConfig, RxFraming};
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use engine::channel::ChannelRx;

fn read_audio(path: &std::path::Path, max_s: f64) -> (Vec<f32>, f64) {
    let mut src = FileSource::open(path, &FileOptions::default()).unwrap();
    let rate = src.info().sample_rate;
    let mut audio = Vec::new();
    let mut buf = SampleBuf::Real(Vec::new());
    while src.read(65_536, &mut buf).unwrap() > 0 && (audio.len() as f64) < max_s * rate {
        if let SampleBuf::Real(v) = &buf {
            audio.extend_from_slice(v);
        }
    }
    (audio, rate)
}

fn main() {
    let root = std::env::args()
        .nth(1)
        .unwrap_or_else(|| concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata").into());
    let root = std::path::Path::new(&root).join("sat");
    let cases: [(&str, f64, f64, f64, bool, bool); 4] = [
        // file, baud, measured carrier, nominal carrier, differential, ccsds
        ("picsat", 1200.0, 1463.5, 1500.0, true, false),
        ("gr01", 1200.0, 1400.6, 1500.0, true, false),
        ("kr01", 1200.0, 1478.7, 1500.0, true, false),
        ("by701", 9600.0, 11_076.4, 11_000.0, false, true),
    ];
    for (file, baud, measured, nominal, differential, ccsds) in cases {
        let (audio, rate) = read_audio(&root.join(format!("{file}.wav")), 120.0);
        let rms = (audio.iter().map(|x| x * x).sum::<f32>() / audio.len() as f32).sqrt();
        let mut line = format!("{file:<7}");
        for (label, carrier) in [
            ("measured", measured),
            ("nominal", nominal),
            ("nominal-300", nominal - 300.0),
        ] {
            for noise_db in [f32::NEG_INFINITY, -6.0, 0.0] {
                let mut cfg = ChannelConfig::new(Mode::Bpsk);
                cfg.psk = Some(PskConfig {
                    baud,
                    audio_carrier: carrier,
                    differential,
                    scrambler: !ccsds,
                    ..Default::default()
                });
                if ccsds {
                    cfg.framing = RxFraming::CcsdsConcat;
                    cfg.ccsds = Some(config::CcsdsConfig {
                        frame_size: 114,
                        rs_basis: "conventional".into(),
                        differential: true,
                        ..Default::default()
                    });
                }
                // Deterministic white noise at noise_db relative to the recording's RMS.
                let sigma = rms * 10f32.powf(noise_db / 20.0) * 3f32.sqrt();
                let mut s = 0x1234_5678u32;
                let noisy: Vec<f32> = audio
                    .iter()
                    .map(|&x| {
                        s ^= s << 13;
                        s ^= s >> 17;
                        s ^= s << 5;
                        x + sigma * ((s as f32 / u32::MAX as f32) * 2.0 - 1.0)
                    })
                    .collect();
                let mut ch = ChannelRx::for_audio(&cfg, rate);
                let mut frames = Vec::new();
                ch.process_audio(&noisy, &mut frames);
                line += &format!(" {label}/{noise_db:>4}dB={:<3}", frames.len());
            }
        }
        println!("{line}");
    }
}
