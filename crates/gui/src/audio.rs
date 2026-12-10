//! Demodulated audio output: one channel's discriminator audio → default output device.
//!
//! The engine writes audio at the channel rate into a lock-free ring; the cpal callback reads
//! it, resamples linearly to the device rate and duplicates it to all output channels.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};

pub struct AudioOut {
    _stream: cpal::Stream,
}

/// Linear-interpolating resampler state, owned by the audio callback.
struct Resampler {
    cons: rtrb::Consumer<f32>,
    step: f64,
    pos: f64,
    a: f32,
    b: f32,
    volume: f32,
    /// Light high-pass to remove discriminator DC (carrier offset).
    dc: f32,
}

impl Resampler {
    fn next(&mut self) -> f32 {
        while self.pos >= 1.0 {
            self.pos -= 1.0;
            self.a = self.b;
            self.b = match self.cons.pop() {
                Ok(x) => x,
                // Underrun: fade towards silence.
                Err(_) => self.b * 0.95,
            };
        }
        let y = self.a + (self.b - self.a) * self.pos as f32;
        self.pos += self.step;
        self.dc += 0.001 * (y - self.dc);
        ((y - self.dc) * self.volume).clamp(-1.0, 1.0)
    }
}

impl AudioOut {
    /// Start playback. Returns the producer the engine should write `audio_rate` samples into.
    pub fn start(audio_rate: f64, volume: f32) -> anyhow::Result<(Self, rtrb::Producer<f32>)> {
        let host = cpal::default_host();
        let dev = host
            .default_output_device()
            .ok_or_else(|| anyhow::anyhow!("no audio output device"))?;
        let supported = dev.default_output_config()?;
        let fmt = supported.sample_format();
        let config = supported.config();
        let device_rate = config.sample_rate;
        // ~0.5 s of buffering.
        let (prod, cons) = rtrb::RingBuffer::new((audio_rate / 2.0) as usize);
        let rs = Resampler {
            cons,
            step: audio_rate / device_rate as f64,
            pos: 0.0,
            a: 0.0,
            b: 0.0,
            volume,
            dc: 0.0,
        };
        let stream = match fmt {
            cpal::SampleFormat::F32 => build::<f32>(&dev, config, rs)?,
            cpal::SampleFormat::I16 => build::<i16>(&dev, config, rs)?,
            cpal::SampleFormat::U16 => build::<u16>(&dev, config, rs)?,
            cpal::SampleFormat::I32 => build::<i32>(&dev, config, rs)?,
            other => anyhow::bail!("unsupported audio sample format {other:?}"),
        };
        stream.play()?;
        Ok((Self { _stream: stream }, prod))
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    mut rs: Resampler,
) -> anyhow::Result<cpal::Stream> {
    let channels = config.channels.max(1) as usize;
    let stream = dev.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(channels) {
                let v = T::from_sample(rs.next());
                frame.iter_mut().for_each(|s| *s = v);
            }
        },
        |e| tracing::warn!("audio output: {e}"),
        None,
    )?;
    Ok(stream)
}
