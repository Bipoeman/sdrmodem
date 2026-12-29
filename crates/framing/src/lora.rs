//! LoRa (Semtech SX127x) PHY coding, between payload bytes and chirp symbols.
//!
//! Transmit order: whitening (payload only) → nibbles (low first; CRC appended un-whitened) →
//! Hamming FEC → diagonal interleaving → Gray decoding → +1. The first block always carries
//! the explicit header (if any) at coding rate 4/8 and "reduced rate" (sf-2 bits per symbol);
//! with low-data-rate optimisation every block is reduced rate.
//!
//! The bit-level conventions follow the reverse-engineering of Tapparel et al. (gr-lora_sdr)
//! and were verified against a real SX1278.

/// Coding parameters of one LoRa transmission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoraCoding {
    /// Spreading factor 6..=12.
    pub sf: u8,
    /// Coding rate 1..=4 (4/5 .. 4/8).
    pub cr: u8,
    /// Payload CRC present.
    pub crc: bool,
    /// Implicit header (no header block; length, CR and CRC known in advance).
    pub implicit: bool,
    /// Low-data-rate optimisation: every block uses sf-2 bits per symbol.
    pub ldro: bool,
}

/// Explicit-header contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub len: usize,
    pub cr: u8,
    pub crc: bool,
}

/// A decoded payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub payload: Vec<u8>,
    /// `None` when the packet carries no CRC.
    pub crc_ok: Option<bool>,
    pub cr: u8,
    /// Codewords repaired by the Hamming code.
    pub corrected: u32,
}

/// Whitening sequence (applied to payload bytes, not to the CRC).
pub fn whitening(n: usize) -> Vec<u8> {
    let mut w = 0xFFu8;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(w);
        let fb = ((w >> 7) ^ (w >> 5) ^ (w >> 4) ^ (w >> 3)) & 1;
        w = (w << 1) | fb;
    }
    out
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// The SX127x payload CRC: CRC-16/CCITT (init 0) over all but the last two bytes, XORed with
/// those two bytes.
pub fn payload_crc(p: &[u8]) -> u16 {
    match p.len() {
        0 => 0,
        1 => p[0] as u16,
        n => crc16_ccitt(&p[..n - 2]) ^ p[n - 1] as u16 ^ ((p[n - 2] as u16) << 8),
    }
}

/// Header nibbles: length (high, low), CR/CRC flag, 5-bit checksum.
pub fn header_nibbles(len: usize, cr: u8, crc: bool) -> [u8; 5] {
    let n0 = ((len >> 4) & 0xF) as u8;
    let n1 = (len & 0xF) as u8;
    let n2 = (cr << 1) | crc as u8;
    let c = header_checksum(n0, n1, n2);
    [n0, n1, n2, c >> 4, c & 0xF]
}

fn header_checksum(a: u8, b: u8, c: u8) -> u8 {
    let bit = |x: u8, i: u8| (x >> i) & 1;
    let c4 = bit(a, 3) ^ bit(a, 2) ^ bit(a, 1) ^ bit(a, 0);
    let c3 = bit(a, 3) ^ bit(b, 3) ^ bit(b, 2) ^ bit(b, 1) ^ bit(c, 0);
    let c2 = bit(a, 2) ^ bit(b, 3) ^ bit(b, 0) ^ bit(c, 3) ^ bit(c, 1);
    let c1 = bit(a, 1) ^ bit(b, 2) ^ bit(b, 0) ^ bit(c, 2) ^ bit(c, 1) ^ bit(c, 0);
    let c0 = bit(a, 0) ^ bit(b, 1) ^ bit(c, 3) ^ bit(c, 2) ^ bit(c, 1) ^ bit(c, 0);
    (c4 << 4) | (c3 << 3) | (c2 << 2) | (c1 << 1) | c0
}

/// Hamming codeword of `cr + 4` bits (MSB first: d0 d1 d2 d3 p0 p1 p2 p3).
fn hamming_enc(nib: u8, cr: u8) -> u8 {
    let d = |i: u8| (nib >> i) & 1;
    let data = (d(0) << 3) | (d(1) << 2) | (d(2) << 1) | d(3);
    if cr == 1 {
        return (data << 1) | (d(0) ^ d(1) ^ d(2) ^ d(3));
    }
    let p0 = d(0) ^ d(1) ^ d(2);
    let p1 = d(1) ^ d(2) ^ d(3);
    let p2 = d(0) ^ d(1) ^ d(3);
    let p3 = d(0) ^ d(2) ^ d(3);
    let full = (data << 4) | (p0 << 3) | (p1 << 2) | (p2 << 1) | p3;
    full >> (4 - cr)
}

/// Nibble from a codeword; corrects one error at CR 4/7 and 4/8. Returns (nibble, corrected).
fn hamming_dec(cw: u8, cr: u8) -> (u8, bool) {
    let cw_len = cr + 4;
    let raw = cw >> cr;
    let nib_of = |data: u8| {
        ((data >> 3) & 1) | (((data >> 2) & 1) << 1) | (((data >> 1) & 1) << 2) | ((data & 1) << 3)
    };
    if cr <= 2 {
        return (nib_of(raw), false);
    }
    let mask = ((1u16 << cw_len) - 1) as u8;
    let mut best = (u32::MAX, 0u8);
    for n in 0..16u8 {
        let dist = ((hamming_enc(n, cr) ^ cw) & mask).count_ones();
        if dist < best.0 {
            best = (dist, n);
        }
    }
    if best.0 <= 1 {
        (best.1, best.0 == 1)
    } else {
        (nib_of(raw), false)
    }
}

impl LoraCoding {
    fn n(&self) -> u32 {
        1 << self.sf
    }

    /// Nibbles carried by the first (header) block.
    fn first_block_nibbles(&self) -> usize {
        self.sf as usize - 2
    }

    fn block_rows(&self) -> usize {
        if self.ldro {
            self.sf as usize - 2
        } else {
            self.sf as usize
        }
    }

    /// Total number of payload symbols (header block included) for `len` payload bytes.
    pub fn symbols(&self, len: usize) -> usize {
        let nibbles = 2 * len + if self.crc { 4 } else { 0 } + if self.implicit { 0 } else { 5 };
        let rest = nibbles.saturating_sub(self.first_block_nibbles());
        8 + rest.div_ceil(self.block_rows()) * (self.cr as usize + 4)
    }

    /// Chirp symbols (0..2^sf) for one payload.
    pub fn encode(&self, payload: &[u8]) -> Vec<u16> {
        let mut nib = Vec::new();
        if !self.implicit {
            nib.extend_from_slice(&header_nibbles(payload.len(), self.cr, self.crc));
        }
        let w = whitening(payload.len());
        for (b, w) in payload.iter().zip(w) {
            let x = b ^ w;
            nib.push(x & 0xF);
            nib.push(x >> 4);
        }
        if self.crc {
            let c = payload_crc(payload);
            for i in 0..4 {
                nib.push(((c >> (4 * i)) & 0xF) as u8);
            }
        }
        let mut out = Vec::new();
        let mut pos = 0;
        let mut first = true;
        while pos < nib.len() || first {
            let (rows, cr, reduced) = if first {
                (self.first_block_nibbles(), 4, true)
            } else {
                (self.block_rows(), self.cr, self.ldro)
            };
            let cw_len = cr as usize + 4;
            let cws: Vec<u8> = (0..rows)
                .map(|r| hamming_enc(nib.get(pos + r).copied().unwrap_or(0), cr))
                .collect();
            pos += rows;
            for i in 0..cw_len {
                let mut v = 0u32;
                for j in 0..rows {
                    let cw = cws[(i + 2 * rows - j - 1) % rows];
                    let bit = (cw >> (cw_len - 1 - i)) & 1;
                    v = (v << 1) | bit as u32;
                }
                if reduced {
                    v = (v << 2) | ((v.count_ones() & 1) << 1);
                }
                // Gray decode (inverse Gray), then +1.
                let mut g = v;
                let mut s = v >> 1;
                while s != 0 {
                    g ^= s;
                    s >>= 1;
                }
                out.push(((g + 1) % self.n()) as u16);
            }
            first = false;
        }
        out
    }

    /// Symbol → interleaver row bits (sf_app bits).
    fn demap(&self, k: u16, reduced: bool) -> u32 {
        let n = self.n();
        let x = (k as u32 + n - 1) % n;
        let x = if reduced { ((x + 2) / 4) % (n / 4) } else { x };
        x ^ (x >> 1)
    }

    /// Deinterleave + Hamming-decode one block of `cr + 4` symbols into `rows` nibbles.
    fn decode_block(&self, syms: &[u16], rows: usize, cr: u8, reduced: bool) -> (Vec<u8>, u32) {
        let cw_len = cr as usize + 4;
        let mut cws = vec![0u8; rows];
        for (i, &k) in syms.iter().take(cw_len).enumerate() {
            let v = self.demap(k, reduced);
            for j in 0..rows {
                let bit = ((v >> (rows - 1 - j)) & 1) as u8;
                let r = (i + 2 * rows - j - 1) % rows;
                cws[r] |= bit << (cw_len - 1 - i);
            }
        }
        let mut corrected = 0;
        let nibs = cws
            .iter()
            .map(|&c| {
                let (n, fixed) = hamming_dec(c, cr);
                corrected += fixed as u32;
                n
            })
            .collect();
        (nibs, corrected)
    }

    /// Every nibble carried by `syms` (header block first), without any checking.
    pub fn nibbles(&self, syms: &[u16]) -> Vec<u8> {
        let mut nib = self
            .decode_block(syms, self.first_block_nibbles(), 4, true)
            .0;
        let cw_len = self.cr as usize + 4;
        let mut at = 8;
        while at + cw_len <= syms.len() {
            nib.extend(
                self.decode_block(
                    &syms[at..at + cw_len],
                    self.block_rows(),
                    self.cr,
                    self.ldro,
                )
                .0,
            );
            at += cw_len;
        }
        nib
    }

    /// Decode the explicit header from the first 8 symbols. `None` if the checksum fails.
    pub fn header(&self, first8: &[u16]) -> Option<Header> {
        if first8.len() < 8 {
            return None;
        }
        let (n, _) = self.decode_block(first8, self.first_block_nibbles(), 4, true);
        let h = [n[0], n[1], n[2]];
        if header_checksum(h[0], h[1], h[2]) != ((n[3] & 1) << 4) | n[4] {
            return None;
        }
        let cr = h[2] >> 1;
        if cr == 0 || cr > 4 {
            return None;
        }
        Some(Header {
            len: ((h[0] as usize) << 4) | h[1] as usize,
            cr,
            crc: h[2] & 1 == 1,
        })
    }

    /// Decode all payload symbols. `self` must already carry the packet's CR/CRC (from the
    /// header, or the implicit settings); `len` is the payload length.
    pub fn decode(&self, syms: &[u16], len: usize) -> Option<Decoded> {
        if syms.len() < self.symbols(len) {
            return None;
        }
        let mut nib = Vec::new();
        let mut corrected = 0;
        let (n, c) = self.decode_block(&syms[..8], self.first_block_nibbles(), 4, true);
        corrected += c;
        nib.extend_from_slice(if self.implicit { &n[..] } else { &n[5..] });
        let cw_len = self.cr as usize + 4;
        let mut at = 8;
        while at + cw_len <= syms.len() {
            let (n, c) = self.decode_block(
                &syms[at..at + cw_len],
                self.block_rows(),
                self.cr,
                self.ldro,
            );
            corrected += c;
            nib.extend(n);
            at += cw_len;
        }
        let need = 2 * len + if self.crc { 4 } else { 0 };
        if nib.len() < need {
            return None;
        }
        let w = whitening(len);
        let payload: Vec<u8> = (0..len)
            .map(|i| (nib[2 * i] | (nib[2 * i + 1] << 4)) ^ w[i])
            .collect();
        let crc_ok = self.crc.then(|| {
            let got = (0..4).fold(0u16, |a, i| a | ((nib[2 * len + i] as u16) << (4 * i)));
            got == payload_crc(&payload)
        });
        Some(Decoded {
            payload,
            crc_ok,
            cr: self.cr,
            corrected,
        })
    }
}

/// Low-data-rate optimisation as the SX127x "auto" setting: symbols longer than 16 ms.
pub fn ldro_auto(sf: u8, bw: f64) -> bool {
    (1u32 << sf) as f64 / bw > 0.016
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitening_sequence() {
        assert_eq!(
            whitening(9),
            [0xFF, 0xFE, 0xFC, 0xF8, 0xF0, 0xE1, 0xC2, 0x85, 0x0B]
        );
    }

    #[test]
    fn hamming_roundtrip_and_correction() {
        for cr in 1..=4u8 {
            for n in 0..16u8 {
                let cw = hamming_enc(n, cr);
                assert_eq!(hamming_dec(cw, cr).0, n, "cr {cr} nib {n}");
                if cr >= 3 {
                    for b in 0..cr + 4 {
                        assert_eq!(hamming_dec(cw ^ (1 << b), cr), (n, true));
                    }
                }
            }
        }
    }

    #[test]
    fn roundtrip_all_settings() {
        for sf in 6..=12u8 {
            for cr in 1..=4u8 {
                for &(crc, implicit, ldro) in &[
                    (true, false, false),
                    (false, false, false),
                    (true, true, false),
                    (true, false, true),
                ] {
                    if sf == 6 && !implicit {
                        continue;
                    }
                    let c = LoraCoding {
                        sf,
                        cr,
                        crc,
                        implicit,
                        ldro,
                    };
                    for len in [0usize, 1, 2, 5, 17, 64] {
                        let p: Vec<u8> = (0..len).map(|i| (i * 37 + sf as usize) as u8).collect();
                        let s = c.encode(&p);
                        assert_eq!(s.len(), c.symbols(len), "{c:?} len {len}");
                        assert!(s.iter().all(|&k| (k as u32) < (1 << sf)));
                        if !implicit {
                            let h = c.header(&s).expect("header");
                            assert_eq!(h, Header { len, cr, crc });
                        }
                        let d = c.decode(&s, len).expect("decode");
                        assert_eq!(d.payload, p);
                        assert_eq!(d.crc_ok, crc.then_some(true));
                    }
                }
            }
        }
    }

    #[test]
    fn reduced_rate_symbols_tolerate_one_bin() {
        let c = LoraCoding {
            sf: 9,
            cr: 4,
            crc: true,
            implicit: false,
            ldro: true,
        };
        let p = b"hello lora".to_vec();
        let mut s = c.encode(&p);
        let n = 1u16 << c.sf;
        for (i, k) in s.iter_mut().enumerate() {
            *k = if i % 2 == 0 {
                (*k + 1) % n
            } else {
                (*k + n - 1) % n
            };
        }
        assert_eq!(c.decode(&s, p.len()).unwrap().payload, p);
    }
}
