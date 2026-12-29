//! Semtech SX127x / RFM9x (and SX1231-family) FSK packet-engine framing.
//!
//! On air (MSB first, no NRZI, no bit stuffing):
//! `preamble (0x55/0xAA…) | sync word (1–8 B) | [length] | [address] | payload | [CRC-16]`
//!
//! - Variable-length packets carry a length byte counting address + payload (not itself, not
//!   the CRC). Fixed-length packets have a configured length (address included).
//! - CRC covers length, address and payload. CCITT: poly 0x1021, init 0x1D0F, result inverted.
//!   IBM: poly 0x8005, init 0xFFFF.
//! - Optional PN9 whitening (x⁹+x⁵+1, seed 0x1FF) over everything after the sync word (length
//!   byte and CRC included); the CRC is computed on the un-whitened bytes. Measured on a real
//!   SX1278 (RegPacketConfig1 CrcWhiteningType): with the CCITT CRC each whitening byte is the
//!   TI CC1101 PN9 byte bit-reversed; with the IBM CRC ("alternate whitening") it is bits 8..1
//!   of the LFSR state instead of bits 7..0.

use crate::Frame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrcType {
    None,
    Ccitt,
    Ibm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthMode {
    /// First byte after the sync word is the length.
    Variable,
    /// Fixed number of bytes (address included).
    Fixed(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sx127xFormat {
    pub sync: Vec<u8>,
    /// Bit errors tolerated when matching the sync word.
    pub sync_errors: u32,
    pub length: LengthMode,
    pub address: bool,
    pub crc: CrcType,
    pub whitening: bool,
    /// Receive: alternating preamble bits required before the sync word (0 = off).
    pub preamble_bits: u32,
}

impl Default for Sx127xFormat {
    /// SX127x power-on defaults: 4-byte sync 0x01010101, variable length, CRC CCITT, no
    /// whitening, no address filtering.
    fn default() -> Self {
        Self {
            sync: vec![0x01; 4],
            sync_errors: 0,
            length: LengthMode::Variable,
            address: false,
            crc: CrcType::Ccitt,
            whitening: false,
            preamble_bits: 8,
        }
    }
}

/// CRC as computed by the SX127x packet engine.
pub fn crc(kind: CrcType, data: &[u8]) -> u16 {
    let (poly, init, xorout) = match kind {
        CrcType::Ccitt => (0x1021u16, 0x1D0Fu16, 0xFFFFu16),
        CrcType::Ibm => (0x8005, 0xFFFF, 0x0000),
        CrcType::None => return 0,
    };
    let mut c = init;
    for &b in data {
        c ^= (b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ poly
            } else {
                c << 1
            };
        }
    }
    c ^ xorout
}

/// PN9 whitening sequence generator (9-bit LFSR, the TI CC1101 sequence).
#[derive(Clone, Debug)]
pub struct Pn9 {
    state: u16,
    alternate: bool,
}

impl Default for Pn9 {
    fn default() -> Self {
        Self {
            state: 0x1FF,
            alternate: false,
        }
    }
}

impl Pn9 {
    /// The whitening an SX127x applies with this CRC type (CrcWhiteningType).
    pub fn for_crc(crc: CrcType) -> Self {
        Self {
            state: 0x1FF,
            alternate: crc == CrcType::Ibm,
        }
    }

    /// Raw CC1101 PN9 byte (LFSR bits 7..0), then step 8 times.
    fn step(&mut self) -> (u8, u8) {
        let lo = (self.state & 0xFF) as u8;
        let hi = ((self.state >> 1) & 0xFF) as u8;
        for _ in 0..8 {
            let bit = ((self.state >> 5) ^ self.state) & 1;
            self.state = (self.state >> 1) | (bit << 8);
        }
        (lo, hi)
    }

    /// TI CC1101 PN9 sequence (FF E1 1D 9A …).
    pub fn next_cc1101(&mut self) -> u8 {
        self.step().0
    }

    /// Next SX127x whitening byte.
    pub fn next_byte(&mut self) -> u8 {
        let (lo, hi) = self.step();
        if self.alternate {
            hi
        } else {
            lo.reverse_bits()
        }
    }
}

fn push_byte_bits(b: u8, out: &mut Vec<u8>) {
    for i in (0..8).rev() {
        out.push((b >> i) & 1);
    }
}

/// Build the on-air bit sequence for one packet (used for tests and, in P3, transmit).
/// `body` = address (if enabled) + payload.
pub fn encode(fmt: &Sx127xFormat, body: &[u8], preamble_bytes: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    if fmt.length == LengthMode::Variable {
        bytes.push(body.len() as u8);
    }
    bytes.extend_from_slice(body);
    if fmt.crc != CrcType::None {
        bytes.extend_from_slice(&crc(fmt.crc, &bytes).to_be_bytes());
    }
    if fmt.whitening {
        let mut pn = Pn9::for_crc(fmt.crc);
        bytes.iter_mut().for_each(|b| *b ^= pn.next_byte());
    }
    let mut bits = Vec::new();
    for _ in 0..preamble_bytes {
        push_byte_bits(0x55, &mut bits);
    }
    for &s in &fmt.sync {
        push_byte_bits(s, &mut bits);
    }
    for b in bytes {
        push_byte_bits(b, &mut bits);
    }
    bits
}

/// One packet being collected after a sync match.
struct Collector {
    bytes: Vec<u8>,
    cur: u8,
    nbits: u8,
    total: Option<usize>,
    pn9: Pn9,
}

/// At most this many overlapping candidates (false syncs on noise are common with short sync
/// words; a real packet must not be lost while a false one is still being collected).
const MAX_COLLECTORS: usize = 8;

/// Receive side: hard bits (1 per element, MSB-first stream) in, packets out. The frame data
/// is address + payload; packets failing the CRC are dropped and counted.
pub struct Sx127xDeframer {
    fmt: Sx127xFormat,
    sync_bits: u64,
    sync_mask: u64,
    sync_len: u32,
    /// Last 128 received bits.
    shift: u128,
    collectors: Vec<Collector>,
    bit_index: u64,
    pub good: u64,
    pub bad_crc: u64,
}

impl Sx127xDeframer {
    pub fn new(fmt: Sx127xFormat) -> Self {
        let n = fmt.sync.len().clamp(1, 8);
        let sync_bits = fmt.sync[..n].iter().fold(0u64, |a, &b| (a << 8) | b as u64);
        let sync_mask = if n == 8 {
            u64::MAX
        } else {
            (1u64 << (8 * n)) - 1
        };
        Self {
            fmt,
            sync_bits,
            sync_mask,
            sync_len: 8 * n as u32,
            shift: 0,
            collectors: Vec::new(),
            bit_index: 0,
            good: 0,
            bad_crc: 0,
        }
    }

    fn crc_len(&self) -> usize {
        if self.fmt.crc == CrcType::None {
            0
        } else {
            2
        }
    }

    pub fn push(&mut self, bits: &[u8], out: &mut Vec<Frame>) {
        for &b in bits {
            if let Some(f) = self.push_bit(b & 1) {
                out.push(f);
            }
        }
    }

    /// The `preamble_bits` before the sync word alternate (one error allowed).
    fn preamble_ok(&self) -> bool {
        let n = self.fmt.preamble_bits.min(128 - self.sync_len);
        if n < 2 {
            return true;
        }
        let pre = self.shift >> self.sync_len;
        let mask = (1u128 << (n - 1)) - 1;
        // Alternating bits: every adjacent pair differs.
        let same = !(pre ^ (pre >> 1)) & mask;
        same.count_ones() <= 1
    }

    pub fn push_bit(&mut self, bit: u8) -> Option<Frame> {
        self.bit_index += 1;
        self.shift = (self.shift << 1) | bit as u128;

        // Advance every candidate; the first complete valid packet wins.
        let mut done = None;
        let mut i = 0;
        while i < self.collectors.len() {
            let c = &mut self.collectors[i];
            c.cur = (c.cur << 1) | bit;
            c.nbits += 1;
            if c.nbits < 8 {
                i += 1;
                continue;
            }
            let mut byte = c.cur;
            c.cur = 0;
            c.nbits = 0;
            if self.fmt.whitening {
                byte ^= c.pn9.next_byte();
            }
            c.bytes.push(byte);
            if c.total.is_none() {
                // Length byte (variable mode).
                if byte == 0 {
                    self.collectors.remove(i);
                    continue;
                }
                c.total =
                    Some(1 + byte as usize + if self.fmt.crc == CrcType::None { 0 } else { 2 });
            }
            if Some(c.bytes.len()) != c.total {
                i += 1;
                continue;
            }
            let c = self.collectors.remove(i);
            if done.is_none() {
                if let Some(f) = self.finish(c.bytes) {
                    done = Some(f);
                }
            }
        }
        if done.is_some() {
            // Everything still open overlaps the packet just delivered.
            self.collectors.clear();
            return done;
        }

        let diff = ((self.shift as u64 ^ self.sync_bits) & self.sync_mask).count_ones();
        if diff <= self.fmt.sync_errors
            && self.bit_index >= self.sync_len as u64
            && self.preamble_ok()
            && self.collectors.len() < MAX_COLLECTORS
        {
            let total = match self.fmt.length {
                LengthMode::Fixed(n) => Some(n + self.crc_len()),
                LengthMode::Variable => None,
            };
            self.collectors.push(Collector {
                bytes: Vec::with_capacity(64),
                cur: 0,
                nbits: 0,
                total,
                pn9: Pn9::for_crc(self.fmt.crc),
            });
        }
        None
    }

    fn finish(&mut self, bytes: Vec<u8>) -> Option<Frame> {
        let crc_len = self.crc_len();
        let body_end = bytes.len() - crc_len;
        if crc_len == 2 {
            let got = u16::from_be_bytes([bytes[body_end], bytes[body_end + 1]]);
            if crc(self.fmt.crc, &bytes[..body_end]) != got {
                self.bad_crc += 1;
                return None;
            }
        }
        self.good += 1;
        let start = if self.fmt.length == LengthMode::Variable {
            1
        } else {
            0
        };
        Some(Frame {
            data: bytes[start..body_end].to_vec(),
            end_bit: self.bit_index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_check_values() {
        // SX CCITT = CRC-16/AUG-CCITT (0xE5CC) inverted; IBM = CRC-16/CMS.
        assert_eq!(crc(CrcType::Ccitt, b"123456789"), 0xE5CC ^ 0xFFFF);
        assert_eq!(crc(CrcType::Ibm, b"123456789"), 0xAEE7);
    }

    #[test]
    fn pn9_matches_cc1101_sequence() {
        let mut p = Pn9::default();
        let seq: Vec<u8> = (0..8).map(|_| p.next_cc1101()).collect();
        assert_eq!(seq, [0xFF, 0xE1, 0x1D, 0x9A, 0xED, 0x85, 0x33, 0x24]);
    }

    /// Bytes after the sync word, captured from a real SX1278 (Ra-02) sending zero payloads.
    fn sx1278_capture(fmt: &Sx127xFormat, body: &[u8]) -> Vec<u8> {
        let bits = encode(fmt, body, 0);
        let skip = fmt.sync.len() * 8;
        bits[skip..]
            .chunks(8)
            .map(|c| c.iter().fold(0u8, |a, &b| (a << 1) | b))
            .collect()
    }

    #[test]
    fn whitening_matches_real_sx1278() {
        let base = Sx127xFormat {
            sync: vec![0x2D, 0xD4],
            whitening: true,
            ..Default::default()
        };
        // Fixed 32, no CRC: the bare standard whitening sequence.
        let f = Sx127xFormat {
            length: LengthMode::Fixed(32),
            crc: CrcType::None,
            ..base.clone()
        };
        assert_eq!(
            sx1278_capture(&f, &[0; 32]),
            hex("ff87b859b7a1cc24575e4b9c0ee9ea502abeb41bb6b05df1e69ae345fd2c5318")
        );
        // Variable length: the length byte is whitened too.
        let f = Sx127xFormat {
            crc: CrcType::None,
            ..base.clone()
        };
        assert_eq!(
            sx1278_capture(&f, &[0; 31]),
            hex("e087b859b7a1cc24575e4b9c0ee9ea502abeb41bb6b05df1e69ae345fd2c5318")
        );
        // CCITT CRC (whitened with the standard sequence).
        let f = Sx127xFormat {
            length: LengthMode::Fixed(30),
            crc: CrcType::Ccitt,
            ..base.clone()
        };
        assert_eq!(
            sx1278_capture(&f, &[0; 30]),
            hex("ff87b859b7a1cc24575e4b9c0ee9ea502abeb41bb6b05df1e69ae345fd2c5dab")
        );
        // IBM CRC selects the alternate whitening.
        let f = Sx127xFormat {
            length: LengthMode::Fixed(30),
            crc: CrcType::Ibm,
            ..base
        };
        assert_eq!(
            sx1278_capture(&f, &[0; 30]),
            hex("fff00ecdf6c21912753de91cb8cb2b05aabe16ecb606ddc7b3ac63d15f1a1afe")
        );
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn roundtrip(fmt: Sx127xFormat, bodies: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut bits = vec![0, 1, 1, 0, 1]; // junk before
        for b in bodies {
            bits.extend(encode(&fmt, b, 5));
            bits.extend([1, 0, 0, 1, 0, 1, 1, 1]); // gap
        }
        let mut d = Sx127xDeframer::new(fmt);
        let mut out = Vec::new();
        d.push(&bits, &mut out);
        out.into_iter().map(|f| f.data).collect()
    }

    #[test]
    fn variable_length_ccitt() {
        let got = roundtrip(
            Sx127xFormat::default(),
            &[b"hello", b"world, longer payload here", &[0u8; 64]],
        );
        assert_eq!(
            got,
            vec![
                b"hello".to_vec(),
                b"world, longer payload here".to_vec(),
                vec![0u8; 64]
            ]
        );
    }

    #[test]
    fn fixed_whitened_ibm_with_address() {
        let fmt = Sx127xFormat {
            sync: vec![0x2D, 0xD4],
            length: LengthMode::Fixed(6),
            address: true,
            crc: CrcType::Ibm,
            whitening: true,
            ..Default::default()
        };
        let got = roundtrip(fmt, &[&[0x42, 1, 2, 3, 4, 5]]);
        assert_eq!(got, vec![vec![0x42, 1, 2, 3, 4, 5]]);
    }

    #[test]
    fn corrupted_crc_dropped_and_sync_errors_tolerated() {
        let fmt = Sx127xFormat {
            sync_errors: 1,
            ..Default::default()
        };
        let mut bits = encode(&fmt, b"payload", 4);
        // Flip one sync bit (tolerated) and one payload bit (CRC failure) in a second copy.
        let sync_start = 4 * 8;
        bits[sync_start + 3] ^= 1;
        let mut bad = encode(&fmt, b"payload", 4);
        let last = bad.len() - 30;
        bad[last] ^= 1;
        bits.extend(bad);
        let mut d = Sx127xDeframer::new(fmt);
        let mut out = Vec::new();
        d.push(&bits, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, b"payload");
        assert_eq!(d.bad_crc, 1);
    }

    #[test]
    fn no_crc_accepts_anything() {
        let fmt = Sx127xFormat {
            crc: CrcType::None,
            ..Default::default()
        };
        assert_eq!(roundtrip(fmt, &[b"abc"]), vec![b"abc".to_vec()]);
    }
}
