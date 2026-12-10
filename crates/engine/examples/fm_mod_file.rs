//! Make a test IQ recording: FM-modulate an audio file onto a carrier at `offset` Hz.
//! usage: fm_mod_file IN_AUDIO OUT.cu8 INTERP OFFSET_HZ DEV_HZ [SNR_DB]
//! Output rate = audio rate × INTERP, 8-bit unsigned IQ (RTL-SDR style).
use device::file::{FileOptions, FileSource};
use device::{SampleBuf, SampleSource};
use dsp::design::{lowpass, Window};
use dsp::resample::Interpolator;
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let interp: usize = a[3].parse().unwrap();
    let offset: f64 = a[4].parse().unwrap();
    let dev: f64 = a[5].parse().unwrap();
    let snr_db: Option<f64> = a.get(6).map(|s| s.parse().unwrap());
    let mut src = FileSource::open(&a[1], &FileOptions::default()).unwrap();
    let fs_in = src.info().sample_rate;
    let fs = fs_in * interp as f64;
    let mut up = Interpolator::<f32>::new(
        &lowpass(interp * 32 + 1, 0.45 / interp as f64, Window::Blackman),
        interp,
    );
    let mut out = std::io::BufWriter::new(std::fs::File::create(&a[2]).unwrap());
    let mut buf = SampleBuf::Real(Vec::new());
    let mut wide = Vec::new();
    let mut phase = 0.0f64;
    let mut rng: u64 = 0x1234_5678_9abc_def0;
    let mut gauss = || {
        // xorshift + Box-Muller
        let mut u = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng >> 11) as f64 / (1u64 << 53) as f64
        };
        let (u1, u2) = (u().max(1e-12), u());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    };
    let noise = snr_db
        .map(|s| 10f64.powf(-s / 20.0) / 2f64.sqrt())
        .unwrap_or(0.0);
    let amp = 0.5;
    while src.read(65536, &mut buf).unwrap() > 0 {
        let SampleBuf::Real(audio) = &buf else {
            unreachable!()
        };
        wide.clear();
        up.process(audio, &mut wide);
        let mut bytes = Vec::with_capacity(wide.len() * 2);
        for &x in &wide {
            phase = (phase + std::f64::consts::TAU * (offset + dev * x as f64) / fs)
                % std::f64::consts::TAU;
            let i = amp * (phase.cos() + noise * gauss());
            let q = amp * (phase.sin() + noise * gauss());
            bytes.push((i * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8);
            bytes.push((q * 127.5 + 127.5).round().clamp(0.0, 255.0) as u8);
        }
        out.write_all(&bytes).unwrap();
    }
    eprintln!("wrote {} at {} S/s", a[2], fs);
}
