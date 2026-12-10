//! KISS protocol: frame codec and a multi-client TCP server.

pub mod server;

pub const FEND: u8 = 0xC0;
pub const FESC: u8 = 0xDB;
pub const TFEND: u8 = 0xDC;
pub const TFESC: u8 = 0xDD;

/// KISS command (low nibble of the type byte).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Data,
    TxDelay,
    Persistence,
    SlotTime,
    TxTail,
    FullDuplex,
    SetHardware,
    /// 0xFF: exit KISS mode (port nibble is not meaningful).
    Return,
    Unknown(u8),
}

impl Command {
    pub fn from_nibble(n: u8) -> Self {
        match n {
            0 => Command::Data,
            1 => Command::TxDelay,
            2 => Command::Persistence,
            3 => Command::SlotTime,
            4 => Command::TxTail,
            5 => Command::FullDuplex,
            6 => Command::SetHardware,
            other => Command::Unknown(other),
        }
    }

    pub fn nibble(self) -> u8 {
        match self {
            Command::Data => 0,
            Command::TxDelay => 1,
            Command::Persistence => 2,
            Command::SlotTime => 3,
            Command::TxTail => 4,
            Command::FullDuplex => 5,
            Command::SetHardware => 6,
            Command::Return => 0xF,
            Command::Unknown(n) => n & 0xF,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KissFrame {
    pub port: u8,
    pub command: Command,
    pub data: Vec<u8>,
}

impl KissFrame {
    pub fn data(port: u8, data: Vec<u8>) -> Self {
        Self {
            port,
            command: Command::Data,
            data,
        }
    }

    /// Encode with FEND delimiters and escaping.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() + 4);
        out.push(FEND);
        let typ = if self.command == Command::Return {
            0xFF
        } else {
            (self.port << 4) | self.command.nibble()
        };
        escape_into(&[typ], &mut out);
        escape_into(&self.data, &mut out);
        out.push(FEND);
        out
    }
}

fn escape_into(data: &[u8], out: &mut Vec<u8>) {
    for &b in data {
        match b {
            FEND => out.extend_from_slice(&[FESC, TFEND]),
            FESC => out.extend_from_slice(&[FESC, TFESC]),
            _ => out.push(b),
        }
    }
}

/// Streaming decoder: feed arbitrary byte chunks, get complete frames.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
    in_frame: bool,
    escape: bool,
    /// Frames discarded because they exceeded the size limit.
    pub oversize: u64,
}

const MAX_KISS_FRAME: usize = 4096;

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<KissFrame>) {
        for &b in bytes {
            if b == FEND {
                if self.in_frame && !self.buf.is_empty() {
                    let typ = self.buf[0];
                    let command = if typ == 0xFF {
                        Command::Return
                    } else {
                        Command::from_nibble(typ & 0xF)
                    };
                    out.push(KissFrame {
                        port: typ >> 4,
                        command,
                        data: self.buf[1..].to_vec(),
                    });
                }
                self.buf.clear();
                self.in_frame = true;
                self.escape = false;
                continue;
            }
            if !self.in_frame {
                continue;
            }
            let v = if self.escape {
                self.escape = false;
                match b {
                    TFEND => FEND,
                    TFESC => FESC,
                    other => other, // protocol violation; keep the byte
                }
            } else if b == FESC {
                self.escape = true;
                continue;
            } else {
                b
            };
            if self.buf.len() >= MAX_KISS_FRAME {
                self.oversize += 1;
                self.buf.clear();
                self.in_frame = false;
                continue;
            }
            self.buf.push(v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_escapes() {
        let f = KissFrame::data(0, vec![1, FEND, 2, FESC, 3]);
        assert_eq!(
            f.encode(),
            vec![FEND, 0x00, 1, FESC, TFEND, 2, FESC, TFESC, 3, FEND]
        );
        let f = KissFrame {
            port: 2,
            command: Command::TxDelay,
            data: vec![50],
        };
        assert_eq!(f.encode(), vec![FEND, 0x21, 50, FEND]);
    }

    #[test]
    fn decode_roundtrip_split_chunks() {
        let frames = vec![
            KissFrame::data(0, vec![FEND, FESC, 0x00, 0xFF]),
            KissFrame {
                port: 1,
                command: Command::Persistence,
                data: vec![63],
            },
            KissFrame::data(3, (0..=255).collect()),
        ];
        let mut stream = vec![FEND, FEND]; // leading idle FENDs
        for f in &frames {
            stream.extend(f.encode());
        }
        let mut dec = Decoder::new();
        let mut out = Vec::new();
        for chunk in stream.chunks(3) {
            dec.push(chunk, &mut out);
        }
        assert_eq!(out, frames);
    }

    #[test]
    fn return_command() {
        let mut out = Vec::new();
        Decoder::new().push(&[FEND, 0xFF, FEND], &mut out);
        assert_eq!(out[0].command, Command::Return);
    }
}
