//! Interop: sdrmodem's transmitter → WAV → Dire Wolf's `atest` must decode every frame.
//! Skipped (passes) when `atest` is not installed.
//! Run: cargo test --release -p sdrmodem-engine --test interop -- --ignored --nocapture

use std::process::Command;

use config::{ChannelConfig, Mode, TxConfig, TxFraming};
use device::tx::{FileTxSink, TxKind, TxSink};
use engine::tx::{modulate, transmission_bits, Modulated};
use framing::ax25::build_ui;

const N: usize = 10;

fn atest_count(path: &std::path::Path, args: &[&str]) -> Option<usize> {
    let out = Command::new("atest").args(args).arg(path).output().ok()?;
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    Some(text.lines().filter(|l| l.contains("DECODED[")).count())
}

#[test]
#[ignore]
fn dire_wolf_decodes_our_transmissions() {
    if Command::new("atest").arg("-h").output().is_err() {
        eprintln!("atest not installed; skipping");
        return;
    }
    let dir = std::env::temp_dir().join(format!("sdrmodem-interop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cases: &[(Mode, TxFraming, f64, &[&str])] = &[
        (Mode::Afsk1200, TxFraming::Ax25, 44_100.0, &["-B", "1200"]),
        (Mode::Afsk1200, TxFraming::Fx25, 44_100.0, &["-B", "1200"]),
        (Mode::Afsk1200, TxFraming::Il2p, 44_100.0, &["-B", "1200"]),
        (Mode::Afsk300, TxFraming::Ax25, 44_100.0, &["-B", "300"]),
        (Mode::G3ruh9600, TxFraming::Ax25, 48_000.0, &["-B", "9600"]),
        (
            Mode::Qpsk2400,
            TxFraming::Ax25,
            44_100.0,
            &["-B", "2400", "-J"],
        ),
        (Mode::G3ruh9600, TxFraming::Fx25, 48_000.0, &["-B", "9600"]),
        (Mode::G3ruh9600, TxFraming::Il2p, 48_000.0, &["-B", "9600"]),
        (
            Mode::G3ruh4800,
            TxFraming::Ax25,
            48_000.0,
            &["-g", "-B", "4800"],
        ),
    ];
    let mut failures = Vec::new();
    for &(mode, framing, rate, args) in cases {
        let path = dir.join(format!("{}_{:?}.wav", mode.label(), framing));
        {
            let mut sink = FileTxSink::create(&path, rate, 0.0).unwrap();
            let cfg = ChannelConfig::new(mode);
            let tx = TxConfig {
                framing,
                ..Default::default()
            };
            for i in 0..N {
                let f = build_ui(
                    "N0CALL-7",
                    "APZSDR",
                    &["WIDE2-1"],
                    format!(">sdrmodem interop frame {i}").as_bytes(),
                );
                let bits = transmission_bits(mode, &cfg, &tx, &[f]);
                let Modulated::Audio(a) =
                    modulate(mode, &cfg, &tx, &bits, TxKind::Audio, rate, 0.0)
                else {
                    panic!()
                };
                sink.key_up().unwrap();
                sink.write_audio(&a).unwrap();
                sink.key_down().unwrap();
            }
        }
        let n = atest_count(&path, args).unwrap_or(0);
        println!(
            "{:<10} {:<5?} Dire Wolf decoded {n}/{N}",
            mode.label(),
            framing
        );
        if n != N {
            failures.push(format!("{} {:?}: {n}/{N}", mode.label(), framing));
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    assert!(failures.is_empty(), "{failures:?}");
}
