//! Test server for the network SDR clients: FM-modulates a WAV recording (e.g. one of the
//! testdata/gen packet recordings) into IQ and serves it once, in real time, as an rtl_tcp
//! server or a SpyServer, then closes the connection.
//!
//!   cargo run --release -p sdrmodem-device --example netsdr_serve -- \
//!       rtl_tcp 127.0.0.1:12345 testdata/gen/g3ruh9600.wav [deviation_hz]
//!
//! The signal sits 100 kHz above the centre the client tunes to (so tune the channel to
//! centre + 100 kHz). The sample rate is 1.024 MS/s.

use std::f64::consts::TAU;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

const RATE: f64 = 1_024_000.0;
const OFFSET: f64 = 100_000.0;

fn fm_iq(wav: &str, deviation: f64) -> Vec<(f32, f32)> {
    let mut r = hound::WavReader::open(wav).expect("open wav");
    let spec = r.spec();
    let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f64;
    let audio: Vec<f64> = r
        .samples::<i32>()
        .step_by(spec.channels as usize)
        .map(|s| s.unwrap() as f64 * scale)
        .collect();
    let step = spec.sample_rate as f64 / RATE;
    let n = (audio.len() as f64 / step) as usize;
    let (mut phase, mut out) = (0.0f64, Vec::with_capacity(n + RATE as usize));
    // 0.5 s of carrier before and after, so the receiver settles and flushes.
    let pad = (RATE * 0.5) as usize;
    for i in 0..n + 2 * pad {
        let a = if i < pad || i >= n + pad {
            0.0
        } else {
            let t = (i - pad) as f64 * step;
            let k = t as usize;
            let f = t - k as f64;
            audio[k] * (1.0 - f) + audio.get(k + 1).copied().unwrap_or(0.0) * f
        };
        phase = (phase + TAU * (OFFSET + deviation * a) / RATE) % TAU;
        out.push(((0.5 * phase.cos()) as f32, (0.5 * phase.sin()) as f32));
    }
    out
}

/// Send `iq` in 10 ms blocks at the real-time rate.
fn paced(iq: &[(f32, f32)], mut send: impl FnMut(&[(f32, f32)]) -> bool) {
    let block = (RATE / 100.0) as usize;
    let start = Instant::now();
    for (i, chunk) in iq.chunks(block).enumerate() {
        if !send(chunk) {
            return;
        }
        let due = start + Duration::from_secs_f64((i + 1) as f64 * block as f64 / RATE);
        if let Some(d) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
    }
}

fn rtl_tcp(l: TcpListener, iq: Vec<(f32, f32)>) {
    let (mut s, peer) = l.accept().unwrap();
    eprintln!("rtl_tcp: client {peer}");
    let mut hdr = b"RTL0".to_vec();
    hdr.extend_from_slice(&5u32.to_be_bytes()); // R820T
    hdr.extend_from_slice(&29u32.to_be_bytes());
    s.write_all(&hdr).unwrap();
    let mut r = s.try_clone().unwrap();
    std::thread::spawn(move || {
        let mut c = [0u8; 5];
        while r.read_exact(&mut c).is_ok() {
            eprintln!(
                "rtl_tcp: command {:#04x} {}",
                c[0],
                u32::from_be_bytes(c[1..].try_into().unwrap())
            );
        }
    });
    let q = |x: f32| ((x * 127.5 + 127.5).round().clamp(0.0, 255.0)) as u8;
    paced(&iq, |chunk| {
        let b: Vec<u8> = chunk.iter().flat_map(|&(i, q_)| [q(i), q(q_)]).collect();
        s.write_all(&b).is_ok()
    });
    eprintln!("rtl_tcp: done");
}

fn spyserver(l: TcpListener, iq: Vec<(f32, f32)>) {
    let (mut s, peer) = l.accept().unwrap();
    eprintln!("spyserver: client {peer}");
    let proto: u32 = (2 << 24) | 1700;
    let msg = |t: u32, body: &[u8]| {
        let mut v = Vec::new();
        for w in [proto, t, 0, 0, body.len() as u32] {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v.extend_from_slice(body);
        v
    };
    let le = |ws: &[u32]| ws.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
    let mut h = [0u8; 8];
    s.read_exact(&mut h).unwrap();
    let mut b = vec![0u8; u32::from_le_bytes(h[4..].try_into().unwrap()) as usize];
    s.read_exact(&mut b).unwrap();
    eprintln!("spyserver: hello from {}", String::from_utf8_lossy(&b[4..]));
    // RTL-SDR at exactly RATE with no further decimation stages.
    let info = le(&[
        3,
        0xC0FFEE,
        RATE as u32,
        900_000,
        0,
        1,
        28,
        24_000_000,
        1_766_000_000,
        32,
        0,
        0,
    ]);
    s.write_all(&msg(0, &info)).unwrap();
    let sync = le(&[1, 10, 0, 0, 0, 24_000_000, 1_766_000_000, 0, 0]);
    s.write_all(&msg(1, &sync)).unwrap();
    let mut r = s.try_clone().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut c = [0u8; 16];
        while r.read_exact(&mut c).is_ok() {
            let w = |i: usize| u32::from_le_bytes(c[i..i + 4].try_into().unwrap());
            eprintln!("spyserver: setting {} = {}", w(8), w(12));
            if w(8) == 1 && w(12) == 1 {
                let _ = tx.send(());
            }
        }
    });
    rx.recv_timeout(Duration::from_secs(5))
        .expect("client never enabled streaming");
    let k = |x: f32| ((x * 32767.0).round() as i16).to_le_bytes();
    paced(&iq, |chunk| {
        let body: Vec<u8> = chunk
            .iter()
            .flat_map(|&(i, q)| [k(i), k(q)])
            .flatten()
            .collect();
        s.write_all(&msg(101, &body)).is_ok()
    });
    eprintln!("spyserver: done");
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: netsdr_serve rtl_tcp|spyserver|file ADDR|PATH WAV [DEVIATION_HZ]");
        std::process::exit(2);
    }
    let dev: f64 = a.get(4).map(|d| d.parse().unwrap()).unwrap_or(3000.0);
    let iq = fm_iq(&a[3], dev);
    eprintln!(
        "{} samples ({:.1} s) of IQ ready",
        iq.len(),
        iq.len() as f64 / RATE
    );
    if a[1] == "file" {
        // Write the same IQ as cf32 to ADDR (a path), for comparing against a file decode.
        let b: Vec<u8> = iq
            .iter()
            .flat_map(|&(i, q)| [i.to_le_bytes(), q.to_le_bytes()])
            .flatten()
            .collect();
        std::fs::write(&a[2], b).unwrap();
        return;
    }
    let l = TcpListener::bind(&a[2]).unwrap();
    match a[1].as_str() {
        "rtl_tcp" => rtl_tcp(l, iq),
        "spyserver" => spyserver(l, iq),
        p => panic!("unknown protocol {p}"),
    }
}
