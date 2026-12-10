//! HDLC over NRZI: flag detection, bit (un)stuffing, FCS check.
//!
//! Bits are handled as `u8` values 0/1, one per element. "Line bits" are the NRZI-encoded bits
//! as they come off the demodulator; "data bits" are after NRZI decoding.

use crate::crc::{check_fcs, crc16_x25};
use crate::Frame;

const FLAG: u8 = 0x7E;
/// Smallest valid AX.25 frame: 2 addresses (14) + control (1) + FCS (2).
pub const MIN_FRAME_BYTES: usize = 17;
/// Largest frame accepted (AX.25 allows 256 info bytes; leave room for digipeaters / other uses).
pub const MAX_FRAME_BYTES: usize = 1024;

/// Receive side: line bits in, frames with valid FCS out. Frames failing the FCS are dropped
/// and counted.
#[derive(Debug, Default)]
pub struct HdlcDeframer {
    prev_line: u8,
    pattern: u8,
    ones: u32,
    in_frame: bool,
    bits: Vec<u8>,
    bit_index: u64,
    /// Frames passing the FCS.
    pub good: u64,
    /// Byte-aligned candidates that failed the FCS.
    pub bad_fcs: u64,
    /// Minimum-frame-length override (for non-AX.25 HDLC users).
    min_bytes: usize,
}

impl HdlcDeframer {
    pub fn new() -> Self {
        Self {
            min_bytes: MIN_FRAME_BYTES,
            bits: Vec::with_capacity(4096),
            ..Default::default()
        }
    }

    pub fn with_min_bytes(min_bytes: usize) -> Self {
        Self {
            min_bytes: min_bytes.max(3),
            ..Self::new()
        }
    }

    /// Push line bits; any completed good frames are appended to `out`.
    pub fn push(&mut self, line_bits: &[u8], out: &mut Vec<Frame>) {
        for &b in line_bits {
            if let Some(f) = self.push_bit(b) {
                out.push(f);
            }
        }
    }

    #[inline]
    pub fn push_bit(&mut self, line: u8) -> Option<Frame> {
        let line = line & 1;
        let bit = (line == self.prev_line) as u8;
        self.prev_line = line;
        self.bit_index += 1;
        self.push_data_bit(bit)
    }

    /// Push an already NRZI-decoded data bit.
    pub fn push_data_bit(&mut self, bit: u8) -> Option<Frame> {
        self.pattern = (self.pattern >> 1) | (bit << 7);
        let mut result = None;
        if self.pattern == FLAG {
            if self.in_frame {
                result = self.finish();
            }
            self.in_frame = true;
            self.bits.clear();
            self.ones = 0;
            return result;
        }
        if bit == 1 {
            self.ones += 1;
            if self.ones >= 7 {
                // Abort / idle: wait for the next flag.
                self.in_frame = false;
                self.bits.clear();
                return None;
            }
        } else {
            let stuffed = self.ones == 5;
            self.ones = 0;
            if stuffed {
                return None;
            }
        }
        if self.in_frame {
            self.bits.push(bit);
            if self.bits.len() > (MAX_FRAME_BYTES + 2) * 8 + 7 {
                self.in_frame = false;
                self.bits.clear();
            }
        }
        None
    }

    fn finish(&mut self) -> Option<Frame> {
        // The flag's first seven bits (0111111) were collected as data; drop them.
        if self.bits.len() < 7 {
            return None;
        }
        let n = self.bits.len() - 7;
        if !n.is_multiple_of(8) || n / 8 < self.min_bytes {
            return None;
        }
        let bytes: Vec<u8> = self.bits[..n]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0u8, |acc, (i, &b)| acc | (b << i))
            })
            .collect();
        if check_fcs(&bytes) {
            self.good += 1;
            let mut data = bytes;
            data.truncate(data.len() - 2);
            Some(Frame {
                data,
                end_bit: self.bit_index,
            })
        } else {
            self.bad_fcs += 1;
            None
        }
    }
}

/// Transmit side: frame bytes in, NRZI line bits out (FCS appended, stuffing applied).
#[derive(Debug, Default)]
pub struct HdlcEncoder {
    line: u8,
}

impl HdlcEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    fn put(&mut self, bit: u8, out: &mut Vec<u8>) {
        // NRZI: 0 = transition, 1 = no change.
        if bit == 0 {
            self.line ^= 1;
        }
        out.push(self.line);
    }

    fn flag(&mut self, out: &mut Vec<u8>) {
        for i in 0..8 {
            self.put((FLAG >> i) & 1, out);
        }
    }

    /// Encode one frame with `pre_flags` leading and `post_flags` trailing flags.
    pub fn encode(&mut self, data: &[u8], pre_flags: usize, post_flags: usize, out: &mut Vec<u8>) {
        for _ in 0..pre_flags.max(1) {
            self.flag(out);
        }
        let fcs = crc16_x25(data).to_le_bytes();
        let mut ones = 0;
        for &byte in data.iter().chain(fcs.iter()) {
            for i in 0..8 {
                let bit = (byte >> i) & 1;
                self.put(bit, out);
                if bit == 1 {
                    ones += 1;
                    if ones == 5 {
                        self.put(0, out);
                        ones = 0;
                    }
                } else {
                    ones = 0;
                }
            }
        }
        for _ in 0..post_flags.max(1) {
            self.flag(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 37 + 0xF8) as u8).collect()
    }

    #[test]
    fn roundtrip_many_frames() {
        let mut enc = HdlcEncoder::new();
        let mut bits = Vec::new();
        // Leading noise-ish idle.
        bits.extend([1, 0, 0, 1, 1, 1, 0, 1, 0, 0]);
        let frames: Vec<Vec<u8>> = [17, 30, 100, 256, 330]
            .iter()
            .map(|&n| sample_frame(n))
            .collect();
        for f in &frames {
            enc.encode(f, 4, 2, &mut bits);
        }
        let mut dec = HdlcDeframer::new();
        let mut out = Vec::new();
        dec.push(&bits, &mut out);
        let got: Vec<Vec<u8>> = out.into_iter().map(|f| f.data).collect();
        assert_eq!(got, frames);
        assert_eq!(dec.bad_fcs, 0);
    }

    #[test]
    fn all_ones_payload_is_stuffed() {
        let f = vec![0xFF; 40];
        let mut bits = Vec::new();
        HdlcEncoder::new().encode(&f, 1, 1, &mut bits);
        let mut out = Vec::new();
        HdlcDeframer::new().push(&bits, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, f);
    }

    #[test]
    fn corrupted_frame_dropped() {
        let f = sample_frame(50);
        let mut bits = Vec::new();
        HdlcEncoder::new().encode(&f, 2, 2, &mut bits);
        let mid = bits.len() / 2;
        bits[mid] ^= 1;
        let mut dec = HdlcDeframer::new();
        let mut out = Vec::new();
        dec.push(&bits, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn inverted_line_polarity_still_decodes() {
        let f = sample_frame(40);
        let mut bits = Vec::new();
        HdlcEncoder::new().encode(&f, 3, 1, &mut bits);
        let inv: Vec<u8> = bits.iter().map(|b| b ^ 1).collect();
        let mut out = Vec::new();
        HdlcDeframer::new().push(&inv, &mut out);
        assert_eq!(out.len(), 1);
    }
}
