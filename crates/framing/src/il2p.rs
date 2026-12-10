//! IL2P (Improved Layer 2 Protocol, N. Carrillo KK4HEJ) receive and transmit.
//!
//! Bit-exact with Dire Wolf's implementation (WB2OSZ, GPL-2.0-or-later), which this follows:
//! - Operates on *raw* demodulator bits: no NRZI, no G3RUH scrambling. MSB first.
//! - `preamble 0x55 | sync 0xF15E48 | header (13 B + 2 RS parity) | payload blocks`.
//!   Inverted polarity is detected from the sync word.
//! - Header and payload are scrambled (9-bit LFSR) then RS-protected (gfpoly 0x11d, fcr 0).
//! - Header type 1 carries a compressed AX.25 header (two addresses only); type 0 carries the
//!   whole AX.25 frame as payload.

// Index loops mirror the reference (Karn / Dire Wolf) code for easy comparison.
#![allow(clippy::needless_range_loop)]

use std::sync::OnceLock;

use crate::rs::ReedSolomon;
use crate::Frame;

pub const SYNC_WORD: u32 = 0xF15E48;
const HEADER_SIZE: usize = 13;
const HEADER_PARITY: usize = 2;
pub const MAX_PAYLOAD: usize = 1023;

fn codec(nroots: usize) -> &'static ReedSolomon {
    static C: OnceLock<Vec<ReedSolomon>> = OnceLock::new();
    let c = C.get_or_init(|| {
        [2, 4, 6, 8, 16]
            .iter()
            .map(|&n| ReedSolomon::new(0x11d, 0, 1, n))
            .collect()
    });
    let i = match nroots {
        2 => 0,
        4 => 1,
        6 => 2,
        8 => 3,
        _ => 4,
    };
    &c[i]
}

/// RS-encode a shortened block (`data.len() + nroots <= 255`, zero padding in front).
fn rs_encode(data: &[u8], nroots: usize) -> Vec<u8> {
    let mut block = vec![0u8; 255 - nroots];
    let pad = 255 - nroots - data.len();
    block[pad..].copy_from_slice(data);
    codec(nroots).encode(&block)
}

/// RS-decode a shortened block (data + parity). Returns corrected data and symbol count.
fn rs_decode(received: &[u8], data_len: usize, nroots: usize) -> Option<(Vec<u8>, usize)> {
    let n = data_len + nroots;
    let mut block = vec![0u8; 255];
    block[255 - n..].copy_from_slice(&received[..n]);
    let fixed = codec(nroots).decode(&mut block)?;
    // A "correction" inside the zero padding means too many errors.
    if fixed.iter().any(|&p| p < 255 - n) {
        return None;
    }
    Some((block[255 - n..255 - nroots].to_vec(), fixed.len()))
}

// ── Scrambler (Dire Wolf il2p_scramble.c) ───────────────────────────────

fn scramble_bit(input: u32, state: &mut u32) -> u32 {
    let out = ((*state >> 4) ^ *state) & 1;
    *state = ((((input ^ *state) & 1) << 9) | (*state ^ ((*state & 1) << 4))) >> 1;
    out
}

fn descramble_bit(input: u32, state: &mut u32) -> u32 {
    let out = (input ^ *state) & 1;
    *state = ((*state >> 1) | ((input & 1) << 8)) ^ ((input & 1) << 3);
    out
}

pub fn scramble_block(input: &[u8]) -> Vec<u8> {
    let len = input.len();
    let mut out = vec![0u8; len];
    let mut st = 0x00F;
    let mut skipping = true;
    let (mut ob, mut om) = (0usize, 0x80u8);
    let emit = |s: u32, out: &mut Vec<u8>, ob: &mut usize, om: &mut u8| {
        if s != 0 {
            out[*ob] |= *om;
        }
        *om >>= 1;
        if *om == 0 {
            *om = 0x80;
            *ob += 1;
        }
    };
    for (ib, &byte) in input.iter().enumerate() {
        let mut im = 0x80u8;
        while im != 0 {
            let s = scramble_bit((byte & im != 0) as u32, &mut st);
            if ib == 0 && im == 0x04 {
                skipping = false;
            }
            if !skipping {
                emit(s, &mut out, &mut ob, &mut om);
            }
            im >>= 1;
        }
    }
    let mut x = st;
    for _ in 0..5 {
        let s = scramble_bit(0, &mut x);
        emit(s, &mut out, &mut ob, &mut om);
    }
    out
}

pub fn descramble_block(input: &[u8]) -> Vec<u8> {
    let mut st = 0x1F0;
    input
        .iter()
        .map(|&byte| {
            let mut o = 0u8;
            let mut m = 0x80u8;
            while m != 0 {
                if descramble_bit((byte & m != 0) as u32, &mut st) != 0 {
                    o |= m;
                }
                m >>= 1;
            }
            o
        })
        .collect()
}

// ── Header bit fields ───────────────────────────────────────────────────

fn set_field(hdr: &mut [u8], bit: u32, lsb_index: usize, width: usize, mut value: u32) {
    let mut idx = lsb_index as isize;
    let mut w = width;
    while w > 0 && value != 0 {
        if value & 1 != 0 {
            hdr[idx as usize] |= 1 << bit;
        }
        value >>= 1;
        idx -= 1;
        w -= 1;
    }
}

fn get_field(hdr: &[u8], bit: u32, lsb_index: usize, width: usize) -> u32 {
    let mut r = 0;
    for idx in lsb_index + 1 - width..=lsb_index {
        r = (r << 1) | ((hdr[idx] >> bit) & 1) as u32;
    }
    r
}

const PID_TABLE: [u8; 16] = [
    0xF0, 0xF0, 0x20, 0x01, 0x06, 0x07, 0x08, 0xF0, 0xF0, 0xF0, 0xF0, 0xCC, 0xCD, 0xCE, 0xCF, 0xF0,
];

fn encode_pid(pid: u8) -> Option<u32> {
    Some(match pid {
        p if (p & 0x30) == 0x20 || (p & 0x30) == 0x10 => 0x2,
        0x01 => 0x3,
        0x06 => 0x4,
        0x07 => 0x5,
        0x08 => 0x6,
        0xCC => 0xB,
        0xCD => 0xC,
        0xCE => 0xD,
        0xCF => 0xE,
        0xF0 => 0xF,
        _ => return None,
    })
}

/// Payload block layout: (block_count, small_size, large_count, small_count, parity).
fn payload_layout(len: usize, max_fec: bool) -> Option<(usize, usize, usize, usize, usize)> {
    if len == 0 || len > MAX_PAYLOAD {
        return None;
    }
    let per = if max_fec { 239 } else { 247 };
    let blocks = len.div_ceil(per);
    let small = len / blocks;
    let large_count = len - blocks * small;
    let small_count = blocks - large_count;
    let parity = if max_fec {
        16
    } else if small <= 61 {
        2
    } else if small <= 123 {
        4
    } else if small <= 185 {
        6
    } else {
        8
    };
    Some((blocks, small, large_count, small_count, parity))
}

fn encoded_payload_len(len: usize, max_fec: bool) -> Option<usize> {
    if len == 0 {
        return Some(0);
    }
    let (blocks, _, _, _, parity) = payload_layout(len, max_fec)?;
    Some(len + blocks * parity)
}

fn decode_payload(received: &[u8], len: usize, max_fec: bool) -> Option<(Vec<u8>, usize)> {
    let (_, small, large_count, small_count, parity) = payload_layout(len, max_fec)?;
    let mut out = Vec::with_capacity(len);
    let mut pos = 0;
    let mut corrected = 0;
    let sizes =
        std::iter::repeat_n(small + 1, large_count).chain(std::iter::repeat_n(small, small_count));
    for size in sizes {
        let (data, c) = rs_decode(&received[pos..pos + size + parity], size, parity)?;
        corrected += c;
        out.extend(descramble_block(&data));
        pos += size + parity;
    }
    Some((out, corrected))
}

fn encode_payload(payload: &[u8], max_fec: bool) -> Vec<u8> {
    let Some((_, small, large_count, small_count, parity)) = payload_layout(payload.len(), max_fec)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0;
    for size in
        std::iter::repeat_n(small + 1, large_count).chain(std::iter::repeat_n(small, small_count))
    {
        let scr = scramble_block(&payload[pos..pos + size]);
        out.extend_from_slice(&scr);
        out.extend(rs_encode(&scr, parity));
        pos += size;
    }
    out
}

// ── AX.25 <-> type-1 header ─────────────────────────────────────────────

fn addr_bytes(call: &str, ssid: u8, cbit: bool, last: bool) -> [u8; 7] {
    let mut a = [b' ' << 1; 7];
    for (i, c) in call.bytes().take(6).enumerate() {
        a[i] = c << 1;
    }
    a[6] = 0x60 | ((ssid & 0xF) << 1) | if cbit { 0x80 } else { 0 } | last as u8;
    a
}

/// Build the AX.25 frame described by a type-1 header (+ info).
fn type1_to_ax25(hdr: &[u8], info: &[u8]) -> Option<Vec<u8>> {
    let call = |off: usize| -> Option<String> {
        let s: String = (0..6)
            .map(|i| ((hdr[off + i] & 0x3F) + b' ') as char)
            .collect();
        let s = s.trim_end().to_string();
        s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            .then_some(s)
    };
    let dst = call(0)?;
    let src = call(6)?;
    if dst.is_empty() || src.is_empty() {
        return None;
    }
    let (dssid, sssid) = (hdr[12] >> 4, hdr[12] & 0xF);
    let pid = get_field(hdr, 6, 4, 4);
    let ui = get_field(hdr, 6, 0, 1);
    let control = get_field(hdr, 6, 11, 7) as u8;
    let pf = (control >> 6) & 1;
    let cmd = control & 0x04 != 0;
    let (ctl, ax_pid, is_cmd) = if pid == 0 {
        // S frame.
        let nr = (control >> 3) & 7;
        (
            (nr << 5) | (pf << 4) | ((control & 3) << 2) | 0x01,
            None,
            cmd,
        )
    } else if pid == 1 {
        // U frame other than UI.
        const U: [u8; 8] = [0x2F, 0x43, 0x0F, 0x63, 0x87, 0x03, 0xAF, 0xE3];
        let t = ((control >> 3) & 7) as usize;
        (U[t] | (pf << 4), (t == 5).then_some(0xF0), cmd)
    } else if ui == 1 {
        (0x03 | (pf << 4), Some(PID_TABLE[pid as usize]), cmd)
    } else {
        // I frame: always a command.
        let nr = (control >> 3) & 7;
        let ns = control & 7;
        (
            (nr << 5) | (pf << 4) | (ns << 1),
            Some(PID_TABLE[pid as usize]),
            true,
        )
    };
    let mut f = Vec::with_capacity(16 + info.len());
    f.extend(addr_bytes(&dst, dssid, is_cmd, false));
    f.extend(addr_bytes(&src, sssid, !is_cmd, true));
    f.push(ctl);
    if let Some(p) = ax_pid {
        f.push(p);
    }
    f.extend_from_slice(info);
    Some(f)
}

/// Try to build a type-1 header for an AX.25 frame (UI or I with two addresses).
fn ax25_to_type1(frame: &[u8], max_fec: bool) -> Option<([u8; HEADER_SIZE], Vec<u8>)> {
    if frame.len() < 16 || frame[13] & 1 == 0 {
        return None; // not exactly two addresses
    }
    let mut hdr = [0u8; HEADER_SIZE];
    for (base, off) in [(0usize, 0usize), (6, 7)] {
        for i in 0..6 {
            let c = frame[off + i] >> 1;
            if !(b' '..=b'_').contains(&c) {
                return None;
            }
            hdr[base + i] = c - b' ';
        }
    }
    hdr[12] = (((frame[6] >> 1) & 0xF) << 4) | ((frame[13] >> 1) & 0xF);
    let cmd = frame[6] & 0x80 != 0 && frame[13] & 0x80 == 0;
    let ctl = frame[14];
    let pf = (ctl >> 4) & 1;
    let (info_start, pid_field, control, ui) = if ctl & 0xEF == 0x03 {
        let pid = encode_pid(*frame.get(15)?)?;
        (16, pid, (pf << 6) | ((cmd as u8) << 2) | (5 << 3), 1)
    } else if ctl & 1 == 0 {
        let pid = encode_pid(*frame.get(15)?)?;
        (
            16,
            pid,
            (pf << 6) | (((ctl >> 5) & 7) << 3) | ((ctl >> 1) & 7),
            0,
        )
    } else {
        return None;
    };
    let info = frame[info_start..].to_vec();
    if info.len() > MAX_PAYLOAD {
        return None;
    }
    set_field(&mut hdr, 6, 0, 1, ui);
    set_field(&mut hdr, 6, 4, 4, pid_field);
    set_field(&mut hdr, 6, 11, 7, control as u32);
    set_field(&mut hdr, 7, 0, 1, max_fec as u32);
    set_field(&mut hdr, 7, 1, 1, 1);
    set_field(&mut hdr, 7, 11, 10, info.len() as u32);
    Some((hdr, info))
}

/// Encode an AX.25 frame (no FCS) as IL2P raw bits: preamble, sync, header, payload.
pub fn encode(frame: &[u8], max_fec: bool) -> Option<Vec<u8>> {
    let (hdr, payload) = match ax25_to_type1(frame, max_fec) {
        Some(x) => x,
        None => {
            if frame.len() < 14 || frame.len() > MAX_PAYLOAD {
                return None;
            }
            let mut h = [0u8; HEADER_SIZE];
            set_field(&mut h, 7, 0, 1, max_fec as u32);
            set_field(&mut h, 7, 11, 10, frame.len() as u32);
            (h, frame.to_vec())
        }
    };
    let mut bytes = vec![
        0x55,
        (SYNC_WORD >> 16) as u8,
        (SYNC_WORD >> 8) as u8,
        SYNC_WORD as u8,
    ];
    let sh = scramble_block(&hdr);
    bytes.extend_from_slice(&sh);
    bytes.extend(rs_encode(&sh, HEADER_PARITY));
    bytes.extend(encode_payload(&payload, max_fec));
    let mut bits = Vec::with_capacity(bytes.len() * 8);
    for b in bytes {
        for i in (0..8).rev() {
            bits.push((b >> i) & 1);
        }
    }
    Some(bits)
}

enum State {
    Searching,
    Header {
        buf: Vec<u8>,
    },
    Payload {
        hdr: Vec<u8>,
        corrected: usize,
        need: usize,
        buf: Vec<u8>,
    },
}

/// IL2P receiver: raw demodulator bits in, AX.25 frames (no FCS) out.
pub struct Il2pReceiver {
    acc: u32,
    bc: u8,
    inverted: bool,
    state: State,
    bit_index: u64,
    pub good: u64,
    pub failed: u64,
    pub corrected_symbols: u64,
}

impl Default for Il2pReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl Il2pReceiver {
    pub fn new() -> Self {
        Self {
            acc: 0,
            bc: 0,
            inverted: false,
            state: State::Searching,
            bit_index: 0,
            good: 0,
            failed: 0,
            corrected_symbols: 0,
        }
    }

    pub fn push(&mut self, raw_bits: &[u8], out: &mut Vec<Frame>) {
        for &b in raw_bits {
            if let Some(f) = self.push_bit(b) {
                out.push(f);
            }
        }
    }

    pub fn push_bit(&mut self, bit: u8) -> Option<Frame> {
        self.bit_index += 1;
        self.acc = ((self.acc << 1) | (bit & 1) as u32) & 0xFF_FFFF;
        match &mut self.state {
            State::Searching => {
                if (self.acc ^ SYNC_WORD).count_ones() <= 1 {
                    self.inverted = false;
                } else if ((!self.acc & 0xFF_FFFF) ^ SYNC_WORD).count_ones() <= 1 {
                    self.inverted = true;
                } else {
                    return None;
                }
                self.bc = 0;
                self.state = State::Header {
                    buf: Vec::with_capacity(HEADER_SIZE + HEADER_PARITY),
                };
                None
            }
            State::Header { buf } => {
                self.bc += 1;
                if self.bc < 8 {
                    return None;
                }
                self.bc = 0;
                let byte = if self.inverted {
                    !self.acc as u8
                } else {
                    self.acc as u8
                };
                buf.push(byte);
                if buf.len() < HEADER_SIZE + HEADER_PARITY {
                    return None;
                }
                let Some((data, corrected)) = rs_decode(buf, HEADER_SIZE, HEADER_PARITY) else {
                    self.state = State::Searching;
                    return None;
                };
                let hdr = descramble_block(&data);
                let len = get_field(&hdr, 7, 11, 10) as usize;
                let max_fec = get_field(&hdr, 7, 0, 1) == 1;
                match encoded_payload_len(len, max_fec) {
                    Some(0) => {
                        self.state = State::Searching;
                        self.finish(hdr, corrected, &[])
                    }
                    Some(need) => {
                        self.state = State::Payload {
                            hdr,
                            corrected,
                            need,
                            buf: Vec::with_capacity(need),
                        };
                        None
                    }
                    None => {
                        self.state = State::Searching;
                        None
                    }
                }
            }
            State::Payload { need, buf, .. } => {
                self.bc += 1;
                if self.bc < 8 {
                    return None;
                }
                self.bc = 0;
                buf.push(if self.inverted {
                    !self.acc as u8
                } else {
                    self.acc as u8
                });
                if buf.len() < *need {
                    return None;
                }
                let State::Payload {
                    hdr,
                    corrected,
                    buf,
                    ..
                } = std::mem::replace(&mut self.state, State::Searching)
                else {
                    unreachable!()
                };
                self.finish(hdr, corrected, &buf)
            }
        }
    }

    fn finish(&mut self, hdr: Vec<u8>, hdr_corrected: usize, epayload: &[u8]) -> Option<Frame> {
        let len = get_field(&hdr, 7, 11, 10) as usize;
        let max_fec = get_field(&hdr, 7, 0, 1) == 1;
        let hdr_type = get_field(&hdr, 7, 1, 1);
        let (payload, pc) = if len > 0 {
            match decode_payload(epayload, len, max_fec) {
                Some(x) => x,
                None => {
                    self.failed += 1;
                    return None;
                }
            }
        } else {
            (Vec::new(), 0)
        };
        let frame = if hdr_type == 1 {
            type1_to_ax25(&hdr, &payload)
        } else {
            (payload.len() >= 15).then_some(payload)
        };
        match frame {
            Some(data) => {
                self.good += 1;
                self.corrected_symbols += (hdr_corrected + pc) as u64;
                Some(Frame {
                    data,
                    end_bit: self.bit_index,
                })
            }
            None => {
                self.failed += 1;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax25::build_ui;

    #[test]
    fn scrambler_roundtrip() {
        let data: Vec<u8> = (0..200u32)
            .map(|i| (i.wrapping_mul(97) ^ 0x5A) as u8)
            .collect();
        assert_eq!(descramble_block(&scramble_block(&data)), data);
    }

    #[test]
    fn header_fields() {
        let mut h = [0u8; HEADER_SIZE];
        set_field(&mut h, 7, 11, 10, 1000);
        set_field(&mut h, 6, 11, 7, 0x55);
        set_field(&mut h, 6, 4, 4, 0xF);
        assert_eq!(get_field(&h, 7, 11, 10), 1000);
        assert_eq!(get_field(&h, 6, 11, 7), 0x55);
        assert_eq!(get_field(&h, 6, 4, 4), 0xF);
    }

    fn roundtrip(frame: &[u8], max_fec: bool, invert: bool, errors: &[usize]) -> Vec<Vec<u8>> {
        let mut bits = vec![1, 0, 0, 1];
        bits.extend(encode(frame, max_fec).unwrap());
        bits.extend([0u8; 16]);
        for &e in errors {
            // flip a whole byte after preamble+sync
            for b in &mut bits[4 + 32 + e * 8..4 + 40 + e * 8] {
                *b ^= 1;
            }
        }
        if invert {
            bits.iter_mut().for_each(|b| *b ^= 1);
        }
        let mut rx = Il2pReceiver::new();
        let mut out = Vec::new();
        rx.push(&bits, &mut out);
        out.into_iter().map(|f| f.data).collect()
    }

    #[test]
    fn ui_type1_roundtrip() {
        let f = build_ui(
            "WB2OSZ-15",
            "TEST",
            &[],
            b"The quick brown fox jumps over the lazy dog.",
        );
        assert_eq!(roundtrip(&f, false, false, &[]), vec![f.clone()]);
        assert_eq!(roundtrip(&f, true, true, &[]), vec![f.clone()]);
        // One header byte error and two payload byte errors (max FEC = 16 parity).
        assert_eq!(roundtrip(&f, true, false, &[3, 20, 40]), vec![f]);
    }

    #[test]
    fn digipeated_frame_uses_type0() {
        let f = build_ui("N0CALL", "APRS", &["WIDE1-1", "WIDE2-1"], &[b'x'; 300]);
        assert_eq!(roundtrip(&f, false, false, &[]), vec![f]);
    }
}
