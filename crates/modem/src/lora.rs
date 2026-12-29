//! LoRa chirp modulation and a streaming receiver (Semtech SX127x-compatible).
//!
//! Receiver outline: the input is resampled to `os × BW`; one-symbol windows are dechirped
//! and FFT'd. A run of windows with the same peak bin is a preamble. The window grid is then
//! re-aligned to the preamble, the sync word and the down-chirps (SFD) are located, and the
//! up-chirp and down-chirp peak positions give the integer carrier offset and timing (they
//! shift the up-chirp peak in the same direction and the down-chirp peak in opposite
//! directions). The fractional carrier offset comes from the phase advance between preamble
//! symbols. Payload symbols are then dechirped one by one with the carrier offset removed,
//! while a decision-directed loop follows the timing drift (sampling clock offset).

use std::sync::Arc;

use dsp::design::{lowpass, Window};
use dsp::resample::FracResampler;
use dsp::C32;
use framing::lora::{Header, LoraCoding};
use rustfft::{Fft, FftPlanner};

use std::f64::consts::PI;

/// Receiver / transmitter settings.
#[derive(Clone, Debug, PartialEq)]
pub struct LoraParams {
    pub sf: u8,
    /// Bandwidth in Hz.
    pub bw: f64,
    /// Coding rate 1..=4 (4/5..4/8). For explicit-header RX the header's value is used.
    pub cr: u8,
    pub crc: bool,
    pub implicit: bool,
    /// Payload length for implicit-header packets.
    pub implicit_len: usize,
    pub ldro: bool,
    /// Sync word (0x12 private networks, 0x34 LoRaWAN).
    pub sync_word: u8,
    /// Preamble length in symbols (TX; RX accepts any length ≥ 5).
    pub preamble: u16,
    /// Inverted IQ (downlink convention).
    pub invert_iq: bool,
}

impl Default for LoraParams {
    fn default() -> Self {
        Self {
            sf: 7,
            bw: 125_000.0,
            cr: 1,
            crc: true,
            implicit: false,
            implicit_len: 16,
            ldro: false,
            sync_word: 0x12,
            preamble: 8,
            invert_iq: false,
        }
    }
}

impl LoraParams {
    pub fn coding(&self) -> LoraCoding {
        LoraCoding {
            sf: self.sf,
            cr: self.cr,
            crc: self.crc,
            implicit: self.implicit,
            ldro: self.ldro,
        }
    }

    /// Chirp values of the two sync symbols.
    pub fn sync_symbols(&self) -> [u32; 2] {
        [
            ((self.sync_word >> 4) as u32) << 3,
            ((self.sync_word & 0xF) as u32) << 3,
        ]
    }

    /// Air time of a packet with `len` payload bytes, seconds.
    pub fn airtime(&self, len: usize) -> f64 {
        let ts = (1u32 << self.sf) as f64 / self.bw;
        (self.preamble as f64 + 4.25 + self.coding().symbols(len) as f64) * ts
    }
}

/// Synthesise packets at `rate` (any rate ≥ BW), shifted by `offset` Hz. Packets are separated
/// by `gap_s` of silence.
pub fn modulate(
    p: &LoraParams,
    payloads: &[Vec<u8>],
    rate: f64,
    offset: f64,
    gap_s: f64,
) -> Vec<C32> {
    let n = (1u32 << p.sf) as f64;
    let coding = p.coding();
    let [s1, s2] = p.sync_symbols();
    // Segments: (chirp id, down-chirp, length in chips); id < 0 = silence.
    let mut segs: Vec<(f64, bool, f64)> = Vec::new();
    for (i, pl) in payloads.iter().enumerate() {
        if i > 0 {
            segs.push((-1.0, false, gap_s * p.bw));
        }
        for _ in 0..p.preamble {
            segs.push((0.0, false, n));
        }
        segs.push((s1 as f64, false, n));
        segs.push((s2 as f64, false, n));
        segs.push((0.0, true, n));
        segs.push((0.0, true, n));
        segs.push((0.0, true, n / 4.0));
        for s in coding.encode(pl) {
            segs.push((s as f64, false, n));
        }
    }
    let total: f64 = segs.iter().map(|s| s.2).sum();
    let samples = (total * rate / p.bw).ceil() as usize;
    let mut out = Vec::with_capacity(samples);
    let sign = if p.invert_iq { -1.0 } else { 1.0 };
    let (mut phase, mut seg, mut seg_start) = (0.0f64, 0usize, 0.0f64);
    for i in 0..samples {
        // Continuous chip clock: symbol boundaries need not fall on samples.
        let chip = i as f64 * p.bw / rate;
        while seg + 1 < segs.len() && chip >= seg_start + segs[seg].2 {
            seg_start += segs[seg].2;
            seg += 1;
        }
        let (id, down, _) = segs[seg];
        let t = chip - seg_start;
        let ophase = 2.0 * PI * offset * i as f64 / rate;
        if id < 0.0 {
            out.push(C32::new(0.0, 0.0));
        } else {
            let ph = sign * phase + ophase;
            out.push(C32::new(ph.cos() as f32, ph.sin() as f32));
        }
        let f = if down {
            p.bw / 2.0 - p.bw / n * (t % n)
        } else {
            p.bw / n * ((id.max(0.0) + t) % n) - p.bw / 2.0
        };
        phase = (phase + 2.0 * PI * f / rate) % (2.0 * PI);
    }
    out
}

/// A received packet.
#[derive(Clone, Debug, PartialEq)]
pub struct LoraFrame {
    pub payload: Vec<u8>,
    /// `None` without payload CRC.
    pub crc_ok: Option<bool>,
    pub cr: u8,
    pub has_crc: bool,
    /// Carrier offset in Hz (relative to the channel frequency).
    pub cfo_hz: f64,
    /// Estimated SNR in the signal bandwidth, dB.
    pub snr_db: f64,
    /// Hamming-corrected codewords.
    pub corrected: u32,
    /// Index (input samples) of the end of the packet.
    pub end_sample: u64,
}

/// Receiver counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoraStats {
    pub preambles: u64,
    pub sync_fail: u64,
    pub header_fail: u64,
    pub crc_fail: u64,
    pub good: u64,
}

struct Peak {
    bin: usize,
    /// Interpolated position (bin + fraction).
    pos: f64,
    power: f32,
    /// Peak power over mean bin power.
    ratio: f32,
    /// FFT values at bin-1, bin, bin+1.
    near: [C32; 3],
}

enum State {
    Search {
        next: u64,
        hist: Vec<(u64, Peak)>,
    },
    Sync {
        next: u64,
        /// Up-chirp peak position expected on the re-aligned grid.
        up_ref: f64,
        frac_cfo: f64,
        wins: Vec<(u64, Peak, Peak)>,
        max_wins: usize,
        /// Index of the first down-chirp window, once seen (the next window is the second).
        first_down: Option<usize>,
    },
    Payload {
        /// Start of payload symbol 0 (resampled samples, fractional).
        start: f64,
        /// Timing correction accumulated by the tracking loop (samples).
        tau: f64,
        cfo: f64,
        syms: Vec<u16>,
        need: usize,
        header: Option<Header>,
        snr: Vec<f64>,
    },
}

/// Streaming LoRa receiver for complex baseband centred on the channel.
pub struct LoraDemod {
    p: LoraParams,
    n: usize,
    os: usize,
    /// Resampled samples per symbol.
    l: usize,
    in_rate: f64,
    resampler: FracResampler<C32>,
    rs_buf: Vec<C32>,
    buf: Vec<C32>,
    /// Absolute (resampled) index of buf[0].
    base: u64,
    state: State,
    up: Vec<C32>,
    down: Vec<C32>,
    fft: Arc<dyn Fft<f32>>,
    work: Vec<C32>,
    scratch: Vec<C32>,
    mix: Vec<C32>,
    /// Channel filters at os × BW: ±0.75 BW while the carrier offset is unknown, ±0.55 BW
    /// once it has been removed.
    lpf_wide: Vec<f32>,
    lpf_narrow: Vec<f32>,
    pub stats: LoraStats,
    last_cfo: f64,
    /// When set, every payload symbol is recorded here: (bin, interpolated position, peak
    /// ratio, timing correction in samples). For diagnostics.
    pub trace: Option<Vec<(u16, f64, f32, f64)>>,
    /// RF frequency of the channel: with it, the sampling-clock offset is predicted from the
    /// carrier offset (transmitters derive both from one crystal).
    rf_hz: Option<f64>,
}

/// Windows that must agree to declare a preamble.
const PREAMBLE_WINDOWS: usize = 4;

impl LoraDemod {
    /// `in_rate`: sample rate of the complex baseband passed to [`process`](Self::process).
    pub fn new(p: LoraParams, in_rate: f64) -> Self {
        let n = 1usize << p.sf;
        let os = ((in_rate / p.bw).floor() as usize).clamp(1, 4);
        let l = n * os;
        let up: Vec<C32> = (0..n)
            .map(|k| {
                let k = k as f64;
                let ph = 2.0 * PI * (k * k / (2.0 * n as f64) - k / 2.0);
                C32::new(ph.cos() as f32, ph.sin() as f32)
            })
            .collect();
        let down = up.iter().map(|c| c.conj()).collect();
        let fft = FftPlanner::new().plan_fft_forward(n);
        let scratch = vec![C32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let lpf = |fc: f64| -> Vec<f32> {
            if os == 1 {
                vec![1.0]
            } else {
                lowpass(16 * os + 1, fc / os as f64, Window::kaiser_for_atten(50.0))
            }
        };
        let (lpf_wide, lpf_narrow) = (lpf(0.75), lpf(0.55));
        Self {
            mix: Vec::new(),
            lpf_wide,
            lpf_narrow,
            resampler: FracResampler::new(in_rate, os as f64 * p.bw),
            in_rate,
            p,
            n,
            os,
            l,
            rs_buf: Vec::new(),
            buf: Vec::new(),
            base: 0,
            state: State::Search {
                next: 0,
                hist: Vec::new(),
            },
            up,
            down,
            fft,
            work: vec![C32::new(0.0, 0.0); n],
            scratch,
            stats: LoraStats::default(),
            last_cfo: 0.0,
            trace: None,
            rf_hz: None,
        }
    }

    /// RF frequency of the channel in Hz (enables clock-drift prediction).
    pub fn set_rf_freq(&mut self, hz: f64) {
        self.rf_hz = (hz > 1e6).then_some(hz);
    }

    /// Relative transmitter clock offset implied by the last carrier offset.
    fn clock_offset(&self) -> f64 {
        self.rf_hz.map(|f| self.last_cfo / f).unwrap_or(0.0)
    }

    pub fn params(&self) -> &LoraParams {
        &self.p
    }

    /// A packet is being received.
    pub fn busy(&self) -> bool {
        !matches!(self.state, State::Search { .. })
    }

    /// Carrier offset of the last packet, Hz.
    pub fn freq_offset(&self) -> f64 {
        self.last_cfo
    }

    fn rate(&self) -> f64 {
        self.os as f64 * self.p.bw
    }

    /// Dechirp the window starting at absolute sample `start` with `reference`, rotating by
    /// `-cfo` bins (phase referenced to `t0`). Returns the peak. `start` must be in the buffer.
    fn window(&mut self, start: u64, down: bool, cfo: f64, t0: f64) -> Peak {
        // Channel filter + decimation by `os` at the chip instants, after removing `cfo`:
        // without it the noise of the whole resampled band would fold into the dechirp.
        let taps = if cfo != 0.0 {
            &self.lpf_narrow
        } else {
            &self.lpf_wide
        };
        let h = taps.len() / 2;
        let off = (start - self.base) as usize - h;
        let span = &self.buf[off..off + self.l + 2 * h];
        let mut mix = std::mem::take(&mut self.mix);
        mix.clear();
        if cfo != 0.0 {
            let w = -2.0 * PI * cfo / (self.n * self.os) as f64;
            let p0 = w * ((start - h as u64) as f64 - t0);
            let (mut re, mut im) = (p0.cos(), p0.sin());
            let (sr, si) = (w.cos(), w.sin());
            for &x in span {
                mix.push(x * C32::new(re as f32, im as f32));
                (re, im) = (re * sr - im * si, re * si + im * sr);
            }
        } else {
            mix.extend_from_slice(span);
        }
        let reference = if down { &self.down } else { &self.up };
        for k in 0..self.n {
            let c = k * self.os;
            let mut acc = C32::new(0.0, 0.0);
            for (t, &tap) in taps.iter().enumerate() {
                acc += mix[c + t] * tap;
            }
            self.work[k] = acc * reference[k].conj();
        }
        self.mix = mix;
        self.fft
            .process_with_scratch(&mut self.work, &mut self.scratch);
        let mut best = (0usize, 0.0f32);
        let mut total = 0.0f32;
        for (k, v) in self.work.iter().enumerate() {
            let pw = v.norm_sqr();
            total += pw;
            if pw > best.1 {
                best = (k, pw);
            }
        }
        let n = self.n;
        let (k, pw) = best;
        let xm = self.work[(k + n - 1) % n];
        let x0 = self.work[k];
        let xp = self.work[(k + 1) % n];
        // Jacobsen estimator.
        let den = x0 * 2.0 - xm - xp;
        let frac = if den.norm_sqr() > 0.0 {
            ((xm - xp) / den).re.clamp(-0.5, 0.5) as f64
        } else {
            0.0
        };
        let mean = (total - pw).max(1e-30) / (n - 1) as f32;
        Peak {
            bin: k,
            pos: k as f64 + frac,
            power: pw,
            ratio: pw / mean,
            near: [xm, x0, xp],
        }
    }

    fn signed(&self, x: f64) -> f64 {
        let n = self.n as f64;
        (x + n / 2.0).rem_euclid(n) - n / 2.0
    }

    /// Feed complex baseband at `in_rate`.
    pub fn process(&mut self, input: &[C32], out: &mut Vec<LoraFrame>) {
        self.rs_buf.clear();
        if self.p.invert_iq {
            let conj: Vec<C32> = input.iter().map(|c| c.conj()).collect();
            self.resampler.process(&conj, &mut self.rs_buf);
        } else {
            self.resampler.process(input, &mut self.rs_buf);
        }
        self.buf.extend_from_slice(&self.rs_buf);
        while self.step(out) {}
        // Keep one symbol of history before the oldest position still needed.
        let keep_from = match &self.state {
            State::Search { next, .. } => next.saturating_sub(2 * self.l as u64),
            // The fine-timing step looks back at the preamble.
            State::Sync { next, .. } => next.saturating_sub(8 * self.l as u64),
            State::Payload {
                start, tau, syms, ..
            } => ((*start + *tau) as u64 + (syms.len() * self.l) as u64)
                .saturating_sub(2 * self.l as u64),
        };
        if keep_from > self.base {
            let d = ((keep_from - self.base) as usize).min(self.buf.len());
            self.buf.drain(..d);
            self.base += d as u64;
        }
    }

    fn have(&self, start: u64) -> bool {
        let h = (self.lpf_wide.len() / 2) as u64;
        start >= self.base + h && start + self.l as u64 + h <= self.base + self.buf.len() as u64
    }

    /// One state-machine step; false when more input is needed.
    fn step(&mut self, out: &mut Vec<LoraFrame>) -> bool {
        let n = self.n;
        let os = self.os;
        let l = self.l as u64;
        match std::mem::replace(
            &mut self.state,
            State::Search {
                next: 0,
                hist: Vec::new(),
            },
        ) {
            State::Search { next, mut hist } => {
                let next = next.max(self.base + (self.lpf_wide.len() / 2) as u64);
                if !self.have(next) {
                    self.state = State::Search { next, hist };
                    return false;
                }
                let pk = self.window(next, false, 0.0, 0.0);
                hist.push((next, pk));
                if hist.len() > PREAMBLE_WINDOWS {
                    hist.remove(0);
                }
                let k_last = hist.last().unwrap().1.bin as i64;
                let agree = hist.len() == PREAMBLE_WINDOWS
                    && hist.iter().all(|(_, p)| {
                        let d = (p.bin as i64 - k_last).rem_euclid(n as i64);
                        (d <= 1 || d >= n as i64 - 1) && p.ratio > 4.0
                    });
                if !agree {
                    self.state = State::Search {
                        next: next + l,
                        hist,
                    };
                    return true;
                }
                self.stats.preambles += 1;
                // Fractional CFO from the phase advance between windows at the same bin.
                let mut acc = C32::new(0.0, 0.0);
                for i in 1..hist.len() {
                    acc += self.window_value(&hist[i].1, k_last as usize)
                        * self.window_value(&hist[i - 1].1, k_last as usize).conj();
                }
                let frac_cfo = acc.arg() as f64 / (2.0 * PI);
                // Mean interpolated peak position (relative to the last bin).
                let mut pos = 0.0;
                for (_, p) in &hist {
                    pos += self.signed(p.pos - k_last as f64);
                }
                let k0 = k_last as f64 + pos / hist.len() as f64;
                // Shift the grid so the preamble peak moves to bin 0.
                let shift_chips = (n as f64 - k0).rem_euclid(n as f64);
                let shift = (shift_chips * os as f64).round() as u64;
                let up_ref = self.signed(k0 + shift as f64 / os as f64);
                self.state = State::Sync {
                    next: next + l + shift,
                    up_ref,
                    frac_cfo,
                    wins: Vec::new(),
                    max_wins: self.p.preamble as usize + 6,
                    first_down: None,
                };
                true
            }
            State::Sync {
                next,
                up_ref,
                frac_cfo,
                mut wins,
                max_wins,
                first_down,
            } => {
                if !self.have(next) {
                    self.state = State::Sync {
                        next,
                        up_ref,
                        frac_cfo,
                        wins,
                        max_wins,
                        first_down,
                    };
                    return false;
                }
                let u = self.window(next, false, 0.0, 0.0);
                let d = self.window(next, true, 0.0, 0.0);
                // Candidate down-chirp; confirmed by the next window peaking at the same bin.
                let is_down = d.power > u.power && d.ratio > 3.5;
                wins.push((next, u, d));
                let restart = State::Search {
                    next: next + l,
                    hist: Vec::new(),
                };
                let j_now = wins.len() - 1;
                let Some(j) = first_down else {
                    if is_down && wins.len() > 2 {
                        // Wait for the second down-chirp window.
                        self.state = State::Sync {
                            next: next + l,
                            up_ref,
                            frac_cfo,
                            wins,
                            max_wins,
                            first_down: Some(j_now),
                        };
                    } else if wins.len() >= max_wins {
                        self.stats.sync_fail += 1;
                        self.state = restart;
                    } else {
                        self.state = State::Sync {
                            next: next + l,
                            up_ref,
                            frac_cfo,
                            wins,
                            max_wins,
                            first_down: None,
                        };
                    }
                    return true;
                };
                // Window j+1 lies entirely inside the 2.25 down-chirps; window j may overlap
                // the second sync symbol. Average them when they agree.
                let d1 = self.signed(wins[j].2.pos);
                let d2 = self.signed(wins[j + 1].2.pos);
                if self.signed(d2 - d1).abs() > 1.5 {
                    // Not confirmed: maybe window j+1 starts the down-chirps.
                    let again = is_down && j + 1 >= 2;
                    if wins.len() >= max_wins {
                        self.stats.sync_fail += 1;
                        self.state = restart;
                    } else {
                        self.state = State::Sync {
                            next: next + l,
                            up_ref,
                            frac_cfo,
                            wins,
                            max_wins,
                            first_down: again.then_some(j + 1),
                        };
                    }
                    return true;
                }
                let down_pos = d1 + self.signed(d2 - d1) / 2.0;
                let coarse = (up_ref + down_pos) / 2.0;
                let cfo = (coarse - frac_cfo).round() + frac_cfo;
                let delta = up_ref - cfo;
                let mut down_start = wins[j].0 as f64 - delta * os as f64;
                // Fine timing: with the carrier offset removed, a preamble window aligned to
                // the symbol boundary peaks exactly at bin 0; the residual is the timing error
                // (the fold sits at the window edge, so the estimate is unbiased).
                for _ in 0..2 {
                    let mut acc = 0.0;
                    let mut cnt = 0;
                    for m in 1..=3u64 {
                        let b = down_start - ((2 + m) * l) as f64;
                        let bs = b.round();
                        if bs < self.base as f64 || !self.have(bs as u64) {
                            continue;
                        }
                        let pk = self.window(bs as u64, false, cfo, bs);
                        let pos = self.signed(pk.pos);
                        if pos.abs() <= 1.5 {
                            acc += (bs - pos * os as f64) - b;
                            cnt += 1;
                        }
                    }
                    if cnt > 0 {
                        down_start += acc / cnt as f64;
                    }
                }
                // Sync word on the aligned, carrier-corrected grid.
                let [s1, s2] = self.p.sync_symbols();
                let mut sync_ok = true;
                for (m, want) in [(2u64, s1), (1, s2)] {
                    let bs = (down_start - (m * l) as f64).round();
                    if bs < self.base as f64 || !self.have(bs as u64) {
                        sync_ok = false;
                        break;
                    }
                    let pk = self.window(bs as u64, false, cfo, bs);
                    if self.signed(pk.pos - want as f64).abs() > 2.0 {
                        sync_ok = false;
                    }
                }
                if !sync_ok {
                    self.stats.sync_fail += 1;
                    self.state = State::Search {
                        next: wins[j].0 + l,
                        hist: Vec::new(),
                    };
                    return true;
                }
                let start = down_start + 2.25 * l as f64;
                self.last_cfo = cfo * self.p.bw / n as f64;
                let need = if self.p.implicit {
                    self.p.coding().symbols(self.p.implicit_len)
                } else {
                    8
                };
                self.state = State::Payload {
                    start,
                    tau: 0.0,
                    cfo,
                    syms: Vec::new(),
                    need,
                    header: None,
                    snr: Vec::new(),
                };
                true
            }
            State::Payload {
                start,
                mut tau,
                cfo,
                mut syms,
                mut need,
                mut header,
                mut snr,
            } => {
                // A fast transmitter clock makes its symbols short.
                let at = start + tau + (syms.len() * self.l) as f64 * (1.0 - self.clock_offset());
                let s = at.round().max(0.0) as u64;
                if !self.have(s) {
                    self.state = State::Payload {
                        start,
                        tau,
                        cfo,
                        syms,
                        need,
                        header,
                        snr,
                    };
                    return false;
                }
                let pk = self.window(s, false, cfo, start);
                // Timing loop: a peak right of its ideal position means the window starts
                // late. Reduced-rate symbols (header block, LDRO) sit on a grid of 4 bins, so
                // their error includes whole-chip drift; full-rate ones only show the fraction.
                let reduced = syms.len() < 8 || self.p.ldro;
                let (e, gain) = if reduced {
                    let ideal = 4.0 * ((pk.pos - 1.0) / 4.0).round() + 1.0;
                    (self.signed(pk.pos - ideal), 0.1)
                } else {
                    // Near ±0.5 the decision itself is ambiguous: don't steer on it.
                    let e = pk.pos - pk.bin as f64;
                    (e, if e.abs() < 0.4 { 0.02 } else { 0.0 })
                };
                tau -= gain * e * os as f64;
                if let Some(t) = &mut self.trace {
                    t.push((pk.bin as u16, pk.pos, pk.ratio, tau));
                }
                let noise = (pk.power / pk.ratio) as f64;
                snr.push((pk.power as f64 - noise).max(0.0) / (noise * n as f64));
                syms.push(pk.bin as u16);
                let coding = self.p.coding();
                if header.is_none() && !self.p.implicit && syms.len() == 8 {
                    match coding.header(&syms) {
                        Some(h) => {
                            header = Some(h);
                            let c = LoraCoding {
                                cr: h.cr,
                                crc: h.crc,
                                ..coding
                            };
                            need = c.symbols(h.len);
                        }
                        None => {
                            self.stats.header_fail += 1;
                            self.state = State::Search {
                                next: s + l,
                                hist: Vec::new(),
                            };
                            return true;
                        }
                    }
                }
                if syms.len() < need {
                    self.state = State::Payload {
                        start,
                        tau,
                        cfo,
                        syms,
                        need,
                        header,
                        snr,
                    };
                    return true;
                }
                let (c, len) = match header {
                    Some(h) => (
                        LoraCoding {
                            cr: h.cr,
                            crc: h.crc,
                            ..coding
                        },
                        h.len,
                    ),
                    None => (coding, self.p.implicit_len),
                };
                let end = s + l;
                if let Some(d) = c.decode(&syms, len) {
                    match d.crc_ok {
                        Some(false) => self.stats.crc_fail += 1,
                        _ => self.stats.good += 1,
                    }
                    let m = snr.iter().sum::<f64>() / snr.len().max(1) as f64;
                    out.push(LoraFrame {
                        payload: d.payload,
                        crc_ok: d.crc_ok,
                        cr: c.cr,
                        has_crc: c.crc,
                        cfo_hz: self.last_cfo,
                        snr_db: 10.0 * m.max(1e-6).log10(),
                        corrected: d.corrected,
                        end_sample: (end as f64 * self.in_rate / self.rate()) as u64,
                    });
                }
                self.state = State::Search {
                    next: end,
                    hist: Vec::new(),
                };
                true
            }
        }
    }

    /// FFT value of a search window at bin `k` (within one bin of its peak).
    fn window_value(&self, p: &Peak, k: usize) -> C32 {
        let d = (k + self.n - p.bin) % self.n;
        match d {
            0 => p.near[1],
            1 => p.near[2],
            _ => p.near[0],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(x: &mut [C32], sigma: f32, seed: u64) {
        let mut s = seed;
        let mut u = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64 / (1u64 << 53) as f64).max(1e-300)
        };
        for v in x {
            let r = (-2.0 * u().ln()).sqrt() as f32 * sigma / std::f32::consts::SQRT_2;
            let t = 2.0 * std::f32::consts::PI * u() as f32;
            *v += C32::new(r * t.cos(), r * t.sin());
        }
    }

    fn run(
        p: &LoraParams,
        rate: f64,
        cfo: f64,
        ppm: f64,
        snr_db: f32,
        pls: &[Vec<u8>],
    ) -> Vec<LoraFrame> {
        // Transmit at a slightly different clock: modulate at rate*(1+ppm) and read at rate.
        let mut sig = vec![C32::new(0.0, 0.0); (0.01 * rate) as usize];
        sig.extend(modulate(p, pls, rate * (1.0 + ppm * 1e-6), cfo, 0.02));
        sig.extend(vec![C32::new(0.0, 0.0); (0.05 * rate) as usize]);
        // Signal power 1; noise in BW → sigma² = (rate/bw) / snr.
        let snr = 10f32.powf(snr_db / 10.0);
        let sigma = ((rate / p.bw) as f32 / snr).sqrt();
        noise(&mut sig, sigma, 0x1234_5678 ^ p.sf as u64);
        let mut d = LoraDemod::new(p.clone(), rate);
        // The simulated clock offset corresponds to `cfo` at this RF frequency.
        if ppm != 0.0 {
            d.set_rf_freq(cfo / (ppm * 1e-6));
        }
        let mut out = Vec::new();
        for c in sig.chunks(4096) {
            d.process(c, &mut out);
        }
        out
    }

    fn payloads(k: usize) -> Vec<Vec<u8>> {
        (0..k)
            .map(|i| format!("LoRa test packet {i}").into_bytes())
            .collect()
    }

    #[test]
    fn clean_roundtrip_all_sf() {
        for sf in 7..=12u8 {
            let p = LoraParams {
                sf,
                ldro: framing::lora::ldro_auto(sf, 125_000.0),
                ..LoraParams::default()
            };
            let pls = payloads(2);
            let got = run(&p, 600_000.0, 3_000.0, 0.0, 20.0, &pls);
            assert_eq!(got.len(), 2, "sf {sf}: {got:?}");
            for (g, w) in got.iter().zip(&pls) {
                assert_eq!(&g.payload, w, "sf {sf}");
                assert_eq!(g.crc_ok, Some(true));
                assert!(
                    (g.cfo_hz - 3_000.0).abs() < 50.0,
                    "sf {sf}: cfo {}",
                    g.cfo_hz
                );
            }
        }
    }

    #[test]
    fn coding_rates_implicit_invert_sf6() {
        for cr in 1..=4u8 {
            let p = LoraParams {
                sf: 8,
                cr,
                ..LoraParams::default()
            };
            let got = run(&p, 500_000.0, -7_000.0, 0.0, 10.0, &payloads(1));
            assert_eq!(got.len(), 1, "cr {cr}");
            assert_eq!(got[0].cr, cr);
        }
        let pls = vec![b"implicit!".to_vec()];
        let p = LoraParams {
            sf: 6,
            implicit: true,
            implicit_len: 9,
            invert_iq: true,
            bw: 250_000.0,
            ..LoraParams::default()
        };
        let got = run(&p, 1_000_000.0, 10_000.0, 0.0, 15.0, &pls);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].payload, pls[0]);
    }

    #[test]
    fn low_snr_and_clock_offset() {
        // SF9 decodes around -12 dB SNR on real chips; check a margin above that, with a
        // 20 ppm clock offset between TX and RX and a carrier offset.
        let p = LoraParams {
            sf: 9,
            ..LoraParams::default()
        };
        let pls = payloads(5);
        let got = run(&p, 500_000.0, 11_000.0, 20.0, -8.0, &pls);
        let ok = got.iter().filter(|f| f.crc_ok == Some(true)).count();
        assert!(ok >= 4, "{ok}/5");
        // SF12 with LDRO and a long packet: timing drift matters.
        let p = LoraParams {
            sf: 12,
            ldro: true,
            ..LoraParams::default()
        };
        let pls = vec![vec![0xA5u8; 60]];
        let got = run(&p, 500_000.0, -5_000.0, 25.0, 0.0, &pls);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].crc_ok, Some(true));
    }

    /// `LORA_SWEEP=1 cargo test --release -p sdrmodem-modem lora::tests::sweep -- --nocapture`
    #[test]
    fn sweep() {
        if std::env::var("LORA_SWEEP").is_err() {
            return;
        }
        for sf in [7u8, 9, 12] {
            for snr in [-20.0f32, -17.0, -14.0, -11.0, -8.0, -5.0] {
                let p = LoraParams {
                    sf,
                    ldro: framing::lora::ldro_auto(sf, 125_000.0),
                    ..LoraParams::default()
                };
                let k = if sf == 12 { 6 } else { 20 };
                let pls = payloads(k);
                let mut d = LoraDemod::new(p.clone(), 500_000.0);
                let mut sig = vec![C32::new(0.0, 0.0); 5000];
                sig.extend(modulate(&p, &pls, 500_000.0 * (1.0 + 10e-6), 4_000.0, 0.02));
                sig.extend(vec![C32::new(0.0, 0.0); 50_000]);
                let sigma = ((500_000.0 / p.bw) as f32 / 10f32.powf(snr / 10.0)).sqrt();
                noise(&mut sig, sigma, 7 + sf as u64 + snr.to_bits() as u64);
                let mut out = Vec::new();
                for c in sig.chunks(4096) {
                    d.process(c, &mut out);
                }
                let ok = out.iter().filter(|f| f.crc_ok == Some(true)).count();
                eprintln!("sf {sf} snr {snr:>5}: {ok}/{k}  {:?}", d.stats);
            }
        }
    }

    #[test]
    fn noise_only_gives_nothing() {
        let p = LoraParams::default();
        let mut sig = vec![C32::new(0.0, 0.0); 3_000_000];
        noise(&mut sig, 1.0, 99);
        let mut d = LoraDemod::new(p, 500_000.0);
        let mut out = Vec::new();
        for c in sig.chunks(8192) {
            d.process(c, &mut out);
        }
        assert!(out.is_empty(), "{out:?}");
    }
}
