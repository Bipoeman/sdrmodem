//! Link-layer framing for sdrmodem: CRC, HDLC (NRZI, bit stuffing), AX.25.

pub mod ax25;
pub mod ccsds;
pub mod conv;
pub mod crc;
pub mod fx25;
pub mod hdlc;
pub mod il2p;
pub mod lora;
pub mod rs;
pub mod scrambler;
pub mod sx127x;

/// A decoded link-layer frame: payload without FCS, plus metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Frame bytes without flags and without FCS (an AX.25 frame for HDLC-framed modes).
    pub data: Vec<u8>,
    /// Index of the last bit of the frame in the deframer's input stream.
    pub end_bit: u64,
}
