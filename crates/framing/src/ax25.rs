//! AX.25 frame parsing and TNC2 monitor formatting.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub call: String,
    pub ssid: u8,
    /// C bit (dest/src) or H "has been repeated" bit (digipeaters).
    pub flag: bool,
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ssid == 0 {
            write!(f, "{}", self.call)
        } else {
            write!(f, "{}-{}", self.call, self.ssid)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    I,
    S,
    Ui,
    U,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ax25Frame {
    pub dest: Address,
    pub src: Address,
    pub digis: Vec<Address>,
    pub control: u8,
    pub kind: FrameKind,
    pub pid: Option<u8>,
    pub info: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadAddress,
    TooManyDigis,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            ParseError::TooShort => "frame too short",
            ParseError::BadAddress => "invalid address field",
            ParseError::TooManyDigis => "more than 8 digipeaters",
        };
        f.write_str(s)
    }
}

impl std::error::Error for ParseError {}

fn parse_address(b: &[u8]) -> Result<(Address, bool), ParseError> {
    let mut call = String::with_capacity(6);
    for &c in &b[..6] {
        if c & 1 != 0 {
            return Err(ParseError::BadAddress);
        }
        let ch = (c >> 1) as char;
        if ch != ' ' {
            if !(ch.is_ascii_uppercase() || ch.is_ascii_digit()) {
                return Err(ParseError::BadAddress);
            }
            call.push(ch);
        }
    }
    if call.is_empty() {
        return Err(ParseError::BadAddress);
    }
    let s = b[6];
    Ok((
        Address {
            call,
            ssid: (s >> 1) & 0x0F,
            flag: s & 0x80 != 0,
        },
        s & 1 != 0,
    ))
}

impl Ax25Frame {
    /// Parse a frame without FCS. Frames whose address-extension bits are wrong (seen from
    /// some satellites) are retried assuming exactly two addresses.
    pub fn parse(data: &[u8]) -> Result<Self, ParseError> {
        Self::parse_strict(data).or_else(|e| Self::parse_two_addresses(data).ok_or(e))
    }

    fn parse_two_addresses(data: &[u8]) -> Option<Self> {
        if data.len() < 15 {
            return None;
        }
        let (dest, _) = parse_address(&data[0..7]).ok()?;
        let (src, _) = parse_address(&data[7..14]).ok()?;
        let control = data[14];
        let mut pos = 15;
        let kind = if control & 1 == 0 {
            FrameKind::I
        } else if control & 3 == 1 {
            FrameKind::S
        } else if control & !0x10 == 0x03 {
            FrameKind::Ui
        } else {
            FrameKind::U
        };
        let pid = if matches!(kind, FrameKind::I | FrameKind::Ui) && pos < data.len() {
            pos += 1;
            Some(data[pos - 1])
        } else {
            None
        };
        Some(Self {
            dest,
            src,
            digis: Vec::new(),
            control,
            kind,
            pid,
            info: data[pos..].to_vec(),
        })
    }

    fn parse_strict(data: &[u8]) -> Result<Self, ParseError> {
        if data.len() < 15 {
            return Err(ParseError::TooShort);
        }
        let mut addrs = Vec::with_capacity(4);
        let mut pos = 0;
        loop {
            if pos + 7 > data.len() {
                return Err(ParseError::TooShort);
            }
            let (a, last) = parse_address(&data[pos..pos + 7])?;
            addrs.push(a);
            pos += 7;
            if last {
                break;
            }
            if addrs.len() == 10 {
                return Err(ParseError::TooManyDigis);
            }
        }
        if addrs.len() < 2 {
            return Err(ParseError::BadAddress);
        }
        if pos >= data.len() {
            return Err(ParseError::TooShort);
        }
        let control = data[pos];
        pos += 1;
        let kind = if control & 1 == 0 {
            FrameKind::I
        } else if control & 3 == 1 {
            FrameKind::S
        } else if control & !0x10 == 0x03 {
            FrameKind::Ui
        } else {
            FrameKind::U
        };
        let pid = if matches!(kind, FrameKind::I | FrameKind::Ui) && pos < data.len() {
            pos += 1;
            Some(data[pos - 1])
        } else {
            None
        };
        let mut it = addrs.into_iter();
        let dest = it.next().unwrap();
        let src = it.next().unwrap();
        Ok(Self {
            dest,
            src,
            digis: it.collect(),
            control,
            kind,
            pid,
            info: data[pos..].to_vec(),
        })
    }

    /// TNC2 monitor format: `SRC>DEST,DIGI1*,DIGI2:info`. Non-printable info bytes are shown as
    /// `<0xNN>`; non-UI frames get a bracketed control description.
    pub fn to_tnc2(&self) -> String {
        let mut s = format!("{}>{}", self.src, self.dest);
        let last_used = self.digis.iter().rposition(|d| d.flag);
        for (i, d) in self.digis.iter().enumerate() {
            s.push(',');
            s.push_str(&d.to_string());
            if Some(i) == last_used {
                s.push('*');
            }
        }
        s.push(':');
        match self.kind {
            FrameKind::Ui => {}
            FrameKind::I => s.push_str(&format!(
                "<I N(S)={} N(R)={}>",
                (self.control >> 1) & 7,
                (self.control >> 5) & 7
            )),
            FrameKind::S => s.push_str(&format!("<S 0x{:02X}>", self.control)),
            FrameKind::U => s.push_str(&format!("<U 0x{:02X}>", self.control)),
        }
        for &b in &self.info {
            if (0x20..0x7F).contains(&b) {
                s.push(b as char);
            } else {
                s.push_str(&format!("<0x{b:02x}>"));
            }
        }
        s
    }
}

/// Build an AX.25 UI frame (no FCS) — used by tests and, later, the TX path.
pub fn build_ui(src: &str, dest: &str, digis: &[&str], info: &[u8]) -> Vec<u8> {
    fn enc(out: &mut Vec<u8>, a: &str, last: bool, cbit: bool) {
        let (call, ssid) = match a.split_once('-') {
            Some((c, s)) => (c, s.trim_end_matches('*').parse::<u8>().unwrap_or(0)),
            None => (a.trim_end_matches('*'), 0),
        };
        let mut cs = call.as_bytes().to_vec();
        cs.resize(6, b' ');
        out.extend(cs.iter().take(6).map(|c| c.to_ascii_uppercase() << 1));
        out.push(0x60 | ((ssid & 0x0F) << 1) | last as u8 | if cbit { 0x80 } else { 0 });
    }
    let mut out = Vec::new();
    enc(&mut out, dest, false, true);
    enc(&mut out, src, digis.is_empty(), false);
    for (i, d) in digis.iter().enumerate() {
        enc(&mut out, d, i + 1 == digis.len(), d.ends_with('*'));
    }
    out.push(0x03);
    out.push(0xF0);
    out.extend_from_slice(info);
    out
}

/// Parse TNC2 monitor text (`SRC>DEST,DIGI1,DIGI2:info`) into an AX.25 UI frame (no FCS).
pub fn parse_tnc2(text: &str) -> Result<Vec<u8>, String> {
    let (head, info) = text
        .split_once(':')
        .ok_or("missing ':' between header and info")?;
    let (src, rest) = head
        .split_once('>')
        .ok_or("missing '>' after the source callsign")?;
    let mut path = rest.split(',');
    let dest = path
        .next()
        .filter(|d| !d.is_empty())
        .ok_or("missing destination")?;
    let digis: Vec<&str> = path.collect();
    if digis.len() > 8 {
        return Err("more than 8 digipeaters".into());
    }
    let valid = |c: &str| {
        let call = c.trim_end_matches('*');
        let (base, ssid) = call.split_once('-').unwrap_or((call, "0"));
        !base.is_empty()
            && base.len() <= 6
            && base.chars().all(|ch| ch.is_ascii_alphanumeric())
            && ssid.parse::<u8>().is_ok_and(|n| n <= 15)
    };
    for c in std::iter::once(src)
        .chain(std::iter::once(dest))
        .chain(digis.iter().copied())
    {
        if !valid(c) {
            return Err(format!("invalid callsign '{c}'"));
        }
    }
    Ok(build_ui(src, dest, &digis, info.as_bytes()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn tnc2_parse_roundtrip() {
        let f = super::parse_tnc2("N0CALL-9>APRS,WIDE1-1,WIDE2-1:>hello").unwrap();
        assert_eq!(
            super::Ax25Frame::parse(&f).unwrap().to_tnc2(),
            "N0CALL-9>APRS,WIDE1-1,WIDE2-1:>hello"
        );
        assert!(super::parse_tnc2("bad").is_err());
        assert!(super::parse_tnc2("TOOLONGCALL>APRS:x").is_err());
    }

    use super::*;

    #[test]
    fn ui_roundtrip_tnc2() {
        let raw = build_ui(
            "N0CALL-9",
            "APRS",
            &["WIDE1-1*", "WIDE2-1"],
            b"!4903.50N/07201.75W-Test",
        );
        let f = Ax25Frame::parse(&raw).unwrap();
        assert_eq!(f.kind, FrameKind::Ui);
        assert_eq!(f.pid, Some(0xF0));
        assert_eq!(
            f.to_tnc2(),
            "N0CALL-9>APRS,WIDE1-1*,WIDE2-1:!4903.50N/07201.75W-Test"
        );
    }

    #[test]
    fn nonprintable_info() {
        let raw = build_ui("A1B", "CQ", &[], &[b'x', 0x1c, b'y']);
        assert_eq!(Ax25Frame::parse(&raw).unwrap().to_tnc2(), "A1B>CQ:x<0x1c>y");
    }

    #[test]
    fn rejects_garbage() {
        assert!(Ax25Frame::parse(&[0u8; 5]).is_err());
        assert!(Ax25Frame::parse(&[0xFFu8; 20]).is_err());
    }
}
