//! FX.25: Reed-Solomon forward error correction wrapped around AX.25 HDLC frames.
//!
//! Layout and algorithm follow Dire Wolf (WB2OSZ, GPL-2.0-or-later) for interoperability:
//! on air (LSB first, then NRZI like plain AX.25):
//! `correlation tag (64 bit) | data block (k bytes: flag, stuffed frame + FCS, flag, flag fill) | check bytes`.
//! The RS codeword is `data | zero fill | check` (255 bytes), gfpoly 0x11d, fcr 1, prim 1.
//! The receiver sees the same data bits as the HDLC deframer (after NRZI / descrambling).

// Index loops mirror the reference (Karn / Dire Wolf) code for easy comparison.
#![allow(clippy::needless_range_loop)]

use std::sync::OnceLock;

use crate::crc::{check_fcs, crc16_x25};
use crate::rs::ReedSolomon;
use crate::Frame;

struct Tag {
    value: u64,
    /// Data bytes sent on air.
    k_radio: usize,
    nroots: usize,
}

/// Correlation tags 0x01..=0x0B (index 0 unused).
const TAGS: [Tag; 12] = [
    Tag {
        value: 0x566E_D271_7946_107E,
        k_radio: 0,
        nroots: 0,
    },
    Tag {
        value: 0xB74D_B7DF_8A53_2F3E,
        k_radio: 239,
        nroots: 16,
    },
    Tag {
        value: 0x26FF_60A6_00CC_8FDE,
        k_radio: 128,
        nroots: 16,
    },
    Tag {
        value: 0xC7DC_0508_F3D9_B09E,
        k_radio: 64,
        nroots: 16,
    },
    Tag {
        value: 0x8F05_6EB4_3696_60EE,
        k_radio: 32,
        nroots: 16,
    },
    Tag {
        value: 0x6E26_0B1A_C583_5FAE,
        k_radio: 223,
        nroots: 32,
    },
    Tag {
        value: 0xFF94_DC63_4F1C_FF4E,
        k_radio: 128,
        nroots: 32,
    },
    Tag {
        value: 0x1EB7_B9CD_BC09_C00E,
        k_radio: 64,
        nroots: 32,
    },
    Tag {
        value: 0xDBF8_69BD_2DBB_1776,
        k_radio: 32,
        nroots: 32,
    },
    Tag {
        value: 0x3ADB_0C13_DEAE_2836,
        k_radio: 191,
        nroots: 64,
    },
    Tag {
        value: 0xAB69_DB6A_5431_88D6,
        k_radio: 128,
        nroots: 64,
    },
    Tag {
        value: 0x4A4A_BEC4_A724_B796,
        k_radio: 64,
        nroots: 64,
    },
];

/// Tag bits allowed to differ for a match (tags are ≥ 32 bits apart).
const CLOSE_ENOUGH: u32 = 8;

fn codec(nroots: usize) -> &'static ReedSolomon {
    static C: OnceLock<[ReedSolomon; 3]> = OnceLock::new();
    let c = C.get_or_init(|| {
        [
            ReedSolomon::new(0x11d, 1, 1, 16),
            ReedSolomon::new(0x11d, 1, 1, 32),
            ReedSolomon::new(0x11d, 1, 1, 64),
        ]
    });
    match nroots {
        16 => &c[0],
        32 => &c[1],
        _ => &c[2],
    }
}

fn find_tag(accum: u64) -> Option<usize> {
    (1..TAGS.len()).find(|&i| (accum ^ TAGS[i].value).count_ones() <= CLOSE_ENOUGH)
}

/// HDLC-stuff a frame (FCS appended) into a flag-delimited, flag-padded block.
/// Returns the block and the number of bytes actually used.
fn stuff(frame: &[u8], out_len: usize) -> Option<(Vec<u8>, usize)> {
    let mut f = frame.to_vec();
    f.extend_from_slice(&crc16_x25(frame).to_le_bytes());
    let mut bits: Vec<u8> = Vec::with_capacity(out_len * 8);
    let flag = |bits: &mut Vec<u8>| (0..8).for_each(|i| bits.push((0x7Eu8 >> i) & 1));
    flag(&mut bits);
    let mut ones = 0;
    for &byte in &f {
        for i in 0..8 {
            let b = (byte >> i) & 1;
            bits.push(b);
            if b == 1 {
                ones += 1;
                if ones == 5 {
                    bits.push(0);
                    ones = 0;
                }
            } else {
                ones = 0;
            }
        }
    }
    flag(&mut bits);
    let used = bits.len().div_ceil(8);
    // Fill with rotating flag pattern, as Dire Wolf does.
    let mut i = 0;
    while bits.len() < out_len * 8 {
        bits.push((0x7Eu8 >> (i % 8)) & 1);
        i += 1;
    }
    if bits.len() > out_len * 8 {
        return None;
    }
    let bytes = bits
        .chunks(8)
        .map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | (b << i)))
        .collect();
    Some((bytes, used))
}

/// Pick the shortest format with `nroots` check bytes that fits `dlen` data bytes.
fn pick_tag(nroots: usize, dlen: usize) -> Option<usize> {
    (1..TAGS.len())
        .rev()
        .find(|&i| TAGS[i].nroots == nroots && dlen <= TAGS[i].k_radio)
}

/// Encode an AX.25 frame (no FCS) as FX.25 data bits (before NRZI): tag, data, check.
/// `nroots` = 16, 32 or 64.
pub fn encode(frame: &[u8], nroots: usize) -> Option<Vec<u8>> {
    let (_, used) = stuff(frame, 239)?;
    let t = pick_tag(nroots, used)?;
    let tag = &TAGS[t];
    let (data, _) = stuff(frame, tag.k_radio)?;
    let mut rs_data = data.clone();
    rs_data.resize(255 - tag.nroots, 0);
    let check = codec(tag.nroots).encode(&rs_data);
    let mut bits = Vec::new();
    for i in 0..64 {
        bits.push(((tag.value >> i) & 1) as u8);
    }
    for &byte in data.iter().chain(check.iter()) {
        for i in 0..8 {
            bits.push((byte >> i) & 1);
        }
    }
    Some(bits)
}

/// Remove HDLC stuffing from the data block: returns frame + FCS bytes.
fn unstuff(block: &[u8]) -> Option<Vec<u8>> {
    if block.first() != Some(&0x7E) {
        return None;
    }
    let start = block.iter().position(|&b| b != 0x7E)?;
    let mut pat: u8 = 0;
    let mut acc: u8 = 0;
    let mut nbits = 0;
    let mut out = Vec::new();
    for &byte in &block[start..] {
        for i in 0..8 {
            let b = (byte >> i) & 1;
            pat = (pat >> 1) | (b << 7);
            if pat == 0xFE {
                return None; // seven ones
            }
            if b == 1 {
                acc = (acc >> 1) | 0x80;
            } else {
                if pat == 0x7E {
                    return (nbits == 7).then_some(out);
                }
                if (pat >> 2) == 0x1F {
                    continue; // stuffed zero
                }
                acc >>= 1;
            }
            nbits += 1;
            if nbits == 8 {
                nbits = 0;
                out.push(acc);
            }
        }
    }
    None
}

enum State {
    Tag,
    Data {
        tag: usize,
        block: Vec<u8>,
        byte: u8,
        nbits: u8,
    },
}

/// FX.25 receiver: data bits in (same stream as HDLC), corrected AX.25 frames out.
pub struct Fx25Receiver {
    accum: u64,
    state: State,
    bit_index: u64,
    pub good: u64,
    pub corrected_bytes: u64,
    pub failed: u64,
}

impl Default for Fx25Receiver {
    fn default() -> Self {
        Self::new()
    }
}

impl Fx25Receiver {
    pub fn new() -> Self {
        Self {
            accum: 0,
            state: State::Tag,
            bit_index: 0,
            good: 0,
            corrected_bytes: 0,
            failed: 0,
        }
    }

    /// True while a codeblock is being received (used for de-duplication timing).
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Data { .. })
    }

    pub fn push(&mut self, data_bits: &[u8], out: &mut Vec<Frame>) {
        for &b in data_bits {
            if let Some(f) = self.push_bit(b) {
                out.push(f);
            }
        }
    }

    pub fn push_bit(&mut self, bit: u8) -> Option<Frame> {
        self.bit_index += 1;
        match &mut self.state {
            State::Tag => {
                self.accum >>= 1;
                if bit & 1 == 1 {
                    self.accum |= 1 << 63;
                }
                if let Some(t) = find_tag(self.accum) {
                    let n = TAGS[t].k_radio + TAGS[t].nroots;
                    self.state = State::Data {
                        tag: t,
                        block: Vec::with_capacity(n),
                        byte: 0,
                        nbits: 0,
                    };
                }
                None
            }
            State::Data {
                tag,
                block,
                byte,
                nbits,
            } => {
                if bit & 1 == 1 {
                    *byte |= 1 << *nbits;
                }
                *nbits += 1;
                if *nbits < 8 {
                    return None;
                }
                block.push(*byte);
                *byte = 0;
                *nbits = 0;
                let t = &TAGS[*tag];
                if block.len() < t.k_radio + t.nroots {
                    return None;
                }
                let t = *tag;
                let block = std::mem::take(block);
                self.state = State::Tag;
                self.accum = 0;
                self.process(t, block)
            }
        }
    }

    fn process(&mut self, t: usize, block: Vec<u8>) -> Option<Frame> {
        let tag = &TAGS[t];
        let mut cw = vec![0u8; 255];
        cw[..tag.k_radio].copy_from_slice(&block[..tag.k_radio]);
        cw[255 - tag.nroots..].copy_from_slice(&block[tag.k_radio..]);
        let Some(fixed) = codec(tag.nroots).decode(&mut cw) else {
            self.failed += 1;
            return None;
        };
        // A "correction" inside the zero fill means the decoder was fooled.
        if fixed
            .iter()
            .any(|&p| p >= tag.k_radio && p < 255 - tag.nroots)
        {
            self.failed += 1;
            return None;
        }
        let frame = unstuff(&cw[..tag.k_radio])?;
        if frame.len() < 17 || !check_fcs(&frame) {
            self.failed += 1;
            return None;
        }
        self.good += 1;
        self.corrected_bytes += fixed.len() as u64;
        Some(Frame {
            data: frame[..frame.len() - 2].to_vec(),
            end_bit: self.bit_index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax25::build_ui;

    #[test]
    fn tags_are_32_bits_apart() {
        for i in 0..TAGS.len() {
            for j in 0..TAGS.len() {
                let d = (TAGS[i].value ^ TAGS[j].value).count_ones();
                assert_eq!(d, if i == j { 0 } else { 32 });
            }
        }
    }

    #[test]
    fn roundtrip_all_sizes_with_errors() {
        for nroots in [16, 32, 64] {
            for len in [20usize, 50, 100, 180] {
                let info: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
                let frame = build_ui("N0CALL", "APRS", &["WIDE1-1"], &info);
                let Some(mut bits) = encode(&frame, nroots) else {
                    assert!(len > 150, "{nroots}/{len} should fit");
                    continue;
                };
                // Corrupt a few whole bytes after the tag (within correction capacity).
                for k in 0..(nroots / 4) {
                    let p = 64 + 8 * (3 + k * 2);
                    for b in &mut bits[p..p + 8] {
                        *b ^= 1;
                    }
                }
                // Plus 3 tag bit errors.
                for p in [1, 20, 40] {
                    bits[p] ^= 1;
                }
                let mut rx = Fx25Receiver::new();
                let mut out = Vec::new();
                rx.push(&[0, 1, 1, 0, 1], &mut out);
                rx.push(&bits, &mut out);
                assert_eq!(out.len(), 1, "nroots {nroots} len {len}");
                assert_eq!(out[0].data, frame);
                assert!(rx.corrected_bytes > 0);
            }
        }
    }
}
