//! Decode LoRa from a cs16 IQ file and compare symbols with an expected payload.
//! `lora_file <file.cs16> <rate> <offset Hz> <sf> <bw> <cr 1-4> [expected hex]`
use dsp::resample::MultiStageDecimator;
use dsp::{nco::Nco, C32};
use modem::lora::{LoraDemod, LoraParams};
use std::io::Read;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let rate: f64 = a[1].parse().unwrap();
    let off: f64 = a[2].parse().unwrap();
    let sf: u8 = a[3].parse().unwrap();
    let bw: f64 = a[4].parse().unwrap();
    let cr: u8 = a[5].parse().unwrap();
    let p = LoraParams {
        sf,
        bw,
        cr,
        ldro: framing::lora::ldro_auto(sf, bw),
        ..LoraParams::default()
    };
    let mut raw = Vec::new();
    std::fs::File::open(&a[0])
        .unwrap()
        .read_to_end(&mut raw)
        .unwrap();
    let mut x: Vec<C32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            C32::new(
                i16::from_le_bytes([c[0], c[1]]) as f32,
                i16::from_le_bytes([c[2], c[3]]) as f32,
            ) / 2048.0
        })
        .collect();
    Nco::new(-off / rate).mix(&mut x);
    let mut dec = MultiStageDecimator::design(rate, 4.0 * bw, 0.75 * bw, 60.0);
    let mut bb = Vec::new();
    dec.process(&x, &mut bb);
    let expect: Option<Vec<u16>> = a.get(6).map(|h| {
        let data: Vec<u8> = (0..h.len() / 2)
            .map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        p.coding().encode(&data)
    });
    // Re-run with full trace per packet.
    let mut d = LoraDemod::new(p.clone(), dec.out_rate());
    if let Some(rf) = std::env::var("RF").ok().and_then(|v| v.parse().ok()) {
        d.set_rf_freq(rf);
    }
    d.trace = Some(Vec::new());
    let mut out = Vec::new();
    let mut last = 0;
    for c in bb.chunks(8192) {
        d.process(c, &mut out);
        while last < out.len() {
            let f = &out[last];
            let t = d.trace.replace(Vec::new()).unwrap();
            let n = t.len();
            let tail = &t[..];
            let errs: Vec<usize> = expect
                .as_ref()
                .map(|e| {
                    tail.iter()
                        .zip(e)
                        .enumerate()
                        .filter(|(_, (a, b))| a.0 != **b)
                        .map(|(i, _)| i)
                        .collect()
                })
                .unwrap_or_default();
            println!(
                "packet len {} crc {:?} snr {:.1} cfo {:.0} syms {} errors at {:?}",
                f.payload.len(),
                f.crc_ok,
                f.snr_db,
                f.cfo_hz,
                n,
                errs
            );
            if !errs.is_empty() {
                for &i in errs.iter().take(12) {
                    let (b, pos, r, tau) = tail[i];
                    println!(
                        "  sym {i}: got {b} want {} pos {pos:.2} ratio {r:.0} tau {tau:.2}",
                        expect.as_ref().unwrap()[i]
                    );
                }
                let taus: Vec<String> = tail
                    .iter()
                    .step_by(20)
                    .map(|x| format!("{:.2}", x.3))
                    .collect();
                println!("  tau every 20: {}", taus.join(" "));
            }
            last += 1;
        }
    }
    println!("{:?}", d.stats);
}
