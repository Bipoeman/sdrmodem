//! CRC-16/X.25 (the HDLC / AX.25 FCS): poly 0x1021 reflected, init 0xFFFF, xorout 0xFFFF.

const fn make_table() -> [u16; 256] {
    let mut t = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u16;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x8408
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static TABLE: [u16; 256] = make_table();

/// FCS of `data`, as transmitted (low byte first).
pub fn crc16_x25(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc = (crc >> 8) ^ TABLE[((crc ^ b as u16) & 0xFF) as usize];
    }
    crc ^ 0xFFFF
}

/// True if the last two bytes of `frame` are a valid FCS for the rest.
pub fn check_fcs(frame: &[u8]) -> bool {
    if frame.len() < 3 {
        return false;
    }
    let (body, fcs) = frame.split_at(frame.len() - 2);
    crc16_x25(body) == u16::from_le_bytes([fcs[0], fcs[1]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_value() {
        assert_eq!(crc16_x25(b"123456789"), 0x906E);
    }

    #[test]
    fn roundtrip() {
        let mut f = b"hello world".to_vec();
        let c = crc16_x25(&f);
        f.extend_from_slice(&c.to_le_bytes());
        assert!(check_fcs(&f));
        f[0] ^= 1;
        assert!(!check_fcs(&f));
    }
}
