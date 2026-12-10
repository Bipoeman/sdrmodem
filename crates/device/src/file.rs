//! File sources: WAV and FLAC audio, raw IQ (cu8, cs8, cs16, cf32), SigMF recordings.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::{DeviceError, Result, SampleBuf, SampleSource, StreamInfo, StreamKind, C32};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFormat {
    Wav,
    Flac,
    Cu8,
    Cs8,
    Cs16,
    Cf32,
    SigMf,
}

impl FromStr for FileFormat {
    type Err = DeviceError;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "wav" => FileFormat::Wav,
            "flac" => FileFormat::Flac,
            "cu8" | "u8" => FileFormat::Cu8,
            "cs8" | "s8" | "ci8" => FileFormat::Cs8,
            "cs16" | "s16" | "ci16" => FileFormat::Cs16,
            "cf32" | "fc32" | "f32" => FileFormat::Cf32,
            "sigmf" | "sigmf-meta" | "sigmf-data" => FileFormat::SigMf,
            other => return Err(DeviceError::Format(other.to_string())),
        })
    }
}

impl FileFormat {
    pub fn from_path(p: &Path) -> Option<Self> {
        p.extension()
            .and_then(|e| e.to_str())
            .and_then(|e| e.parse().ok())
    }
}

/// Which audio channel to use from a multi-channel file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioChannel {
    #[default]
    Left,
    Right,
    Mix,
    /// Treat a stereo file as I (left) / Q (right).
    Iq,
}

impl FromStr for AudioChannel {
    type Err = DeviceError;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "left" | "l" | "0" => AudioChannel::Left,
            "right" | "r" | "1" => AudioChannel::Right,
            "mix" | "mono" => AudioChannel::Mix,
            "iq" => AudioChannel::Iq,
            other => {
                return Err(DeviceError::Config(format!(
                    "unknown audio channel '{other}'"
                )))
            }
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct FileOptions {
    /// Override the format (otherwise from the extension).
    pub format: Option<FileFormat>,
    /// Required for raw IQ; overrides the file header otherwise.
    pub sample_rate: Option<f64>,
    pub center_freq: Option<f64>,
    pub channel: AudioChannel,
}

enum Inner {
    Wav {
        reader: hound::WavReader<BufReader<File>>,
        int_scale: Option<f32>,
    },
    Flac {
        reader: claxon::FlacReader<File>,
        scale: f32,
        pending: Vec<i32>,
        pos: usize,
        block: Vec<i32>,
    },
    Raw {
        reader: BufReader<File>,
        format: FileFormat,
        bytes: Vec<u8>,
    },
}

pub struct FileSource {
    inner: Inner,
    info: StreamInfo,
    channels: usize,
    channel: AudioChannel,
    path: PathBuf,
}

fn io_err(path: &Path, e: std::io::Error) -> DeviceError {
    DeviceError::Io {
        path: path.display().to_string(),
        source: e,
    }
}

impl FileSource {
    pub fn open(path: impl AsRef<Path>, opts: &FileOptions) -> Result<Self> {
        let path = path.as_ref();
        let format = opts
            .format
            .or_else(|| FileFormat::from_path(path))
            .ok_or_else(|| {
                DeviceError::Format(format!("cannot infer format of {}", path.display()))
            })?;
        let iq_audio = opts.channel == AudioChannel::Iq;
        match format {
            FileFormat::Wav => {
                let reader = hound::WavReader::open(path).map_err(|e| match e {
                    hound::Error::IoError(e) => io_err(path, e),
                    other => DeviceError::Format(format!("{}: {other}", path.display())),
                })?;
                let spec = reader.spec();
                let channels = spec.channels as usize;
                let int_scale = match spec.sample_format {
                    hound::SampleFormat::Int => {
                        Some(1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32)
                    }
                    hound::SampleFormat::Float => None,
                };
                let frames = reader.duration() as u64;
                Self::finish(
                    Inner::Wav { reader, int_scale },
                    path,
                    channels,
                    opts,
                    spec.sample_rate as f64,
                    Some(frames),
                    iq_audio,
                )
            }
            FileFormat::Flac => {
                let reader = claxon::FlacReader::open(path)
                    .map_err(|e| DeviceError::Format(format!("{}: {e}", path.display())))?;
                let si = reader.streaminfo();
                let scale = 1.0 / (1u64 << (si.bits_per_sample - 1)) as f32;
                Self::finish(
                    Inner::Flac {
                        reader,
                        scale,
                        pending: Vec::new(),
                        pos: 0,
                        block: Vec::new(),
                    },
                    path,
                    si.channels as usize,
                    opts,
                    si.sample_rate as f64,
                    si.samples,
                    iq_audio,
                )
            }
            FileFormat::Cu8 | FileFormat::Cs8 | FileFormat::Cs16 | FileFormat::Cf32 => {
                let rate = opts.sample_rate.ok_or_else(|| {
                    DeviceError::Config("raw IQ files need a sample rate (--sample-rate)".into())
                })?;
                Self::open_raw(path, format, rate, opts.center_freq)
            }
            FileFormat::SigMf => Self::open_sigmf(path, opts),
        }
    }

    fn finish(
        inner: Inner,
        path: &Path,
        channels: usize,
        opts: &FileOptions,
        header_rate: f64,
        len: Option<u64>,
        iq_audio: bool,
    ) -> Result<Self> {
        if iq_audio && channels < 2 {
            return Err(DeviceError::Config(
                "IQ from audio needs a stereo file".into(),
            ));
        }
        if opts.channel == AudioChannel::Right && channels < 2 {
            return Err(DeviceError::Config(
                "right channel requested from a mono file".into(),
            ));
        }
        Ok(Self {
            inner,
            info: StreamInfo {
                kind: if iq_audio {
                    StreamKind::Iq
                } else {
                    StreamKind::Audio
                },
                sample_rate: opts.sample_rate.unwrap_or(header_rate),
                center_freq: opts.center_freq,
                len,
            },
            channels,
            channel: opts.channel,
            path: path.to_path_buf(),
        })
    }

    fn open_raw(path: &Path, format: FileFormat, rate: f64, center: Option<f64>) -> Result<Self> {
        let f = File::open(path).map_err(|e| io_err(path, e))?;
        let bytes_per = match format {
            FileFormat::Cu8 | FileFormat::Cs8 => 2,
            FileFormat::Cs16 => 4,
            _ => 8,
        };
        let len = f.metadata().ok().map(|m| m.len() / bytes_per);
        Ok(Self {
            inner: Inner::Raw {
                reader: BufReader::with_capacity(1 << 16, f),
                format,
                bytes: Vec::new(),
            },
            info: StreamInfo {
                kind: StreamKind::Iq,
                sample_rate: rate,
                center_freq: center,
                len,
            },
            channels: 2,
            channel: AudioChannel::Iq,
            path: path.to_path_buf(),
        })
    }

    fn open_sigmf(path: &Path, opts: &FileOptions) -> Result<Self> {
        let meta_path = path.with_extension("sigmf-meta");
        let data_path = path.with_extension("sigmf-data");
        let text = std::fs::read_to_string(&meta_path).map_err(|e| io_err(&meta_path, e))?;
        let meta: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| DeviceError::Format(format!("{}: {e}", meta_path.display())))?;
        let global = &meta["global"];
        let dt = global["core:datatype"]
            .as_str()
            .ok_or_else(|| DeviceError::Format("SigMF: missing core:datatype".into()))?;
        let format = match dt {
            "cf32_le" | "cf32" => FileFormat::Cf32,
            "ci16_le" | "ci16" => FileFormat::Cs16,
            "ci8" => FileFormat::Cs8,
            "cu8" => FileFormat::Cu8,
            other => {
                return Err(DeviceError::Format(format!(
                    "SigMF datatype {other} not supported"
                )))
            }
        };
        let rate = opts
            .sample_rate
            .or_else(|| global["core:sample_rate"].as_f64())
            .ok_or_else(|| DeviceError::Format("SigMF: missing core:sample_rate".into()))?;
        let center = opts
            .center_freq
            .or_else(|| meta["captures"][0]["core:frequency"].as_f64());
        Self::open_raw(&data_path, format, rate, center)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SampleSource for FileSource {
    fn info(&self) -> StreamInfo {
        self.info.clone()
    }

    fn read(&mut self, max: usize, buf: &mut SampleBuf) -> Result<usize> {
        if !matches!(
            (&*buf, self.info.kind),
            (SampleBuf::Real(_), StreamKind::Audio) | (SampleBuf::Complex(_), StreamKind::Iq)
        ) {
            *buf = SampleBuf::for_kind(self.info.kind);
        }
        match buf {
            SampleBuf::Real(v) => v.clear(),
            SampleBuf::Complex(v) => v.clear(),
        }
        let ch = self.channels;
        let mut frame = vec![0f32; ch];
        let channel = self.channel;
        let path = &self.path;
        {
            match &mut self.inner {
                Inner::Wav { reader, int_scale } => {
                    let want = max * ch;
                    let mut i = 0;
                    match int_scale {
                        Some(scale) => {
                            for s in reader.samples::<i32>().take(want) {
                                let s = s.map_err(|e| DeviceError::Format(e.to_string()))?;
                                frame[i] = s as f32 * *scale;
                                i += 1;
                                if i == ch {
                                    emit_frame(channel, &frame, buf);
                                    i = 0;
                                }
                            }
                        }
                        None => {
                            for s in reader.samples::<f32>().take(want) {
                                frame[i] = s.map_err(|e| DeviceError::Format(e.to_string()))?;
                                i += 1;
                                if i == ch {
                                    emit_frame(channel, &frame, buf);
                                    i = 0;
                                }
                            }
                        }
                    }
                }
                Inner::Flac {
                    reader,
                    scale,
                    pending,
                    pos,
                    block,
                } => {
                    while buf.len() < max {
                        if *pos >= pending.len() {
                            let mut blocks = reader.blocks();
                            let b = blocks
                                .read_next_or_eof(std::mem::take(block))
                                .map_err(|e| DeviceError::Format(e.to_string()))?;
                            let Some(b) = b else { break };
                            pending.clear();
                            for n in 0..b.duration() {
                                for c in 0..ch as u32 {
                                    pending.push(b.sample(c, n));
                                }
                            }
                            *block = b.into_buffer();
                            *pos = 0;
                            if pending.is_empty() {
                                break;
                            }
                        }
                        let take = ((pending.len() - *pos) / ch).min(max - buf.len());
                        for f in 0..take {
                            for c in 0..ch {
                                frame[c] = pending[*pos + f * ch + c] as f32 * *scale;
                            }
                            emit_frame(channel, &frame, buf);
                        }
                        *pos += take * ch;
                    }
                }
                Inner::Raw {
                    reader,
                    format,
                    bytes,
                } => {
                    let bps = match format {
                        FileFormat::Cu8 | FileFormat::Cs8 => 2,
                        FileFormat::Cs16 => 4,
                        _ => 8,
                    };
                    bytes.resize(max * bps, 0);
                    let mut filled = 0;
                    while filled < bytes.len() {
                        let n = reader
                            .read(&mut bytes[filled..])
                            .map_err(|e| io_err(path, e))?;
                        if n == 0 {
                            break;
                        }
                        filled += n;
                    }
                    let SampleBuf::Complex(v) = buf else {
                        unreachable!()
                    };
                    for c in bytes[..filled - filled % bps].chunks_exact(bps) {
                        v.push(match format {
                            FileFormat::Cu8 => C32::new(
                                (c[0] as f32 - 127.5) / 128.0,
                                (c[1] as f32 - 127.5) / 128.0,
                            ),
                            FileFormat::Cs8 => {
                                C32::new(c[0] as i8 as f32 / 128.0, c[1] as i8 as f32 / 128.0)
                            }
                            FileFormat::Cs16 => C32::new(
                                i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                                i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                            ),
                            _ => C32::new(
                                f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                                f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                            ),
                        });
                    }
                }
            }
        }
        Ok(buf.len())
    }
}

/// Select/mix channels from an interleaved frame into the output buffer.
fn emit_frame(channel: AudioChannel, frame: &[f32], buf: &mut SampleBuf) {
    match buf {
        SampleBuf::Real(v) => v.push(match channel {
            AudioChannel::Left | AudioChannel::Iq => frame[0],
            AudioChannel::Right => frame[1],
            AudioChannel::Mix => frame.iter().sum::<f32>() / frame.len() as f32,
        }),
        SampleBuf::Complex(v) => v.push(C32::new(frame[0], frame[1])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("sdrmodem-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn wav_mono_roundtrip() {
        let p = tmp("mono.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 22050,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&p, spec).unwrap();
        for i in 0..1000i32 {
            w.write_sample((i * 30 - 15000) as i16).unwrap();
        }
        w.finalize().unwrap();
        let mut src = FileSource::open(&p, &FileOptions::default()).unwrap();
        assert_eq!(src.info().sample_rate, 22050.0);
        assert_eq!(src.info().kind, StreamKind::Audio);
        let mut buf = SampleBuf::Real(Vec::new());
        let mut total = 0;
        loop {
            let n = src.read(300, &mut buf).unwrap();
            if n == 0 {
                break;
            }
            total += n;
        }
        assert_eq!(total, 1000);
        std::fs::remove_file(p).ok();
    }

    #[test]
    fn stereo_right_channel() {
        let p = tmp("stereo.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&p, spec).unwrap();
        for _ in 0..10 {
            w.write_sample(1000i16).unwrap();
            w.write_sample(-16384i16).unwrap();
        }
        w.finalize().unwrap();
        let opts = FileOptions {
            channel: AudioChannel::Right,
            ..Default::default()
        };
        let mut src = FileSource::open(&p, &opts).unwrap();
        let mut buf = SampleBuf::Real(Vec::new());
        src.read(100, &mut buf).unwrap();
        let SampleBuf::Real(v) = buf else { panic!() };
        assert_eq!(v.len(), 10);
        assert!(v.iter().all(|&x| (x + 0.5).abs() < 1e-6));
        std::fs::remove_file(p).ok();
    }

    #[test]
    fn raw_cu8_and_cs16() {
        let p = tmp("x.cu8");
        std::fs::write(&p, [255u8, 0, 128, 128, 0, 255]).unwrap();
        let opts = FileOptions {
            sample_rate: Some(1e6),
            ..Default::default()
        };
        let mut src = FileSource::open(&p, &opts).unwrap();
        assert_eq!(src.info().kind, StreamKind::Iq);
        let mut buf = SampleBuf::Complex(Vec::new());
        assert_eq!(src.read(10, &mut buf).unwrap(), 3);
        let SampleBuf::Complex(v) = &buf else {
            panic!()
        };
        assert!(v[0].re > 0.99 && v[0].im < -0.99);
        std::fs::remove_file(&p).ok();

        let p = tmp("x.cs16");
        let mut b = Vec::new();
        b.extend(16384i16.to_le_bytes());
        b.extend((-32768i16).to_le_bytes());
        std::fs::write(&p, b).unwrap();
        let mut src = FileSource::open(&p, &opts).unwrap();
        src.read(10, &mut buf).unwrap();
        let SampleBuf::Complex(v) = &buf else {
            panic!()
        };
        assert_eq!(v[0], C32::new(0.5, -1.0));
        std::fs::remove_file(p).ok();
    }

    #[test]
    fn sigmf_meta() {
        let base = tmp("rec");
        std::fs::write(
            base.with_extension("sigmf-meta"),
            r#"{"global":{"core:datatype":"cf32_le","core:sample_rate":48000,"core:version":"1.0.0"},
               "captures":[{"core:sample_start":0,"core:frequency":144390000}],"annotations":[]}"#,
        )
        .unwrap();
        let mut b = Vec::new();
        for v in [0.25f32, -0.5, 1.0, 0.0] {
            b.extend(v.to_le_bytes());
        }
        std::fs::write(base.with_extension("sigmf-data"), b).unwrap();
        let mut src =
            FileSource::open(base.with_extension("sigmf-meta"), &FileOptions::default()).unwrap();
        let info = src.info();
        assert_eq!(info.sample_rate, 48000.0);
        assert_eq!(info.center_freq, Some(144_390_000.0));
        let mut buf = SampleBuf::Complex(Vec::new());
        assert_eq!(src.read(10, &mut buf).unwrap(), 2);
        std::fs::remove_file(base.with_extension("sigmf-meta")).ok();
        std::fs::remove_file(base.with_extension("sigmf-data")).ok();
    }

    #[test]
    fn raw_without_rate_errors() {
        let p = tmp("norate.cf32");
        std::fs::write(&p, [0u8; 8]).unwrap();
        assert!(FileSource::open(&p, &FileOptions::default()).is_err());
        std::fs::remove_file(p).ok();
    }
}
