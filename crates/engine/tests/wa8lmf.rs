//! Regression against the WA8LMF TNC Test CD. Needs `scripts/fetch-wa8lmf.sh` first; ignored
//! by default. Run with: cargo test --release -p sdrmodem-engine --test wa8lmf -- --ignored

use std::path::PathBuf;

use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use engine::channel::ChannelRx;

fn track(n: u32) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../testdata/wa8lmf/track{n:02}.flac"))
}

fn decode(n: u32) -> usize {
    let path = track(n);
    assert!(
        path.exists(),
        "{} missing: run scripts/fetch-wa8lmf.sh",
        path.display()
    );
    let mut src = FileSource::open(&path, &FileOptions::default()).unwrap();
    let mut ch = ChannelRx::for_audio(
        &config::ChannelConfig::new(config::Mode::Afsk1200),
        src.info().sample_rate,
    );
    let mut buf = SampleBuf::Real(Vec::new());
    let mut frames = Vec::new();
    let mut count = 0;
    while src.read(16_384, &mut buf).unwrap() > 0 {
        let SampleBuf::Real(a) = &buf else {
            unreachable!()
        };
        ch.process_audio(a, &mut frames);
        count += frames.len();
        frames.clear();
    }
    count
}

fn check(n: u32, floor: usize, direwolf: usize) {
    let got = decode(n);
    println!("track {n}: {got} frames (Dire Wolf {direwolf}, floor {floor})");
    assert!(got >= floor, "track {n}: {got} < {floor}");
}

#[test]
#[ignore]
fn track1_flat() {
    check(1, 990, 1005);
}

#[test]
#[ignore]
fn track2_deemphasized() {
    check(2, 960, 982);
}

#[test]
#[ignore]
fn track3_mic_e_bursts() {
    check(3, 100, 100);
}

#[test]
#[ignore]
fn track4_drive_test() {
    check(4, 97, 101);
}
