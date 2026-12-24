//! rtl_tcp client: an RTL-SDR on another machine served by `rtl_tcp` (or a compatible server).
//!
//! Protocol: after connecting, the server sends a 12-byte header ("RTL0", tuner type and gain
//! count, big-endian) and then streams interleaved unsigned 8-bit IQ. Commands are 5 bytes:
//! a command byte and a big-endian u32 argument.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::live::{
    apply_params, capture_ring, CaptureSink, CaptureStats, DeviceControl, LiveOptions,
    OpenedDevice, RingSource,
};
use crate::net;
use crate::params::{ParamDesc, ParamKind, ParamValue};
use crate::{DeviceError, Result, C32};

pub const DEFAULT_PORT: u16 = 1234;
pub const DEFAULT_ADDR: &str = "127.0.0.1:1234";
pub use crate::rtlsdr::{DEFAULT_RATE, SAMPLE_RATES};

const CMD_FREQ: u8 = 0x01;
const CMD_SAMPLE_RATE: u8 = 0x02;
const CMD_GAIN_MODE: u8 = 0x03;
const CMD_GAIN: u8 = 0x04;
const CMD_FREQ_CORRECTION: u8 = 0x05;
const CMD_AGC: u8 = 0x08;
const CMD_DIRECT_SAMPLING: u8 = 0x09;
const CMD_OFFSET_TUNING: u8 = 0x0a;
const CMD_BIAS_TEE: u8 = 0x0e;

/// Tuner names and gain steps (tenths of dB) as librtlsdr reports them, by rtl_tcp tuner type.
fn tuner(t: u32) -> (&'static str, &'static [i32]) {
    match t {
        1 => (
            "E4000",
            &[
                -10, 15, 40, 65, 90, 115, 140, 165, 190, 215, 240, 290, 340, 420,
            ],
        ),
        2 => ("FC0012", &[-99, -40, 71, 179, 192]),
        3 => (
            "FC0013",
            &[
                -99, -73, -65, -63, -60, -58, -54, 58, 61, 63, 65, 67, 68, 70, 71, 179, 181, 182,
                184, 186, 188, 191, 197,
            ],
        ),
        4 => ("FC2580", &[0]),
        5 | 6 => (
            if t == 5 { "R820T" } else { "R828D" },
            &[
                0, 9, 14, 27, 37, 77, 87, 125, 144, 157, 166, 197, 207, 229, 254, 280, 297, 328,
                338, 364, 372, 386, 402, 421, 434, 439, 445, 480, 496,
            ],
        ),
        _ => ("unknown tuner", &[]),
    }
}

struct State {
    center: f64,
    values: Vec<(String, ParamValue)>,
}

struct Control {
    /// Write half (a clone of the socket); the receive thread owns the read half.
    cmd: Mutex<TcpStream>,
    gains_db: Vec<f64>,
    rate: f64,
    state: Mutex<State>,
    stats: Arc<CaptureStats>,
}

impl Control {
    fn send(&self, cmd: u8, arg: u32) -> Result<()> {
        let mut b = [0u8; 5];
        b[0] = cmd;
        b[1..].copy_from_slice(&arg.to_be_bytes());
        self.cmd
            .lock()
            .unwrap()
            .write_all(&b)
            .map_err(|e| DeviceError::Driver(format!("rtl_tcp: sending command: {e}")))
    }

    fn descs(&self) -> Vec<ParamDesc> {
        let max = self.gains_db.last().copied().unwrap_or(50.0);
        vec![
            ParamDesc {
                id: "gain_mode",
                label: "Gain mode",
                group: "Gain",
                kind: ParamKind::Choice(vec!["auto".into(), "manual".into()]),
                unit: "",
                tooltip: "Tuner AGC (auto) or a fixed tuner gain (manual)",
                default: ParamValue::Text("manual".into()),
                visible_when: None,
            },
            ParamDesc {
                id: "tuner_gain",
                label: "Tuner gain",
                group: "Gain",
                kind: ParamKind::Float {
                    min: self.gains_db.first().copied().unwrap_or(0.0).min(0.0),
                    max,
                    values: (!self.gains_db.is_empty()).then(|| self.gains_db.clone()),
                },
                unit: "dB",
                tooltip: "Fixed tuner gain; snaps to the steps the remote tuner supports",
                default: ParamValue::Float(
                    self.gains_db
                        .iter()
                        .copied()
                        .find(|g| *g >= 30.0)
                        .unwrap_or(max.min(30.0)),
                ),
                visible_when: Some(("gain_mode", "manual")),
            },
            ParamDesc {
                id: "rtl_agc",
                label: "RTL AGC",
                group: "Gain",
                kind: ParamKind::Bool,
                unit: "",
                tooltip: "RTL2832 digital AGC. Usually best left off for packet",
                default: ParamValue::Bool(false),
                visible_when: None,
            },
            ParamDesc {
                id: "ppm",
                label: "Frequency correction",
                group: "Tuning",
                kind: ParamKind::Int {
                    min: -200,
                    max: 200,
                },
                unit: "ppm",
                tooltip: "Crystal error correction of the remote dongle",
                default: ParamValue::Int(0),
                visible_when: None,
            },
            ParamDesc {
                id: "offset_tuning",
                label: "Offset tuning",
                group: "Tuning",
                kind: ParamKind::Bool,
                unit: "",
                tooltip: "E4000 tuners only: move the DC spike out of the passband",
                default: ParamValue::Bool(false),
                visible_when: None,
            },
            ParamDesc {
                id: "direct_sampling",
                label: "Direct sampling",
                group: "Tuning",
                kind: ParamKind::Choice(vec!["off".into(), "i".into(), "q".into()]),
                unit: "",
                tooltip: "HF reception on modified/V3 dongles (Q branch on RTL-SDR Blog V3)",
                default: ParamValue::Text("off".into()),
                visible_when: None,
            },
            ParamDesc {
                id: "bias_tee",
                label: "Bias-T",
                group: "Hardware",
                kind: ParamKind::Bool,
                unit: "",
                tooltip: "Supply 4.5 V on the remote antenna input (for LNAs); needs a server \
                          that supports it. Never into a shorted antenna!",
                default: ParamValue::Bool(false),
                visible_when: None,
            },
        ]
    }

    fn value(&self, st: &State, id: &str) -> Option<ParamValue> {
        st.values
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
            .or_else(|| {
                self.descs()
                    .into_iter()
                    .find(|d| d.id == id)
                    .map(|d| d.default)
            })
    }
}

impl DeviceControl for Control {
    fn params(&self) -> Vec<ParamDesc> {
        self.descs()
    }

    fn get_param(&self, id: &str) -> Option<ParamValue> {
        let st = self.state.lock().unwrap();
        self.value(&st, id)
    }

    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()> {
        let desc = self
            .descs()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| DeviceError::Config(format!("unknown rtl_tcp parameter '{id}'")))?;
        let v = desc.coerce(value).map_err(DeviceError::Config)?;
        let mut st = self.state.lock().unwrap();
        let tenths = |g: f64| (g * 10.0).round() as i32 as u32;
        match id {
            "gain_mode" => {
                let manual = v.as_text() == Some("manual");
                self.send(CMD_GAIN_MODE, manual as u32)?;
                if manual {
                    let g = self
                        .value(&st, "tuner_gain")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(30.0);
                    self.send(CMD_GAIN, tenths(g))?;
                }
            }
            "tuner_gain" => {
                self.send(CMD_GAIN_MODE, 1)?;
                self.send(CMD_GAIN, tenths(v.as_f64().unwrap_or(0.0)))?;
            }
            "rtl_agc" => self.send(CMD_AGC, v.as_bool().unwrap_or(false) as u32)?,
            "ppm" => self.send(CMD_FREQ_CORRECTION, v.as_i64().unwrap_or(0) as i32 as u32)?,
            "offset_tuning" => self.send(CMD_OFFSET_TUNING, v.as_bool().unwrap_or(false) as u32)?,
            "direct_sampling" => {
                let m = match v.as_text() {
                    Some("i") => 1,
                    Some("q") => 2,
                    _ => 0,
                };
                self.send(CMD_DIRECT_SAMPLING, m)?;
            }
            "bias_tee" => self.send(CMD_BIAS_TEE, v.as_bool().unwrap_or(false) as u32)?,
            _ => unreachable!(),
        }
        st.values.retain(|(k, _)| k != id);
        st.values.push((id.to_string(), v));
        Ok(())
    }

    fn center_freq(&self) -> f64 {
        self.state.lock().unwrap().center
    }

    fn set_center_freq(&self, hz: f64) -> Result<f64> {
        if !(0.0..=u32::MAX as f64).contains(&hz) {
            return Err(DeviceError::Config(format!("frequency {hz} out of range")));
        }
        let mut st = self.state.lock().unwrap();
        self.send(CMD_FREQ, hz.round() as u32)?;
        st.center = hz.round();
        Ok(st.center)
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn sample_rates(&self) -> Vec<f64> {
        SAMPLE_RATES.to_vec()
    }

    fn dropped_samples(&self) -> u64 {
        self.stats.dropped.load(Ordering::Relaxed)
    }
}

/// Owns the connection and the receive thread; dropping it disconnects.
struct Driver {
    sock: TcpStream,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.sock.shutdown(Shutdown::Both);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Convert unsigned 8-bit IQ pairs (centred on 127.5) and push them.
fn push_u8(sink: &mut CaptureSink, b: &[u8]) {
    sink.push_with(b.len() / 2, |i| {
        C32::new(
            (b[2 * i] as f32 - 127.5) * (1.0 / 127.5),
            (b[2 * i + 1] as f32 - 127.5) * (1.0 / 127.5),
        )
    });
}

fn rx_loop(mut sock: TcpStream, mut sink: CaptureSink, stop: Arc<AtomicBool>, addr: String) {
    let mut buf = vec![0u8; 256 * 1024];
    // An odd byte left over from the previous read (I without its Q).
    let mut carry: Option<u8> = None;
    loop {
        let start = carry.is_some() as usize;
        if let Some(b) = carry.take() {
            buf[0] = b;
        }
        match sock.read(&mut buf[start..]) {
            Ok(0) => {
                if !stop.load(Ordering::Relaxed) {
                    tracing::error!(server = %addr, "rtl_tcp: connection closed by the server");
                }
                break;
            }
            Ok(n) => {
                let n = start + n;
                let even = n & !1;
                push_u8(&mut sink, &buf[..even]);
                if even < n {
                    carry = Some(buf[even]);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if !stop.load(Ordering::Relaxed) {
                    tracing::error!(server = %addr, "rtl_tcp: connection lost: {e}");
                }
                break;
            }
        }
    }
    sink.stats.stopped.store(true, Ordering::Relaxed);
}

pub fn open(opts: &LiveOptions) -> Result<OpenedDevice> {
    let addr = opts
        .serial
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ADDR.to_string());
    let mut sock = net::connect(&addr, DEFAULT_PORT, "rtl_tcp server")?;
    sock.set_read_timeout(Some(net::CONNECT_TIMEOUT)).ok();
    let mut hdr = [0u8; 12];
    net::read_exact(&mut sock, &mut hdr, "rtl_tcp header")?;
    if &hdr[..4] != b"RTL0" {
        return Err(DeviceError::Driver(format!(
            "{addr} is not an rtl_tcp server (header {:02x?})",
            &hdr[..4]
        )));
    }
    let tuner_type = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
    let (tuner_name, steps) = tuner(tuner_type);
    sock.set_read_timeout(None).ok();

    let rate = opts.sample_rate.unwrap_or(DEFAULT_RATE);
    if !(225_001.0..=3_200_000.0).contains(&rate) || (300_001.0..900_001.0).contains(&rate) {
        return Err(DeviceError::Config(format!(
            "rtl_tcp: sample rate {rate} not supported by an RTL-SDR (225-300 kHz or 0.9-3.2 MHz)"
        )));
    }
    let (sink, cons, stats) = capture_ring(rate);
    let ctl = Arc::new(Control {
        cmd: Mutex::new(
            sock.try_clone()
                .map_err(|e| DeviceError::Driver(format!("rtl_tcp: {e}")))?,
        ),
        gains_db: steps.iter().map(|g| *g as f64 / 10.0).collect(),
        rate,
        state: Mutex::new(State {
            center: opts.center_freq,
            values: Vec::new(),
        }),
        stats: stats.clone(),
    });
    ctl.send(CMD_SAMPLE_RATE, rate.round() as u32)?;
    ctl.set_center_freq(opts.center_freq)?;
    let mut params: Vec<(String, ParamValue)> =
        vec![("gain_mode".into(), ParamValue::Text("manual".into()))];
    params.extend(opts.params.iter().cloned());
    apply_params(ctl.as_ref(), &params)?;

    let stop = Arc::new(AtomicBool::new(false));
    let rx_sock = sock
        .try_clone()
        .map_err(|e| DeviceError::Driver(format!("rtl_tcp: {e}")))?;
    let (stop_t, addr_t) = (stop.clone(), addr.clone());
    let thread = std::thread::Builder::new()
        .name("rtltcp-rx".into())
        .spawn(move || rx_loop(rx_sock, sink, stop_t, addr_t))
        .map_err(|e| DeviceError::Driver(e.to_string()))?;
    tracing::info!(server = %addr, tuner = tuner_name, rate, center = opts.center_freq, "rtl_tcp streaming");
    let driver = Driver {
        sock,
        stop,
        thread: Some(thread),
    };
    Ok(OpenedDevice {
        source: Box::new(RingSource::new(
            cons,
            rate,
            opts.center_freq,
            stats,
            Box::new(driver),
        )),
        control: ctl,
        tx: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SampleBuf;
    use std::net::TcpListener;

    /// Minimal rtl_tcp server: header, then a constant IQ pattern; records received commands.
    type Recorded = Arc<Mutex<Vec<(u8, u32)>>>;

    fn fake_server(tuner_type: u32) -> (String, Recorded) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let cmds = Arc::new(Mutex::new(Vec::new()));
        let cmds_t = cmds.clone();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut hdr = b"RTL0".to_vec();
            hdr.extend_from_slice(&tuner_type.to_be_bytes());
            hdr.extend_from_slice(&29u32.to_be_bytes());
            s.write_all(&hdr).unwrap();
            let mut r = s.try_clone().unwrap();
            std::thread::spawn(move || {
                let mut c = [0u8; 5];
                while r.read_exact(&mut c).is_ok() {
                    cmds_t
                        .lock()
                        .unwrap()
                        .push((c[0], u32::from_be_bytes(c[1..].try_into().unwrap())));
                }
            });
            // I = 255 (≈ +1), Q = 0 (≈ -1); an odd-sized first write exercises the carry.
            let block: Vec<u8> = (0..8191)
                .map(|i| if i % 2 == 0 { 255 } else { 0 })
                .collect();
            if s.write_all(&block).is_err() {
                return;
            }
            // Then Q = 0 for the carried I, followed by (I = 0, Q = 255) pairs ≈ (-1, +1).
            let block: Vec<u8> = (0..8192)
                .map(|i| if i % 2 == 1 { 255 } else { 0 })
                .collect();
            if s.write_all(&[0]).is_err() {
                return;
            }
            while s.write_all(&block).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        (addr, cmds)
    }

    #[test]
    fn streams_and_sends_commands() {
        let (addr, cmds) = fake_server(5);
        let opts = LiveOptions {
            serial: Some(addr),
            sample_rate: Some(1_024_000.0),
            center_freq: 144_800_000.0,
            params: vec![("ppm".into(), ParamValue::Int(-3))],
            ..Default::default()
        };
        let mut dev = open(&opts).unwrap();
        let mut buf = SampleBuf::Complex(Vec::new());
        let mut got = Vec::new();
        while got.len() < 8000 {
            dev.source.read(4096, &mut buf).unwrap();
            let SampleBuf::Complex(v) = &buf else {
                panic!()
            };
            got.extend_from_slice(v);
        }
        // First 4095 samples are (+1, -1); the carried byte pairs with the next block.
        assert!((got[0].re - 1.0).abs() < 1e-6 && (got[0].im + 1.0).abs() < 1e-6);
        assert!((got[4094].re - 1.0).abs() < 1e-6);
        // Sample 4095: I = 255 (carried), Q = 0 from the second block's first byte.
        assert!((got[4095].re - 1.0).abs() < 1e-6 && (got[4095].im + 1.0).abs() < 1e-6);
        assert!((got[4096].re + 1.0).abs() < 1e-6 && (got[4096].im - 1.0).abs() < 1e-6);

        dev.control.set_center_freq(145_000_000.0).unwrap();
        dev.control
            .set_param("tuner_gain", &ParamValue::Float(40.0))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let c = cmds.lock().unwrap().clone();
        assert!(c.contains(&(CMD_SAMPLE_RATE, 1_024_000)));
        assert!(c.contains(&(CMD_FREQ, 144_800_000)));
        assert!(c.contains(&(CMD_FREQ, 145_000_000)));
        assert!(c.contains(&(CMD_FREQ_CORRECTION, (-3i32) as u32)));
        assert!(c.contains(&(CMD_GAIN, 402))); // snapped to the R820T step 40.2 dB
        let p = dev.control.params();
        assert!(matches!(&p[1].kind, ParamKind::Float { values: Some(v), .. } if v.len() == 29));
    }

    #[test]
    fn rejects_non_rtltcp_server() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.write_all(b"HTTP/1.1 200");
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let opts = LiveOptions {
            serial: Some(addr),
            center_freq: 1e8,
            ..Default::default()
        };
        let e = open(&opts).err().unwrap().to_string();
        assert!(e.contains("not an rtl_tcp server"), "{e}");
    }
}
