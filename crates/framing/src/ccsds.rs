//! CCSDS building blocks and the GomSpace NanoCom AX100 framings used by many cubesats.
//!
//! Bit-compatible with gr-satellites (D. Estévez, GPL-3.0-or-later), which these follow:
//! - CCSDS randomizer: h(x) = x⁸+x⁷+x⁵+x³+1, all-ones seed (sequence FF 48 0E C0 …).
//! - CCSDS Reed-Solomon (255,223), conventional basis (libfec `decode_rs_8`): gfpoly 0x187,
//!   first root 112, primitive 11, 32 parity bytes; shortened codewords are zero-padded in front.
//! - Golay (24,12) protecting the AX100 "ASM+Golay" length field.
//!
//! AX100 framings (bits MSB first; sync word 0x930B51DE, up to 4 bit errors, either polarity):
//! - **Mode 5 ("RS")**: G3RUH-scrambled stream (descramble first) · sync · length byte L ·
//!   RS codeword of L-1 bytes → payload of L-33 bytes.
//! - **Mode 6 ("ASM+Golay")**: sync · Golay(24,12) length field (len = bits 0-7, flags:
//!   0x100 Viterbi, 0x200 CCSDS scrambler, 0x400 RS) · len bytes.

use std::sync::OnceLock;

use crate::rs::ReedSolomon;
use crate::Frame;

pub const AX100_SYNC: u32 = 0x930B_51DE;

/// The 255-byte CCSDS pseudo-random sequence.
pub fn ccsds_sequence() -> &'static [u8; 255] {
    static SEQ: OnceLock<[u8; 255]> = OnceLock::new();
    SEQ.get_or_init(|| {
        let mut s: u8 = 0xFF;
        let mut out = [0u8; 255];
        for byte in out.iter_mut() {
            let mut b = 0u8;
            for _ in 0..8 {
                let o = s & 1;
                let fb = (s ^ (s >> 3) ^ (s >> 5) ^ (s >> 7)) & 1;
                s = (s >> 1) | (fb << 7);
                b = (b << 1) | o;
            }
            *byte = b;
        }
        out
    })
}

/// XOR `data` with the CCSDS sequence (self-inverse).
pub fn ccsds_randomize(data: &mut [u8]) {
    for (d, s) in data.iter_mut().zip(ccsds_sequence().iter().cycle()) {
        *d ^= s;
    }
}

fn ccsds_rs() -> &'static ReedSolomon {
    static RS: OnceLock<ReedSolomon> = OnceLock::new();
    RS.get_or_init(|| ReedSolomon::new(0x187, 112, 11, 32))
}

/// Decode a (shortened) CCSDS RS codeword in place (`cw.len()` = data + 32). Returns the
/// number of corrected bytes.
pub fn ccsds_rs_decode(cw: &mut [u8]) -> Option<usize> {
    let n = cw.len();
    if !(33..=255).contains(&n) {
        return None;
    }
    let pad = 255 - n;
    let mut block = [0u8; 255];
    block[pad..].copy_from_slice(cw);
    let fixed = ccsds_rs().decode(&mut block)?;
    if fixed.iter().any(|&p| p < pad) {
        return None;
    }
    cw.copy_from_slice(&block[pad..]);
    Some(fixed.len())
}

/// Append 32 CCSDS RS parity bytes to `data` (≤ 223 bytes).
pub fn ccsds_rs_encode(data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= 223);
    let mut block = vec![0u8; 223 - data.len()];
    block.extend_from_slice(data);
    let parity = ccsds_rs().encode(&block);
    let mut out = data.to_vec();
    out.extend(parity);
    out
}

// ── Golay (24,12) ───────────────────────────────────────────────────────

const GOLAY_H: [u32; 12] = [
    0x8008ed, 0x4001db, 0x2003b5, 0x100769, 0x80ed1, 0x40da3, 0x20b47, 0x1068f, 0x8d1d, 0x4a3b,
    0x2477, 0x1ffe,
];

fn golay_b(i: usize) -> u32 {
    GOLAY_H[i] & 0xfff
}

fn parity(x: u32) -> u32 {
    x.count_ones() & 1
}

pub fn golay24_encode(data12: u32) -> u32 {
    let r = data12 & 0xfff;
    let mut s = 0;
    for h in GOLAY_H {
        s = (s << 1) | parity(h & r);
    }
    ((s & 0xfff) << 12) | r
}

/// Correct up to 3 bit errors; returns (codeword, errors) or None.
pub fn golay24_decode(r: u32) -> Option<(u32, u32)> {
    let mut s = 0u32;
    for h in GOLAY_H {
        s = (s << 1) | parity(h & r);
    }
    let e = if s.count_ones() <= 3 {
        Some(s << 12)
    } else if let Some(i) = (0..12).find(|&i| (s ^ golay_b(i)).count_ones() <= 2) {
        Some(((s ^ golay_b(i)) << 12) | (1 << (11 - i)))
    } else {
        let mut q = 0u32;
        for i in 0..12 {
            q = (q << 1) | parity(golay_b(i) & s);
        }
        if q.count_ones() <= 3 {
            Some(q)
        } else {
            (0..12)
                .find(|&i| (q ^ golay_b(i)).count_ones() <= 2)
                .map(|i| (1 << (23 - i)) | (q ^ golay_b(i)))
        }
    }?;
    Some((r ^ e, e.count_ones()))
}

// ── AX100 ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ax100Mode {
    /// Mode 5: length byte + RS, on a G3RUH-scrambled stream.
    Rs,
    /// Mode 6: Golay-protected length field, optional CCSDS scrambler / RS.
    AsmGolay,
}

enum State {
    Hunting,
    Collect {
        inverted: bool,
        need: usize,
        buf: Vec<u8>,
        cur: u8,
        nbits: u8,
    },
}

/// AX100 receiver: bits (after G3RUH descrambling for mode 5) in, payloads out.
pub struct Ax100Deframer {
    mode: Ax100Mode,
    max_sync_errors: u32,
    shift: u32,
    state: State,
    bit_index: u64,
    pub good: u64,
    pub failed: u64,
    pub corrected: u64,
}

impl Ax100Deframer {
    pub fn new(mode: Ax100Mode) -> Self {
        Self {
            mode,
            max_sync_errors: 4,
            shift: 0,
            state: State::Hunting,
            bit_index: 0,
            good: 0,
            failed: 0,
            corrected: 0,
        }
    }

    pub fn push(&mut self, bits: &[u8], out: &mut Vec<Frame>) {
        for &b in bits {
            if let Some(f) = self.push_bit(b & 1) {
                out.push(f);
            }
        }
    }

    fn header_len(&self) -> usize {
        match self.mode {
            Ax100Mode::Rs => 1,
            Ax100Mode::AsmGolay => 3,
        }
    }

    pub fn push_bit(&mut self, bit: u8) -> Option<Frame> {
        self.bit_index += 1;
        let hl = self.header_len();
        let mode = self.mode;
        match &mut self.state {
            State::Hunting => {
                self.shift = (self.shift << 1) | bit as u32;
                let d = (self.shift ^ AX100_SYNC).count_ones();
                let inverted = if d <= self.max_sync_errors {
                    false
                } else if 32 - d <= self.max_sync_errors {
                    true
                } else {
                    return None;
                };
                let need = hl;
                self.state = State::Collect {
                    inverted,
                    need,
                    buf: Vec::with_capacity(260),
                    cur: 0,
                    nbits: 0,
                };
                None
            }
            State::Collect {
                inverted,
                need,
                buf,
                cur,
                nbits,
            } => {
                *cur = (*cur << 1) | (bit ^ *inverted as u8);
                *nbits += 1;
                if *nbits < 8 {
                    return None;
                }
                buf.push(*cur);
                *cur = 0;
                *nbits = 0;
                if buf.len() < *need {
                    return None;
                }
                // Header complete: learn the total length.
                if buf.len() == hl && *need == buf.len() {
                    match mode {
                        Ax100Mode::Rs => {
                            let l = buf[0] as usize;
                            if l < 34 {
                                self.state = State::Hunting;
                                return None;
                            }
                            *need = 1 + (l - 1);
                        }
                        Ax100Mode::AsmGolay => {
                            let field =
                                ((buf[0] as u32) << 16) | ((buf[1] as u32) << 8) | buf[2] as u32;
                            let Some((cw, _)) = golay24_decode(field) else {
                                self.failed += 1;
                                self.state = State::Hunting;
                                return None;
                            };
                            let len = (cw & 0xff) as usize;
                            if len == 0 || cw & 0x100 != 0 {
                                // Viterbi-coded frames are not supported yet.
                                self.failed += 1;
                                self.state = State::Hunting;
                                return None;
                            }
                            *need = 3 + len;
                        }
                    }
                    if buf.len() < *need {
                        return None;
                    }
                }
                let buf = std::mem::take(buf);
                self.state = State::Hunting;
                self.shift = 0;
                self.finish(buf)
            }
        }
    }

    fn finish(&mut self, buf: Vec<u8>) -> Option<Frame> {
        let payload = match self.mode {
            Ax100Mode::Rs => {
                let mut cw = buf[1..].to_vec();
                let c = ccsds_rs_decode(&mut cw)?;
                self.corrected += c as u64;
                cw.truncate(cw.len() - 32);
                cw
            }
            Ax100Mode::AsmGolay => {
                let field = ((buf[0] as u32) << 16) | ((buf[1] as u32) << 8) | buf[2] as u32;
                let (cw, _) = golay24_decode(field)?;
                let mut data = buf[3..].to_vec();
                if cw & 0x200 != 0 {
                    ccsds_randomize(&mut data);
                }
                if cw & 0x400 != 0 {
                    match ccsds_rs_decode(&mut data) {
                        Some(c) => self.corrected += c as u64,
                        None => {
                            self.failed += 1;
                            return None;
                        }
                    }
                    data.truncate(data.len() - 32);
                }
                data
            }
        };
        if payload.is_empty() {
            return None;
        }
        self.good += 1;
        Some(Frame {
            data: payload,
            end_bit: self.bit_index,
        })
    }
}

fn bytes_to_bits(bytes: &[u8], out: &mut Vec<u8>) {
    for &b in bytes {
        for i in (0..8).rev() {
            out.push((b >> i) & 1);
        }
    }
}

/// Encode an AX100 frame as bits (before any G3RUH scrambling for mode 5). Mode 6 uses the
/// common flags: CCSDS scrambler + RS.
pub fn ax100_encode(mode: Ax100Mode, payload: &[u8], preamble_bytes: usize) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > 223 {
        return None;
    }
    let mut bytes = vec![0xAAu8; preamble_bytes];
    bytes.extend(AX100_SYNC.to_be_bytes());
    let cw = ccsds_rs_encode(payload);
    match mode {
        Ax100Mode::Rs => {
            bytes.push((cw.len() + 1) as u8);
            bytes.extend(cw);
        }
        Ax100Mode::AsmGolay => {
            let field = golay24_encode(cw.len() as u32 | 0x200 | 0x400);
            bytes.extend(&field.to_be_bytes()[1..]);
            let mut data = cw;
            ccsds_randomize(&mut data);
            bytes.extend(data);
        }
    }
    let mut bits = Vec::new();
    bytes_to_bits(&bytes, &mut bits);
    Some(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn randomizer_sequence() {
        assert_eq!(
            &ccsds_sequence()[..8],
            &[0xFF, 0x48, 0x0E, 0xC0, 0x9A, 0x0D, 0x70, 0xBC]
        );
    }

    #[test]
    fn golay_corrects_three_errors() {
        for data in [0u32, 0x123, 0xABC, 0xFFF, 0x7A5] {
            let cw = golay24_encode(data);
            assert_eq!(golay24_decode(cw), Some((cw, 0)));
            for e in [0b1u32, 0b1001_0000_0000_0000_0001, 0x80_0402] {
                let (fixed, n) = golay24_decode(cw ^ e).unwrap();
                assert_eq!(fixed, cw, "data {data:x} err {e:x}");
                assert_eq!(n, e.count_ones());
            }
        }
    }

    #[test]
    fn ccsds_rs_shortened_roundtrip() {
        let data: Vec<u8> = (0..60u8).map(|i| i.wrapping_mul(37)).collect();
        let mut cw = ccsds_rs_encode(&data);
        for p in [0usize, 10, 40, 70, 91] {
            cw[p] ^= 0x5A;
        }
        assert_eq!(ccsds_rs_decode(&mut cw), Some(5));
        assert_eq!(&cw[..60], &data[..]);
    }

    #[test]
    fn ax100_both_modes_both_polarities() {
        for mode in [Ax100Mode::Rs, Ax100Mode::AsmGolay] {
            for inv in [false, true] {
                let payload = b"CSP telemetry from a GomSpace AX100".to_vec();
                let mut bits = vec![0, 1, 1];
                bits.extend(ax100_encode(mode, &payload, 8).unwrap());
                // A few bit errors in the payload are fixed by RS.
                for p in [120, 300, 555] {
                    bits[p] ^= 1;
                }
                if inv {
                    bits.iter_mut().for_each(|b| *b ^= 1);
                }
                let mut d = Ax100Deframer::new(mode);
                let mut out = Vec::new();
                d.push(&bits, &mut out);
                assert_eq!(out.len(), 1, "{mode:?} inv {inv}");
                assert_eq!(out[0].data, payload);
            }
        }
    }
}
