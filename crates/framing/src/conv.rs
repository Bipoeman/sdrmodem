//! CCSDS convolutional code (K=7, r=1/2) with a soft-decision Viterbi decoder, and the
//! "CCSDS Concatenated" deframer (convolutional + ASM 0x1ACFFC1D + randomizer + RS).
//!
//! Follows gr-satellites / libfec conventions (GPL-3.0-or-later sources):
//! encoder state `sr = (sr << 1 | bit) & 0x7f`, generators 79 (0o171 reversed) and 109
//! (0o133 reversed); CCSDS inverts the second output; NASA-DSN swaps the two outputs.
//! Both generators have odd weight, so a polarity-inverted stream decodes to complemented
//! data — handled by matching the inverted sync word.

// Index loops mirror the reference (libfec / gr-satellites) code for easy comparison.
#![allow(clippy::needless_range_loop)]

use std::sync::OnceLock;

use crate::ccsds::{ccsds_randomize, ccsds_rs_decode};
use crate::Frame;

const POLY_A: u32 = 79;
const POLY_B: u32 = 109;
pub const CCSDS_ASM: u32 = 0x1ACF_FC1D;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvCode {
    /// Symbols (G1, !G2).
    Ccsds,
    /// Symbols (!G2, G1).
    NasaDsn,
}

fn parity(x: u32) -> u8 {
    (x.count_ones() & 1) as u8
}

/// Expected (first, second) output symbols for state transition into `sr` (7-bit register).
fn outputs(code: ConvCode, sr: u32) -> (u8, u8) {
    let a = parity(sr & POLY_A);
    let b = parity(sr & POLY_B) ^ 1;
    match code {
        ConvCode::Ccsds => (a, b),
        ConvCode::NasaDsn => (b, a),
    }
}

/// Encode bits (0/1) → symbols (0/1), two per input bit.
pub fn conv_encode(code: ConvCode, bits: &[u8]) -> Vec<u8> {
    let mut sr = 0u32;
    let mut out = Vec::with_capacity(bits.len() * 2);
    for &b in bits {
        sr = ((sr << 1) | (b & 1) as u32) & 0x7f;
        let (x, y) = outputs(code, sr);
        out.push(x);
        out.push(y);
    }
    out
}

const TRACEBACK: usize = 96;

/// Streaming soft-decision Viterbi decoder. Input: soft symbols (positive = 1), in pairs.
pub struct Viterbi {
    code: ConvCode,
    metrics: [f32; 64],
    /// Decision bits per step (bit s = which predecessor won for state s).
    history: Vec<u64>,
    pending: Option<f32>,
    steps: u64,
    table: [(u8, u8); 128],
}

impl Viterbi {
    pub fn new(code: ConvCode) -> Self {
        let mut table = [(0, 0); 128];
        for (sr, t) in table.iter_mut().enumerate() {
            *t = outputs(code, sr as u32);
        }
        Self {
            code,
            metrics: [0.0; 64],
            history: Vec::with_capacity(4 * TRACEBACK),
            pending: None,
            steps: 0,
            table,
        }
    }

    pub fn code(&self) -> ConvCode {
        self.code
    }

    /// Push soft symbols; decoded bits (delayed by the traceback depth) are appended to `out`.
    pub fn push(&mut self, soft: &[f32], out: &mut Vec<u8>) {
        for &s in soft {
            match self.pending.take() {
                None => self.pending = Some(s),
                Some(s0) => self.step(s0, s, out),
            }
        }
    }

    fn step(&mut self, s0: f32, s1: f32, out: &mut Vec<u8>) {
        let mut next = [f32::MIN; 64];
        let mut dec = 0u64;
        // State = last 6 input bits; new state ns = ((s << 1) | b) & 63, register sr = (s << 1) | b.
        for ns in 0..64usize {
            let b = (ns & 1) as u32;
            let mut best = f32::MIN;
            let mut choice = 0u64;
            for hi in 0..2usize {
                let s = (ns >> 1) | (hi << 5);
                let sr = ((s as u32) << 1 | b) & 0x7f;
                let (e0, e1) = self.table[sr as usize];
                let bm = if e0 == 1 { s0 } else { -s0 } + if e1 == 1 { s1 } else { -s1 };
                let m = self.metrics[s] + bm;
                if m > best {
                    best = m;
                    choice = hi as u64;
                }
            }
            next[ns] = best;
            dec |= choice << ns;
        }
        // Normalise.
        let max = next.iter().copied().fold(f32::MIN, f32::max);
        for m in next.iter_mut() {
            *m -= max;
        }
        self.metrics = next;
        self.history.push(dec);
        self.steps += 1;
        if self.history.len() > TRACEBACK {
            // Trace back from the best state and emit the oldest bit.
            let mut s = (0..64)
                .max_by(|&a, &b| self.metrics[a].total_cmp(&self.metrics[b]))
                .unwrap();
            let n = self.history.len();
            for k in (1..n).rev() {
                let hi = ((self.history[k] >> s) & 1) as usize;
                s = (s >> 1) | (hi << 5);
            }
            out.push((s & 1) as u8);
            self.history.remove(0);
        }
    }
}

// ── Dual basis (CCSDS) ──────────────────────────────────────────────────

/// (conventional → dual, dual → conventional), libfec's Tal tables.
fn tal_tables() -> &'static ([u8; 256], [u8; 256]) {
    static T: OnceLock<([u8; 256], [u8; 256])> = OnceLock::new();
    T.get_or_init(|| {
        const TAL: [u8; 8] = [0x8d, 0xef, 0xec, 0x86, 0xfa, 0x99, 0xaf, 0x7b];
        let mut taltab = [0u8; 256];
        let mut tal1tab = [0u8; 256];
        for i in 0..256usize {
            let mut v = 0u8;
            for j in 0..8 {
                for k in 0..8 {
                    if i & (1 << k) != 0 {
                        v ^= TAL[7 - k] & (1 << j);
                    }
                }
            }
            taltab[i] = v;
            tal1tab[v as usize] = i as u8;
        }
        (taltab, tal1tab)
    })
}

/// Dual-basis CCSDS RS decode in place.
pub fn ccsds_rs_decode_dual(cw: &mut [u8]) -> Option<usize> {
    let (taltab, tal1tab) = tal_tables();
    let mut conv: Vec<u8> = cw.iter().map(|&b| tal1tab[b as usize]).collect();
    let n = ccsds_rs_decode(&mut conv)?;
    for (d, c) in cw.iter_mut().zip(conv) {
        *d = taltab[c as usize];
    }
    Some(n)
}

/// Dual-basis CCSDS RS encode.
pub fn ccsds_rs_encode_dual(data: &[u8]) -> Vec<u8> {
    let (taltab, tal1tab) = tal_tables();
    let conv: Vec<u8> = data.iter().map(|&b| tal1tab[b as usize]).collect();
    crate::ccsds::ccsds_rs_encode(&conv)
        .iter()
        .map(|&b| taltab[b as usize])
        .collect()
}

// ── CCSDS Concatenated deframer ─────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct ConcatParams {
    pub code: ConvCode,
    /// Data bytes per frame (before RS parity).
    pub frame_size: usize,
    pub dual_basis: bool,
    /// Differential precoding (decode after Viterbi).
    pub differential: bool,
    pub scrambler: bool,
    pub rs: bool,
    /// RS interleaving depth.
    pub interleave: usize,
}

impl Default for ConcatParams {
    fn default() -> Self {
        Self {
            code: ConvCode::Ccsds,
            frame_size: 223,
            dual_basis: true,
            differential: false,
            scrambler: true,
            rs: true,
            interleave: 1,
        }
    }
}

struct Branch {
    viterbi: Viterbi,
    prev_bit: u8,
    shift: u32,
    collecting: Option<(bool, Vec<u8>, u8, u8)>,
    bits: Vec<u8>,
}

/// Soft symbols in, frames out. Two Viterbi branches cover both symbol-pair alignments.
pub struct ConcatDeframer {
    p: ConcatParams,
    branches: [Branch; 2],
    started: bool,
    pub good: u64,
    pub failed: u64,
    pub corrected: u64,
}

impl ConcatDeframer {
    pub fn new(p: ConcatParams) -> Self {
        let b = || Branch {
            viterbi: Viterbi::new(p.code),
            prev_bit: 0,
            shift: 0,
            collecting: None,
            bits: Vec::new(),
        };
        Self {
            branches: [b(), b()],
            p,
            started: false,
            good: 0,
            failed: 0,
            corrected: 0,
        }
    }

    fn frame_bytes(&self) -> usize {
        self.p.frame_size + if self.p.rs { 32 * self.p.interleave } else { 0 }
    }

    pub fn push(&mut self, soft: &[f32], out: &mut Vec<Frame>) {
        // Branch 1 lags by one symbol (other pair alignment).
        if !self.started && !soft.is_empty() {
            self.branches[1].viterbi.push(&[0.0], &mut Vec::new());
            self.started = true;
        }
        let need = self.frame_bytes();
        for bi in 0..2 {
            let mut bits = std::mem::take(&mut self.branches[bi].bits);
            bits.clear();
            self.branches[bi].viterbi.push(soft, &mut bits);
            for &b in &bits {
                let br = &mut self.branches[bi];
                let b = if self.p.differential {
                    let d = b ^ br.prev_bit;
                    br.prev_bit = b;
                    d
                } else {
                    b
                };
                match &mut br.collecting {
                    None => {
                        br.shift = (br.shift << 1) | b as u32;
                        let d = (br.shift ^ CCSDS_ASM).count_ones();
                        if d <= 4 {
                            br.collecting = Some((false, Vec::with_capacity(need), 0, 0));
                        } else if 32 - d <= 4 {
                            br.collecting = Some((true, Vec::with_capacity(need), 0, 0));
                        }
                    }
                    Some((inv, buf, cur, n)) => {
                        *cur = (*cur << 1) | (b ^ *inv as u8);
                        *n += 1;
                        if *n == 8 {
                            buf.push(*cur);
                            *cur = 0;
                            *n = 0;
                            if buf.len() == need {
                                let frame = std::mem::take(buf);
                                br.collecting = None;
                                br.shift = 0;
                                if let Some(f) = self.finish_frame(frame) {
                                    out.push(f);
                                }
                            }
                        }
                    }
                }
            }
            self.branches[bi].bits = bits;
        }
    }

    fn finish_frame(&mut self, mut frame: Vec<u8>) -> Option<Frame> {
        if self.p.scrambler {
            ccsds_randomize(&mut frame);
        }
        if self.p.rs {
            let depth = self.p.interleave.max(1);
            let total = frame.len();
            let mut corrected = 0;
            for j in 0..depth {
                let mut cw: Vec<u8> = (j..total).step_by(depth).map(|k| frame[k]).collect();
                let r = if self.p.dual_basis {
                    ccsds_rs_decode_dual(&mut cw)
                } else {
                    ccsds_rs_decode(&mut cw)
                };
                match r {
                    Some(c) => corrected += c,
                    None => {
                        self.failed += 1;
                        return None;
                    }
                }
                for (i, k) in (j..total).step_by(depth).enumerate() {
                    frame[k] = cw[i];
                }
            }
            self.corrected += corrected as u64;
            frame.truncate(self.p.frame_size);
        }
        self.good += 1;
        Some(Frame {
            data: frame,
            end_bit: 0,
        })
    }
}

/// Build a CCSDS concatenated transmission (symbols 0/1) for `data` (= frame_size bytes).
pub fn concat_encode(p: &ConcatParams, data: &[u8], preamble_bits: usize) -> Vec<u8> {
    let mut frame = if p.rs {
        if p.dual_basis {
            ccsds_rs_encode_dual(data)
        } else {
            crate::ccsds::ccsds_rs_encode(data)
        }
    } else {
        data.to_vec()
    };
    if p.scrambler {
        ccsds_randomize(&mut frame);
    }
    let mut bits: Vec<u8> = (0..preamble_bits).map(|i| (i & 1) as u8).collect();
    for b in CCSDS_ASM.to_be_bytes().iter().chain(frame.iter()) {
        for i in (0..8).rev() {
            bits.push((b >> i) & 1);
        }
    }
    bits.extend([0u8; 2 * TRACEBACK]); // flush the decoder's traceback
    if p.differential {
        let mut prev = 0;
        for b in bits.iter_mut() {
            prev ^= *b;
            *b = prev;
        }
    }
    conv_encode(p.code, &bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn soft(symbols: &[u8], flip_every: usize) -> Vec<f32> {
        symbols
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let v = if s == 1 { 1.0 } else { -1.0 };
                if flip_every > 0 && i % flip_every == 7 {
                    -v * 0.5
                } else {
                    v
                }
            })
            .collect()
    }

    #[test]
    fn viterbi_corrects_errors() {
        for code in [ConvCode::Ccsds, ConvCode::NasaDsn] {
            let bits: Vec<u8> = (0..2000u32)
                .map(|i| (i.wrapping_mul(2_654_435_761) >> 15) as u8 & 1)
                .collect();
            let sym = conv_encode(code, &bits);
            let mut v = Viterbi::new(code);
            let mut out = Vec::new();
            v.push(&soft(&sym, 23), &mut out);
            assert!(out.len() > 1800);
            let errs = out.iter().zip(&bits).filter(|(a, b)| a != b).count();
            assert_eq!(errs, 0, "{code:?}");
        }
    }

    #[test]
    fn dual_basis_roundtrip() {
        let data: Vec<u8> = (0..223u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut cw = ccsds_rs_encode_dual(&data);
        cw[5] ^= 0x33;
        cw[200] ^= 0x01;
        assert_eq!(ccsds_rs_decode_dual(&mut cw), Some(2));
        assert_eq!(&cw[..223], &data[..]);
    }

    #[test]
    fn concatenated_roundtrip_all_variants() {
        for (code, dual, diff, odd, inv) in [
            (ConvCode::Ccsds, true, false, false, false),
            (ConvCode::NasaDsn, true, false, true, false),
            (ConvCode::Ccsds, false, true, false, true),
            (ConvCode::Ccsds, true, false, true, true),
        ] {
            let p = ConcatParams {
                code,
                dual_basis: dual,
                differential: diff,
                frame_size: 114,
                ..Default::default()
            };
            let data: Vec<u8> = (0..114u32).map(|i| (i * 31 + 5) as u8).collect();
            let sym = concat_encode(&p, &data, 200);
            let mut s = soft(&sym, 41);
            if odd {
                s.insert(0, 0.3); // other symbol-pair alignment
            }
            if inv {
                s.iter_mut().for_each(|x| *x = -*x);
            }
            let mut d = ConcatDeframer::new(p.clone());
            let mut out = Vec::new();
            d.push(&s, &mut out);
            assert!(
                !out.is_empty(),
                "{code:?} dual {dual} diff {diff} odd {odd} inv {inv}"
            );
            assert_eq!(out[0].data, data);
        }
    }
}
