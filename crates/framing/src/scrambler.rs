//! G3RUH / K9NG self-synchronising scrambler, polynomial 1 + x^12 + x^17.
//!
//! Receive order (as in Dire Wolf): demod bits → descramble → NRZI decode → HDLC/FX.25.
//! Transmit order: HDLC → NRZI → scramble → modulator.

#[derive(Clone, Debug, Default)]
pub struct G3ruhDescrambler {
    state: u32,
}

impl G3ruhDescrambler {
    #[inline]
    pub fn bit(&mut self, input: u8) -> u8 {
        let out = (input ^ (self.state >> 16) as u8 ^ (self.state >> 11) as u8) & 1;
        self.state = (self.state << 1) | (input & 1) as u32;
        out
    }
}

#[derive(Clone, Debug, Default)]
pub struct G3ruhScrambler {
    state: u32,
}

impl G3ruhScrambler {
    #[inline]
    pub fn bit(&mut self, input: u8) -> u8 {
        let out = (input ^ (self.state >> 16) as u8 ^ (self.state >> 11) as u8) & 1;
        self.state = (self.state << 1) | out as u32;
        out
    }
}

/// NRZI decoder: 1 = no transition, 0 = transition.
#[derive(Clone, Debug, Default)]
pub struct NrziDecoder {
    prev: u8,
}

impl NrziDecoder {
    #[inline]
    pub fn bit(&mut self, line: u8) -> u8 {
        let d = (line == self.prev) as u8;
        self.prev = line;
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scramble_roundtrip_self_syncs() {
        let data: Vec<u8> = (0..2000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8 & 1)
            .collect();
        let mut s = G3ruhScrambler::default();
        let scr: Vec<u8> = data.iter().map(|&b| s.bit(b)).collect();
        // Start the descrambler in a different state: it must resync within 17 bits.
        let mut d = G3ruhDescrambler { state: 0x1_5555 };
        let out: Vec<u8> = scr.iter().map(|&b| d.bit(b)).collect();
        assert_eq!(&out[17..], &data[17..]);
        // Scrambling all-zeros does not produce all-zeros (whitening).
        let mut s = G3ruhScrambler { state: 1 };
        let z: Vec<u8> = (0..100).map(|_| s.bit(0)).collect();
        assert!(z.contains(&1));
    }
}
