//! Decode Dire Wolf `gen_packets` reference recordings (100 frames each, increasing noise) and
//! compare with Dire Wolf's own `atest` counts. Needs `scripts/gen-reference.sh` first.
//! Run: cargo test --release -p sdrmodem-engine --test genref -- --ignored --nocapture

use std::path::PathBuf;

use config::{ChannelConfig, Mode};
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use engine::channel::ChannelRx;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/gen")
}

fn baseline(name: &str) -> Option<usize> {
    let text = std::fs::read_to_string(dir().join("baseline.txt")).ok()?;
    text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        (it.next()? == name).then(|| it.next()?.parse().ok())?
    })
}

/// Returns (frames, stats).
pub fn decode(name: &str, mode: Mode) -> (usize, engine::channel::DecodeStats) {
    let path = dir().join(format!("{name}.wav"));
    assert!(
        path.exists(),
        "{} missing: run scripts/gen-reference.sh",
        path.display()
    );
    let mut src = FileSource::open(&path, &FileOptions::default()).unwrap();
    let mut ch = ChannelRx::for_audio(&ChannelConfig::new(mode), src.info().sample_rate);
    let mut buf = SampleBuf::Real(Vec::new());
    let mut frames = Vec::new();
    let mut n = 0;
    while src.read(16_384, &mut buf).unwrap() > 0 {
        let SampleBuf::Real(a) = &buf else {
            unreachable!()
        };
        ch.process_audio(a, &mut frames);
        n += frames.len();
        frames.clear();
    }
    (n, ch.stats())
}

/// (file, mode, allowed shortfall vs Dire Wolf)
const CASES: &[(&str, Mode, usize)] = &[
    ("afsk1200", Mode::Afsk1200, 3),
    ("afsk300", Mode::Afsk300, 5),
    ("v23", Mode::V23, 5),
    ("g3ruh4800", Mode::G3ruh4800, 5),
    ("g3ruh9600", Mode::G3ruh9600, 5),
    ("g3ruh19200", Mode::G3ruh19200, 5),
    ("fx25_1200_16", Mode::Afsk1200, 5),
    ("fx25_1200_32", Mode::Afsk1200, 5),
    ("fx25_1200_64", Mode::Afsk1200, 5),
    ("fx25_9600_16", Mode::G3ruh9600, 5),
    ("il2p_1200", Mode::Afsk1200, 5),
    ("il2p_9600", Mode::G3ruh9600, 5),
    ("qpsk2400", Mode::Qpsk2400, 5),
];

#[test]
#[ignore]
fn gen_packets_reference() {
    let mut failures = Vec::new();
    println!(
        "{:<14} {:>5} {:>5}   hdlc fx25 il2p  bad corr dup",
        "file", "ours", "DW"
    );
    for &(name, mode, slack) in CASES {
        let (n, s) = decode(name, mode);
        let dw = baseline(name).unwrap_or(0);
        println!(
            "{name:<14} {n:>5} {dw:>5}   {:>4} {:>4} {:>4} {:>4} {:>4} {:>3}",
            s.hdlc, s.fx25, s.il2p, s.bad, s.corrected, s.duplicates
        );
        if n + slack < dw {
            failures.push(format!("{name}: {n} < {dw} - {slack}"));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}
