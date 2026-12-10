//! Count QPSK 2400 (V.26B) frames in an audio file for given demodulator settings.
//! usage: psk_count FILE [beta=0.6] [fll=0.05] [timing=0.05] [lpf=0.9]
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use dsp::design::{lowpass, Window};
use dsp::fir::Fir;
use dsp::nco::Nco;
use framing::hdlc::HdlcDeframer;
use framing::scrambler::NrziDecoder;
use modem::psk::{PskDemod, PskParams};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let get = |k: &str, d: f64| {
        a.iter()
            .find_map(|s| {
                s.strip_prefix(&format!("{k}="))
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or(d)
    };
    let mut src = FileSource::open(&a[1], &FileOptions::default()).unwrap();
    let fs = src.info().sample_rate;
    let p = PskParams {
        rrc_beta: get("beta", 0.6),
        ..PskParams::V26B
    };
    let mut d = PskDemod::new(fs, p);
    d.set_gains(get("fll", 0.05), get("timing", 0.05));
    let mut down = Nco::new(-1800.0 / fs);
    let n = ((fs / 1800.0) as usize * 6) | 1;
    let mut lpf = Fir::new(&lowpass(n, get("lpf", 0.9) * 1800.0 / fs, Window::Hamming));
    let mut buf = SampleBuf::Real(Vec::new());
    let (mut soft, mut frames) = (Vec::new(), Vec::new());
    let mut nrzi = NrziDecoder::default();
    let mut h = HdlcDeframer::new();
    while src.read(16384, &mut buf).unwrap() > 0 {
        let SampleBuf::Real(x) = &buf else {
            unreachable!()
        };
        let c: Vec<_> = x
            .iter()
            .map(|&s| lpf.filter(down.next_sample() * s))
            .collect();
        soft.clear();
        d.process(&c, &mut soft);
        for &s in &soft {
            if let Some(f) = h.push_data_bit(nrzi.bit((s > 0.0) as u8)) {
                frames.push(f);
            }
        }
    }
    println!("{}", frames.len());
}
