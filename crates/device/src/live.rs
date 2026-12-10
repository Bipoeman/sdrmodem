//! Shared plumbing for live SDR sources: the capture ring buffer, the control interface and
//! device discovery.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::params::{ParamDesc, ParamValue};
use crate::{DeviceError, Result, SampleBuf, SampleSource, StreamInfo, StreamKind, C32};

/// Thread-safe control of a running device (GUI, rigctld, CLI all go through this).
pub trait DeviceControl: Send + Sync {
    fn params(&self) -> Vec<ParamDesc>;
    fn get_param(&self, id: &str) -> Option<ParamValue>;
    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()>;
    fn center_freq(&self) -> f64;
    /// Retune; returns the frequency actually set.
    fn set_center_freq(&self, hz: f64) -> Result<f64>;
    fn sample_rate(&self) -> f64;
    /// Supported sample rates (for the GUI selector).
    fn sample_rates(&self) -> Vec<f64>;
    /// Samples lost because the DSP thread did not keep up (ring overflow) or the driver
    /// reported drops.
    fn dropped_samples(&self) -> u64;
}

/// Counters shared between the capture callback and everyone else.
#[derive(Default, Debug)]
pub struct CaptureStats {
    pub dropped: AtomicU64,
    pub received: AtomicU64,
    /// Set when the driver stops delivering (device unplugged, async read returned).
    pub stopped: AtomicBool,
}

/// Producer half, owned by the driver callback.
pub struct CaptureSink {
    prod: rtrb::Producer<C32>,
    pub stats: Arc<CaptureStats>,
}

impl CaptureSink {
    /// Push samples produced by `fill(chunk)`; drops (and counts) what does not fit.
    #[inline]
    pub fn push_with(&mut self, n: usize, mut fill: impl FnMut(usize) -> C32) {
        self.stats.received.fetch_add(n as u64, Ordering::Relaxed);
        let free = self.prod.slots();
        let take = n.min(free);
        if take < n {
            self.stats
                .dropped
                .fetch_add((n - take) as u64, Ordering::Relaxed);
        }
        if take == 0 {
            return;
        }
        if let Ok(mut chunk) = self.prod.write_chunk_uninit(take) {
            let (a, b) = chunk.as_mut_slices();
            for (i, slot) in a.iter_mut().chain(b.iter_mut()).enumerate() {
                slot.write(fill(i));
            }
            // SAFETY: every slot of both slices was initialised above.
            unsafe { chunk.commit_all() };
        }
    }
}

/// Consumer half: a [`SampleSource`] for the DSP thread.
pub struct RingSource {
    cons: rtrb::Consumer<C32>,
    info: StreamInfo,
    stats: Arc<CaptureStats>,
    /// Keeps the driver alive as long as the source exists.
    _driver: Box<dyn Send>,
}

/// Ring capacity in seconds of samples.
const RING_SECONDS: f64 = 0.5;

pub fn capture_ring(sample_rate: f64) -> (CaptureSink, rtrb::Consumer<C32>, Arc<CaptureStats>) {
    let cap = ((sample_rate * RING_SECONDS) as usize)
        .next_power_of_two()
        .max(1 << 16);
    let (prod, cons) = rtrb::RingBuffer::new(cap);
    let stats = Arc::new(CaptureStats::default());
    (
        CaptureSink {
            prod,
            stats: stats.clone(),
        },
        cons,
        stats,
    )
}

impl RingSource {
    pub fn new(
        cons: rtrb::Consumer<C32>,
        sample_rate: f64,
        center_freq: f64,
        stats: Arc<CaptureStats>,
        driver: Box<dyn Send>,
    ) -> Self {
        Self {
            cons,
            info: StreamInfo {
                kind: StreamKind::Iq,
                sample_rate,
                center_freq: Some(center_freq),
                len: None,
            },
            stats,
            _driver: driver,
        }
    }
}

impl SampleSource for RingSource {
    fn info(&self) -> StreamInfo {
        self.info.clone()
    }

    fn read(&mut self, max: usize, buf: &mut SampleBuf) -> Result<usize> {
        if !matches!(buf, SampleBuf::Complex(_)) {
            *buf = SampleBuf::Complex(Vec::new());
        }
        let SampleBuf::Complex(v) = buf else {
            unreachable!()
        };
        v.clear();
        // Wait for a reasonable block (~10 ms) so per-block overhead stays low, but never
        // longer than the timeout so the caller can check for shutdown.
        let want = max.min((self.info.sample_rate / 100.0) as usize).max(1);
        let deadline = Instant::now() + Duration::from_millis(250);
        while self.cons.slots() < want {
            if self.stats.stopped.load(Ordering::Relaxed) && self.cons.slots() == 0 {
                return Ok(0);
            }
            if Instant::now() >= deadline {
                if self.cons.slots() == 0 {
                    return Err(DeviceError::Timeout);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let n = self.cons.slots().min(max);
        if let Ok(chunk) = self.cons.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            v.extend_from_slice(a);
            v.extend_from_slice(b);
            chunk.commit_all();
        }
        Ok(v.len())
    }
}

/// A device found by discovery.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceListing {
    /// Backend kind as used in profiles ("rtlsdr", "airspy").
    pub kind: &'static str,
    pub index: u32,
    pub serial: String,
    pub description: String,
}

/// What a profile asks for when opening a live device.
#[derive(Clone, Debug, Default)]
pub struct LiveOptions {
    /// Select by serial (exact or suffix match); otherwise by index; otherwise the first.
    pub serial: Option<String>,
    pub index: Option<u32>,
    pub sample_rate: Option<f64>,
    pub center_freq: f64,
    pub params: Vec<(String, ParamValue)>,
}

pub struct OpenedDevice {
    pub source: Box<dyn SampleSource>,
    pub control: Arc<dyn DeviceControl>,
    /// Transmitter, for TX-capable devices (Pluto).
    pub tx: Option<Box<dyn crate::tx::TxSink>>,
}

/// Apply profile parameters, validating against the backend's descriptions.
pub fn apply_params(ctl: &dyn DeviceControl, params: &[(String, ParamValue)]) -> Result<()> {
    let descs = ctl.params();
    for (id, v) in params {
        let d = descs.iter().find(|d| d.id == id).ok_or_else(|| {
            DeviceError::Config(format!("unknown parameter '{id}' for this device"))
        })?;
        let v = d.coerce(v).map_err(DeviceError::Config)?;
        ctl.set_param(id, &v)?;
    }
    Ok(())
}

/// Pick a listing by serial or index.
pub fn select<'a>(
    list: &'a [DeviceListing],
    opts: &LiveOptions,
    kind: &str,
) -> Result<&'a DeviceListing> {
    if list.is_empty() {
        return Err(DeviceError::NotFound(format!("no {kind} device found")));
    }
    if let Some(s) = &opts.serial {
        return list
            .iter()
            .find(|d| {
                d.serial.eq_ignore_ascii_case(s)
                    || d.serial
                        .to_ascii_lowercase()
                        .ends_with(&s.to_ascii_lowercase())
            })
            .ok_or_else(|| DeviceError::NotFound(format!("no {kind} with serial '{s}'")));
    }
    if let Some(i) = opts.index {
        return list
            .iter()
            .find(|d| d.index == i)
            .ok_or_else(|| DeviceError::NotFound(format!("no {kind} at index {i}")));
    }
    Ok(&list[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_roundtrip_and_overflow_count() {
        let (mut sink, cons, stats) = capture_ring(1000.0); // capacity rounds up to 65536
        let mut src = RingSource::new(cons, 1000.0, 1e6, stats.clone(), Box::new(()));
        sink.push_with(100, |i| C32::new(i as f32, 0.0));
        let mut buf = SampleBuf::Complex(Vec::new());
        assert_eq!(src.read(1000, &mut buf).unwrap(), 100);
        let SampleBuf::Complex(v) = &buf else {
            panic!()
        };
        assert_eq!(v[99].re, 99.0);
        sink.push_with(70_000, |_| C32::new(0.0, 0.0));
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 70_000 - 65_536);
        stats.stopped.store(true, Ordering::Relaxed);
        let mut total = 0;
        loop {
            let n = src.read(10_000, &mut buf).unwrap();
            if n == 0 {
                break;
            }
            total += n;
        }
        assert_eq!(total, 65_536);
    }

    #[test]
    fn empty_ring_times_out() {
        let (_sink, cons, stats) = capture_ring(1000.0);
        let mut src = RingSource::new(cons, 1000.0, 1e6, stats, Box::new(()));
        let mut buf = SampleBuf::Complex(Vec::new());
        assert!(matches!(src.read(10, &mut buf), Err(DeviceError::Timeout)));
    }

    #[test]
    fn selection() {
        let l = vec![
            DeviceListing {
                kind: "rtlsdr",
                index: 0,
                serial: "00000001".into(),
                description: String::new(),
            },
            DeviceListing {
                kind: "rtlsdr",
                index: 1,
                serial: "ABCD0042".into(),
                description: String::new(),
            },
        ];
        let mut o = LiveOptions::default();
        assert_eq!(select(&l, &o, "rtl").unwrap().index, 0);
        o.serial = Some("42".into());
        assert_eq!(select(&l, &o, "rtl").unwrap().index, 1);
        o.serial = None;
        o.index = Some(1);
        assert_eq!(select(&l, &o, "rtl").unwrap().serial, "ABCD0042");
        o.index = Some(5);
        assert!(select(&l, &o, "rtl").is_err());
    }
}
