//! End-to-end: synthetic AFSK WAV → `sdrmodem --headless -c profile.toml` → KISS TCP clients.

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use framing::ax25::{build_ui, Ax25Frame};
use framing::hdlc::HdlcEncoder;
use modem::afsk::{AfskMod, AfskParams};
use modem::AudioModulator;

const N_FRAMES: usize = 12;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn write_test_wav(path: &PathBuf) -> Vec<Vec<u8>> {
    let fs = 22_050.0;
    let frames: Vec<Vec<u8>> = (0..N_FRAMES)
        .map(|i| {
            build_ui(
                "N0CALL-7",
                "APZ001",
                &["WIDE1-1"],
                format!(">smoke test frame {i}").as_bytes(),
            )
        })
        .collect();
    let mut bits = Vec::new();
    let mut enc = HdlcEncoder::new();
    for f in &frames {
        enc.encode(f, 32, 3, &mut bits);
    }
    let mut audio = vec![0.0f32; fs as usize]; // 1 s of silence so all clients can connect
    AfskMod::new(fs, AfskParams::BELL202).modulate(&bits, &mut audio);
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: fs as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for s in audio {
        w.write_sample((s * 20_000.0) as i16).unwrap();
    }
    w.finalize().unwrap();
    frames
}

fn connect_retry(port: u16) -> TcpStream {
    let start = Instant::now();
    loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                return s;
            }
            Err(_) if start.elapsed() < Duration::from_secs(20) => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => panic!("cannot connect to KISS port {port}: {e}"),
        }
    }
}

fn read_all_frames(mut s: TcpStream) -> Vec<kiss::KissFrame> {
    let mut dec = kiss::Decoder::new();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => dec.push(&buf[..n], &mut out),
            Err(e) => panic!("read error: {e}"),
        }
    }
    out
}

#[test]
fn file_to_kiss_tcp() {
    let dir = std::env::temp_dir().join(format!("sdrmodem-smoke-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("afsk.wav");
    let sent = write_test_wav(&wav);
    let (p1, p2) = (free_port(), free_port());
    let profile = dir.join("smoke.toml");
    std::fs::write(
        &profile,
        format!(
            r#"
[[device]]
name = "file"
kind = "file"
input = "afsk.wav"

[[device.channel]]
name = "a"
mode = "afsk1200"
kiss_port = {p1}

[[device.channel]]
name = "b"
mode = "afsk1200"
kiss_port = {p2}
"#
        ),
    )
    .unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_sdrmodem"))
        .args(["--headless", "--wait-client", "-c"])
        .arg(&profile)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Two clients on channel a, one on channel b.
    let a1 = connect_retry(p1);
    let a2 = connect_retry(p1);
    let b1 = connect_retry(p2);
    let readers: Vec<_> = [a1, a2, b1]
        .into_iter()
        .map(|s| std::thread::spawn(move || read_all_frames(s)))
        .collect();

    let status = child.wait().unwrap();
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(status.success(), "sdrmodem failed:\n{stderr}");
    assert!(
        stdout.is_empty(),
        "nothing may be written to stdout, got:\n{stdout}"
    );
    assert!(
        stderr.contains("N0CALL-7>APZ001,WIDE1-1:>smoke test frame 0"),
        "TNC2 log missing:\n{stderr}"
    );

    for (i, r) in readers.into_iter().enumerate() {
        let frames = r.join().unwrap();
        assert_eq!(
            frames.len(),
            N_FRAMES,
            "client {i} got {} frames",
            frames.len()
        );
        for (f, s) in frames.iter().zip(&sent) {
            assert_eq!(f.command, kiss::Command::Data);
            assert_eq!(&f.data, s);
            Ax25Frame::parse(&f.data).unwrap();
        }
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn bare_profile_name_missing_gives_clear_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_sdrmodem"))
        .args(["--headless", "-c", "definitely-not-a-profile-xyz"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("profiles") && err.contains("definitely-not-a-profile-xyz.toml"),
        "{err}"
    );
}

/// KISS client → TX queue → TX file sink; Dire Wolf (if installed) decodes the result.
/// Then the same with transmit disarmed: nothing may be sent.
#[test]
fn kiss_to_transmit_file() {
    let dir = std::env::temp_dir().join(format!("sdrmodem-tx-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 4 s of silence as the receive source (played in real time).
    let silence = dir.join("silence.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 22_050,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(&silence, spec).unwrap();
    for _ in 0..22_050 * 4 {
        w.write_sample(0i16).unwrap();
    }
    w.finalize().unwrap();

    for armed in [true, false] {
        let port = free_port();
        let out = dir.join(format!("tx-{armed}.wav"));
        let profile = dir.join("tx.toml");
        std::fs::write(
            &profile,
            format!(
                r#"
[[device]]
kind = "file"
input = "silence.wav"
realtime = true
tx_armed = {armed}
tx_ranges = [[144000000.0, 146000000.0]]
tx_file = "{}"

[[device.channel]]
mode = "afsk1200"
kiss_port = {port}
tx_freq = 144390000.0

[device.channel.tx]
enabled = true
full_duplex = true
"#,
                out.display()
            ),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_sdrmodem"))
            .args(["--headless", "-c"])
            .arg(&profile)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut c = connect_retry(port);
        for i in 0..3 {
            let f = build_ui(
                "N0CALL-9",
                "APZSDR",
                &[],
                format!(">KISS TX test {i}").as_bytes(),
            );
            use std::io::Write;
            c.write_all(&kiss::KissFrame::data(0, f).encode()).unwrap();
        }
        let status = child.wait().unwrap();
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(status.success(), "{stderr}");
        if armed {
            assert!(stderr.contains("transmitted"), "{stderr}");
            if let Ok(o) = Command::new("atest")
                .args(["-B", "1200"])
                .arg(&out)
                .output()
            {
                let text = String::from_utf8_lossy(&o.stdout);
                let n = text.lines().filter(|l| l.contains("DECODED[")).count();
                assert_eq!(n, 3, "Dire Wolf decoded {n}/3 from our TX\n{text}");
            }
        } else {
            assert!(stderr.contains("not armed"), "{stderr}");
            assert!(!stderr.contains("transmitted"), "{stderr}");
        }
    }
    std::fs::remove_dir_all(dir).ok();
}
