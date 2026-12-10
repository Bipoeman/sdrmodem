//! Count AX.25/G3RUH frames in a BPSK SSB-audio recording for given loop settings.
//! usage: psk_debug FILE CARRIER [costas=0.02] [fll=0.05] [timing=0.02] [beta=0.35]
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use dsp::design::{lowpass, Window};
use dsp::fir::Fir;
use dsp::nco::Nco;
use framing::hdlc::HdlcDeframer;
use framing::scrambler::{G3ruhDescrambler, NrziDecoder};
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
    let fc: f64 = a[2].parse().unwrap();
    let mut src = FileSource::open(&a[1], &FileOptions::default()).unwrap();
    let fs = src.info().sample_rate;
    let mut down = Nco::new(-fc / fs);
    let mut lpf = Fir::new(&lowpass(
        ((fs / fc) as usize * 6) | 1,
        0.9 * fc / fs,
        Window::Hamming,
    ));
    let diff = get("diff", 0.0) > 0.5;
    let mut d = PskDemod::new(
        fs,
        PskParams {
            rrc_beta: get("beta", 0.35),
            differential: diff,
            ..PskParams::bpsk(1200.0)
        },
    );
    d.set_gains(get("fll", 0.05), get("timing", 0.02));
    d.set_costas_bw(get("costas", 0.02));
    d.set_max_offset(get("maxoff", 360.0));
    let mut buf = SampleBuf::Real(Vec::new());
    let mut soft = Vec::new();
    while src.read(16384, &mut buf).unwrap() > 0 {
        let SampleBuf::Real(x) = &buf else {
            unreachable!()
        };
        let c: Vec<_> = x
            .iter()
            .map(|&s| lpf.filter(down.next_sample() * s))
            .collect();
        d.process(&c, &mut soft);
    }
    let (mut ds, mut nz, mut h) = (
        G3ruhDescrambler::default(),
        NrziDecoder::default(),
        HdlcDeframer::new(),
    );
    let mut n = 0;
    for &s in &soft {
        let b = ds.bit((s > 0.0) as u8);
        let b = if diff { 1 - b } else { nz.bit(b) };
        if h.push_data_bit(b).is_some() {
            n += 1;
        }
    }
    println!("{n} frames, {} bad, freq {:.1}", h.bad_fcs, d.freq_offset());
}
