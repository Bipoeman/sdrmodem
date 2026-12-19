//! Transmit sinks: where modulated samples go (a radio, or a file for testing without RF).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::{DeviceError, Result, C32};

/// What kind of samples a sink takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxKind {
    /// Modulating audio (the signal an FM transmitter's microphone input would get).
    Audio,
    /// Complex baseband around `center()`.
    Iq,
}

pub trait TxSink: Send {
    fn kind(&self) -> TxKind;
    fn sample_rate(&self) -> f64;
    /// RF centre of IQ sinks (Hz); 0 for audio sinks.
    fn center(&self) -> f64;
    /// Retune for a transmission at `hz`; returns the new centre. Sinks without a tunable LO
    /// (files) keep their centre.
    fn tune(&mut self, _hz: f64) -> Result<f64> {
        Ok(self.center())
    }
    /// Begin a transmission (PTT on).
    fn key_up(&mut self) -> Result<()>;
    fn write_iq(&mut self, iq: &[C32]) -> Result<()>;
    fn write_audio(&mut self, audio: &[f32]) -> Result<()>;
    /// End a transmission (PTT off) once all samples have been sent.
    fn key_down(&mut self) -> Result<()>;
}

/// Placeholder sink that refuses to transmit (used while a device is being reopened).
pub struct UnavailableSink {
    pub rate: f64,
    pub center: f64,
}

impl TxSink for UnavailableSink {
    fn kind(&self) -> TxKind {
        TxKind::Iq
    }
    fn sample_rate(&self) -> f64 {
        self.rate
    }
    fn center(&self) -> f64 {
        self.center
    }
    fn key_up(&mut self) -> Result<()> {
        Err(crate::DeviceError::Config(
            "transmitter unavailable while the device is reopened".into(),
        ))
    }
    fn write_iq(&mut self, _iq: &[C32]) -> Result<()> {
        Ok(())
    }
    fn write_audio(&mut self, _audio: &[f32]) -> Result<()> {
        Ok(())
    }
    fn key_down(&mut self) -> Result<()> {
        Ok(())
    }
}

enum Writer {
    Wav(hound::WavWriter<BufWriter<File>>),
    Cf32(BufWriter<File>),
}

/// File sink: `.wav` → mono 16-bit audio; anything else → raw cf32 IQ.
pub struct FileTxSink {
    path: PathBuf,
    rate: f64,
    center: f64,
    w: Option<Writer>,
    /// Silence between transmissions so receivers see separate bursts.
    gap: usize,
    transmissions: u64,
}

fn io_err(path: &Path, e: impl std::fmt::Display) -> DeviceError {
    DeviceError::Driver(format!("{}: {e}", path.display()))
}

impl FileTxSink {
    pub fn create(path: &Path, rate: f64, center: f64) -> Result<Self> {
        let w = if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: rate.round() as u32,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            Writer::Wav(hound::WavWriter::create(path, spec).map_err(|e| io_err(path, e))?)
        } else {
            Writer::Cf32(BufWriter::new(
                File::create(path).map_err(|e| io_err(path, e))?,
            ))
        };
        Ok(Self {
            path: path.to_path_buf(),
            rate,
            center,
            w: Some(w),
            gap: (rate * 0.3) as usize,
            transmissions: 0,
        })
    }

    pub fn transmissions(&self) -> u64 {
        self.transmissions
    }

    fn silence(&mut self) -> Result<()> {
        let n = self.gap;
        match self.w.as_mut() {
            Some(Writer::Wav(w)) => {
                for _ in 0..n {
                    w.write_sample(0i16).map_err(|e| io_err(&self.path, e))?;
                }
            }
            Some(Writer::Cf32(w)) => {
                let zeros = vec![0u8; 8 * n];
                w.write_all(&zeros).map_err(|e| io_err(&self.path, e))?;
            }
            None => {}
        }
        Ok(())
    }
}

impl TxSink for FileTxSink {
    fn kind(&self) -> TxKind {
        match self.w {
            Some(Writer::Wav(_)) => TxKind::Audio,
            _ => TxKind::Iq,
        }
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn center(&self) -> f64 {
        self.center
    }

    fn key_up(&mut self) -> Result<()> {
        self.transmissions += 1;
        self.silence()
    }

    fn write_iq(&mut self, iq: &[C32]) -> Result<()> {
        match self.w.as_mut() {
            Some(Writer::Cf32(w)) => {
                let mut b = Vec::with_capacity(iq.len() * 8);
                for x in iq {
                    b.extend(x.re.to_le_bytes());
                    b.extend(x.im.to_le_bytes());
                }
                w.write_all(&b).map_err(|e| io_err(&self.path, e))
            }
            _ => Err(DeviceError::Config("IQ written to an audio sink".into())),
        }
    }

    fn write_audio(&mut self, audio: &[f32]) -> Result<()> {
        match self.w.as_mut() {
            Some(Writer::Wav(w)) => {
                for &a in audio {
                    w.write_sample((a.clamp(-1.0, 1.0) * 32000.0) as i16)
                        .map_err(|e| io_err(&self.path, e))?;
                }
                Ok(())
            }
            _ => Err(DeviceError::Config("audio written to an IQ sink".into())),
        }
    }

    fn key_down(&mut self) -> Result<()> {
        self.silence()?;
        match self.w.as_mut() {
            Some(Writer::Wav(w)) => w.flush().map_err(|e| io_err(&self.path, e)),
            Some(Writer::Cf32(w)) => w.flush().map_err(|e| io_err(&self.path, e)),
            None => Ok(()),
        }
    }
}

impl Drop for FileTxSink {
    fn drop(&mut self) {
        if let Some(Writer::Wav(w)) = self.w.take() {
            let _ = w.finalize();
        }
    }
}
