//! Count AFSK 1200 frames decoded from an audio file (demodulator tuning aid).
//! usage: afsk_count FILE [key=value ...]  keys: pre, prelen, lpf, lpflen, att, dec, lin, sin
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use framing::hdlc::HdlcDeframer;
use modem::afsk::{AfskDemod, AfskParams, AfskTuning};
use modem::AudioDemodulator;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut t = AfskTuning::default();
    let mut p = AfskParams::BELL202;
    for kv in &args[2..] {
        let (k, v) = kv.split_once('=').expect("key=value");
        let f: f64 = v.parse().unwrap();
        match k {
            "pre" => t.prefilter_baud = f,
            "prelen" => t.prefilter_len_sym = f,
            "lpf" => t.lpf_baud = f,
            "rrc" => t.rrc_beta = f,
            "mark" => p.mark_hz = f,
            "space" => p.space_hz = f,
            "baud" => p.baud = f,
            "lpflen" => t.lpf_len_sym = f,
            "att" => t.agc_attack = f as f32,
            "dec" => t.agc_decay = f as f32,
            "lin" => t.pll_locked_inertia = f as f32,
            "sin" => t.pll_searching_inertia = f as f32,
            _ => panic!("unknown key {k}"),
        }
    }
    let mut src = FileSource::open(&args[1], &FileOptions::default()).unwrap();
    let fs = src.info().sample_rate;
    let mut demod = AfskDemod::with_tuning(fs, p, t);
    let mut deframer = HdlcDeframer::new();
    let mut buf = SampleBuf::Real(Vec::new());
    let (mut soft, mut hard, mut frames) = (Vec::new(), Vec::new(), Vec::new());
    let start = std::time::Instant::now();
    let mut total = 0usize;
    loop {
        let n = src.read(8192, &mut buf).unwrap();
        if n == 0 {
            break;
        }
        total += n;
        let SampleBuf::Real(a) = &buf else {
            unreachable!()
        };
        soft.clear();
        demod.process(a, &mut soft);
        hard.clear();
        hard.extend(soft.iter().map(|&b| modem::hard(b)));
        deframer.push(&hard, &mut frames);
    }
    let el = start.elapsed().as_secs_f64();
    println!(
        "{} frames ({} bad fcs) in {:.2}s, {:.0}x realtime",
        frames.len(),
        deframer.bad_fcs,
        el,
        total as f64 / fs / el
    );
}
