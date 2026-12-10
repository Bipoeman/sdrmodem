//! Micro-benchmark of the per-channel IQ front end at 2.4 MSPS.
use dsp::nco::Nco;
use dsp::resample::MultiStageDecimator;
use dsp::C32;
use std::time::Instant;

fn main() {
    let fs = 2_400_000.0;
    let n = 24_000_000; // 10 s
    let input: Vec<C32> = (0..n)
        .map(|i| C32::new((i as f32 * 0.001).sin(), (i as f32 * 0.0013).cos()))
        .collect();
    let mut nco = Nco::new(-0.1);
    let mut buf = input.clone();
    let t = Instant::now();
    for chunk in buf.chunks_mut(24_000) {
        nco.mix(chunk);
    }
    println!(
        "nco mix:   {:.1} ns/sample",
        t.elapsed().as_nanos() as f64 / n as f64
    );
    let mut dec = MultiStageDecimator::<C32>::design(fs, 22_000.0, 7_000.0, 60.0);
    let mut out = Vec::new();
    let t = Instant::now();
    for chunk in buf.chunks(24_000) {
        out.clear();
        dec.process(chunk, &mut out);
    }
    println!(
        "decimator: {:.1} ns/sample (factor {}, stages {:?})",
        t.elapsed().as_nanos() as f64 / n as f64,
        dec.factor(),
        dec.stage_info()
    );
    let t = Instant::now();
    let mut v = Vec::new();
    for chunk in input.chunks(24_000) {
        v.clear();
        v.extend_from_slice(chunk);
    }
    println!(
        "copy:      {:.1} ns/sample",
        t.elapsed().as_nanos() as f64 / n as f64
    );
}
