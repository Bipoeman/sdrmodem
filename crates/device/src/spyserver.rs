//! SpyServer client (Airspy's SDR server, protocol 2.0): an Airspy, Airspy HF+ or RTL-SDR on
//! another machine, including public SpyServers.
//!
//! The client sends HELLO; the server answers with DEVICE_INFO and CLIENT_SYNC. Settings are
//! (setting, value) pairs; IQ arrives as messages with a 20-byte header (all little-endian).
//! The server decimates on its side, so the stream is MaximumSampleRate / 2^decimation.
//! Only the first client of a server may tune freely; others can move within the band the
//! server reports in CLIENT_SYNC.

use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::live::{
    capture_ring, CaptureSink, CaptureStats, DeviceControl, LiveOptions, OpenedDevice, RingSource,
};
use crate::net;
use crate::params::{ParamDesc, ParamKind, ParamValue};
use crate::{DeviceError, Result, C32};

pub const DEFAULT_PORT: u16 = 5555;
pub const DEFAULT_ADDR: &str = "127.0.0.1:5555";

const PROTOCOL_VERSION: u32 = (2 << 24) | 1700;
const MAX_BODY: u32 = 1 << 20;

const CMD_HELLO: u32 = 0;
const CMD_SET_SETTING: u32 = 2;

const SET_STREAMING_MODE: u32 = 0;
const SET_STREAMING_ENABLED: u32 = 1;
const SET_GAIN: u32 = 2;
const SET_IQ_FORMAT: u32 = 100;
const SET_IQ_FREQUENCY: u32 = 101;
const SET_IQ_DECIMATION: u32 = 102;
const SET_IQ_DIGITAL_GAIN: u32 = 103;

const STREAM_MODE_IQ_ONLY: u32 = 1;

const FORMAT_UINT8: u32 = 1;
const FORMAT_INT16: u32 = 2;
const FORMAT_FLOAT: u32 = 4;

const MSG_DEVICE_INFO: u32 = 0;
const MSG_CLIENT_SYNC: u32 = 1;
const MSG_UINT8_IQ: u32 = 100;
const MSG_INT16_IQ: u32 = 101;
const MSG_INT24_IQ: u32 = 102;
const MSG_FLOAT_IQ: u32 = 103;

const DEV_AIRSPY_ONE: u32 = 1;

#[derive(Clone, Copy, Debug, Default)]
struct DeviceInfo {
    device_type: u32,
    serial: u32,
    max_sample_rate: u32,
    decimation_stages: u32,
    max_gain_index: u32,
    min_freq: u32,
    max_freq: u32,
    min_iq_decimation: u32,
    forced_iq_format: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sync {
    can_control: bool,
    gain: u32,
    iq_center: u32,
    min_iq_center: u32,
    max_iq_center: u32,
}

fn words(b: &[u8]) -> impl Iterator<Item = u32> + '_ {
    b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c))
}

impl DeviceInfo {
    fn parse(b: &[u8]) -> Option<Self> {
        let w: Vec<u32> = words(b).collect();
        (w.len() >= 12).then(|| DeviceInfo {
            device_type: w[0],
            serial: w[1],
            max_sample_rate: w[2],
            decimation_stages: w[4],
            max_gain_index: w[6],
            min_freq: w[7],
            max_freq: w[8],
            min_iq_decimation: w[10],
            forced_iq_format: w[11],
        })
    }

    fn name(&self) -> &'static str {
        match self.device_type {
            1 => "Airspy",
            2 => "Airspy HF+",
            3 => "RTL-SDR",
            _ => "unknown device",
        }
    }

    /// (decimation stage, sample rate) pairs the server offers, highest rate first.
    fn rates(&self) -> Vec<(u32, f64)> {
        (self.min_iq_decimation..=self.decimation_stages.min(20))
            .map(|d| (d, self.max_sample_rate as f64 / (1u64 << d) as f64))
            .collect()
    }

    /// Digital gain (dB) the server should apply so decimated integer samples keep their
    /// resolution; the same rule SDR++ uses.
    fn digital_gain(&self, gain: u32, decimation: u32) -> u32 {
        let d = (decimation as f64 * 3.01) as u32;
        if self.device_type == DEV_AIRSPY_ONE {
            self.max_gain_index.saturating_sub(gain) + d
        } else {
            d
        }
    }
}

impl Sync {
    fn parse(b: &[u8]) -> Option<Self> {
        let w: Vec<u32> = words(b).collect();
        (w.len() >= 9).then(|| Sync {
            can_control: w[0] != 0,
            gain: w[1],
            iq_center: w[3],
            min_iq_center: w[5],
            max_iq_center: w[6],
        })
    }
}

struct Header {
    protocol: u32,
    msg_type: u32,
    body_size: u32,
}

fn read_msg(s: &mut TcpStream, body: &mut Vec<u8>) -> Result<Header> {
    let mut h = [0u8; 20];
    net::read_exact(s, &mut h, "SpyServer")?;
    let w: Vec<u32> = words(&h).collect();
    let hdr = Header {
        protocol: w[0],
        msg_type: w[1],
        body_size: w[4],
    };
    if hdr.body_size > MAX_BODY {
        return Err(DeviceError::Driver(format!(
            "SpyServer: message of {} bytes (corrupt stream?)",
            hdr.body_size
        )));
    }
    body.resize(hdr.body_size as usize, 0);
    net::read_exact(s, body, "SpyServer")?;
    Ok(hdr)
}

fn command(cmd: u32, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + body.len());
    v.extend_from_slice(&cmd.to_le_bytes());
    v.extend_from_slice(&(body.len() as u32).to_le_bytes());
    v.extend_from_slice(body);
    v
}

struct State {
    sync: Sync,
    center: f64,
    gain: Option<u32>,
}

struct Control {
    cmd: Mutex<TcpStream>,
    info: DeviceInfo,
    decimation: u32,
    rate: f64,
    state: Arc<Mutex<State>>,
    stats: Arc<CaptureStats>,
}

impl Control {
    fn set(&self, setting: u32, value: u32) -> Result<()> {
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&setting.to_le_bytes());
        b[4..].copy_from_slice(&value.to_le_bytes());
        self.cmd
            .lock()
            .unwrap()
            .write_all(&command(CMD_SET_SETTING, &b))
            .map_err(|e| DeviceError::Driver(format!("SpyServer: sending setting: {e}")))
    }

    fn descs(&self) -> Vec<ParamDesc> {
        vec![ParamDesc {
            id: "gain",
            label: "Gain index",
            group: "Gain",
            kind: ParamKind::Int {
                min: 0,
                max: self.info.max_gain_index as i64,
            },
            unit: "",
            tooltip: "Device gain step on the server (0 = lowest). Only the first client of a \
                      SpyServer may change it",
            default: ParamValue::Int(self.state.lock().unwrap().sync.gain as i64),
            visible_when: None,
        }]
    }
}

impl DeviceControl for Control {
    fn params(&self) -> Vec<ParamDesc> {
        if self.info.max_gain_index == 0 {
            return Vec::new();
        }
        self.descs()
    }

    fn get_param(&self, id: &str) -> Option<ParamValue> {
        let st = self.state.lock().unwrap();
        (id == "gain").then(|| ParamValue::Int(st.gain.unwrap_or(st.sync.gain) as i64))
    }

    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()> {
        let desc = self
            .descs()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| DeviceError::Config(format!("unknown SpyServer parameter '{id}'")))?;
        let g = desc
            .coerce(value)
            .map_err(DeviceError::Config)?
            .as_i64()
            .unwrap_or(0) as u32;
        if !self.state.lock().unwrap().sync.can_control {
            return Err(DeviceError::Config(
                "this SpyServer does not let this client change the gain (another client \
                 controls it, or the server forbids it)"
                    .into(),
            ));
        }
        self.set(SET_GAIN, g)?;
        self.set(
            SET_IQ_DIGITAL_GAIN,
            self.info.digital_gain(g, self.decimation),
        )?;
        self.state.lock().unwrap().gain = Some(g);
        Ok(())
    }

    fn center_freq(&self) -> f64 {
        self.state.lock().unwrap().center
    }

    fn set_center_freq(&self, hz: f64) -> Result<f64> {
        let (lo, hi) = {
            let st = self.state.lock().unwrap();
            if st.sync.can_control {
                (self.info.min_freq as f64, self.info.max_freq as f64)
            } else {
                (st.sync.min_iq_center as f64, st.sync.max_iq_center as f64)
            }
        };
        if hz < lo || hz > hi {
            return Err(DeviceError::Config(format!(
                "SpyServer: {:.3} MHz is outside the range this client may tune \
                 ({:.3}-{:.3} MHz)",
                hz / 1e6,
                lo / 1e6,
                hi / 1e6
            )));
        }
        self.set(SET_IQ_FREQUENCY, hz.round() as u32)?;
        let mut st = self.state.lock().unwrap();
        st.center = hz.round();
        Ok(st.center)
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn sample_rates(&self) -> Vec<f64> {
        self.info.rates().into_iter().map(|(_, r)| r).collect()
    }

    fn dropped_samples(&self) -> u64 {
        self.stats.dropped.load(Ordering::Relaxed)
    }
}

/// Convert one IQ message body and push it. `gain_db` is the digital gain the server applied
/// (upper 16 bits of the message type); it is divided out so levels don't jump with it.
fn push_iq(sink: &mut CaptureSink, msg: u32, gain_db: u32, b: &[u8]) -> Result<()> {
    let g = 10f32.powf(gain_db as f32 / 20.0);
    match msg {
        MSG_UINT8_IQ => {
            let k = 1.0 / (128.0 * g);
            sink.push_with(b.len() / 2, |i| {
                C32::new(
                    (b[2 * i] as f32 - 128.0) * k,
                    (b[2 * i + 1] as f32 - 128.0) * k,
                )
            });
        }
        MSG_INT16_IQ => {
            let k = 1.0 / (32768.0 * g);
            let s = |j: usize| i16::from_le_bytes([b[2 * j], b[2 * j + 1]]) as f32 * k;
            sink.push_with(b.len() / 4, |i| C32::new(s(2 * i), s(2 * i + 1)));
        }
        MSG_FLOAT_IQ => {
            let k = 1.0 / g;
            let s = |j: usize| f32::from_le_bytes(b[4 * j..4 * j + 4].try_into().unwrap()) * k;
            sink.push_with(b.len() / 8, |i| C32::new(s(2 * i), s(2 * i + 1)));
        }
        MSG_INT24_IQ => {
            return Err(DeviceError::Driver(
                "SpyServer: 24-bit IQ is not supported".into(),
            ))
        }
        _ => {}
    }
    Ok(())
}

fn rx_loop(
    mut sock: TcpStream,
    mut sink: CaptureSink,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    addr: String,
) {
    let mut body = Vec::new();
    loop {
        let r = read_msg(&mut sock, &mut body).and_then(|h| {
            let t = h.msg_type & 0xffff;
            match t {
                MSG_CLIENT_SYNC => {
                    if let Some(s) = Sync::parse(&body) {
                        let mut st = state.lock().unwrap();
                        if s.can_control != st.sync.can_control {
                            tracing::info!(server = %addr, can_control = s.can_control, "SpyServer control changed");
                        }
                        st.sync = s;
                        if s.iq_center != 0 {
                            st.center = s.iq_center as f64;
                        }
                    }
                    Ok(())
                }
                MSG_UINT8_IQ..=MSG_FLOAT_IQ => push_iq(&mut sink, t, h.msg_type >> 16, &body),
                _ => Ok(()),
            }
        });
        if let Err(e) = r {
            if !stop.load(Ordering::Relaxed) {
                tracing::error!(server = %addr, "{e}");
            }
            break;
        }
    }
    sink.stats.stopped.store(true, Ordering::Relaxed);
}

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

pub fn open(opts: &LiveOptions) -> Result<OpenedDevice> {
    let addr = opts
        .serial
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ADDR.to_string());
    let mut sock = net::connect(&addr, DEFAULT_PORT, "SpyServer")?;
    sock.set_read_timeout(Some(net::CONNECT_TIMEOUT)).ok();

    let mut hello = PROTOCOL_VERSION.to_le_bytes().to_vec();
    hello.extend_from_slice(b"sdrmodem");
    sock.write_all(&command(CMD_HELLO, &hello))
        .map_err(|e| DeviceError::Driver(format!("SpyServer: {e}")))?;

    let (mut info, mut sync) = (None, None);
    let mut body = Vec::new();
    while info.is_none() || sync.is_none() {
        let h = read_msg(&mut sock, &mut body)?;
        if h.protocol >> 16 != PROTOCOL_VERSION >> 16 {
            return Err(DeviceError::Driver(format!(
                "SpyServer at {addr} speaks protocol {}.{} (this client: 2.0)",
                h.protocol >> 24,
                (h.protocol >> 16) & 0xff
            )));
        }
        match h.msg_type & 0xffff {
            MSG_DEVICE_INFO => info = DeviceInfo::parse(&body),
            MSG_CLIENT_SYNC => sync = Sync::parse(&body),
            _ => {}
        }
    }
    let (info, sync) = (info.unwrap(), sync.unwrap());
    sock.set_read_timeout(None).ok();
    if info.device_type == 0 || info.max_sample_rate == 0 {
        return Err(DeviceError::NotFound(format!(
            "the SpyServer at {addr} has no device available"
        )));
    }

    // The requested rate, else the highest one up to 3 MS/s (plenty for packet).
    let rates = info.rates();
    let (decimation, rate) = match opts.sample_rate {
        Some(want) => *rates
            .iter()
            .find(|(_, r)| (r - want).abs() < 1.0)
            .ok_or_else(|| {
                DeviceError::Config(format!(
                    "SpyServer: sample rate {want} not offered; choose one of {}",
                    rates
                        .iter()
                        .map(|(_, r)| format!("{r}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?,
        None => *rates
            .iter()
            .find(|(_, r)| *r <= 3_000_000.0)
            .or(rates.last())
            .ok_or_else(|| DeviceError::Driver("SpyServer: no sample rates".into()))?,
    };
    let format = match info.forced_iq_format {
        0 => FORMAT_INT16,
        f @ (FORMAT_UINT8 | FORMAT_INT16 | FORMAT_FLOAT) => f,
        f => {
            return Err(DeviceError::Driver(format!(
                "SpyServer forces IQ format {f}, which this client does not support"
            )))
        }
    };

    let (sink, cons, stats) = capture_ring(rate);
    let state = Arc::new(Mutex::new(State {
        sync,
        center: opts.center_freq,
        gain: None,
    }));
    let ctl = Arc::new(Control {
        cmd: Mutex::new(
            sock.try_clone()
                .map_err(|e| DeviceError::Driver(format!("SpyServer: {e}")))?,
        ),
        info,
        decimation,
        rate,
        state: state.clone(),
        stats: stats.clone(),
    });
    ctl.set(SET_STREAMING_MODE, STREAM_MODE_IQ_ONLY)?;
    ctl.set(SET_IQ_FORMAT, format)?;
    ctl.set(SET_IQ_DECIMATION, decimation)?;
    ctl.set_center_freq(opts.center_freq)?;
    let mut gain = sync.gain;
    for (id, v) in &opts.params {
        if id == "gain" && sync.can_control {
            ctl.set_param(id, v)?;
            gain = ctl.state.lock().unwrap().gain.unwrap_or(gain);
        } else if id == "gain" {
            tracing::warn!(server = %addr, "SpyServer: not allowed to set the gain; using the server's");
        } else {
            return Err(DeviceError::Config(format!(
                "unknown parameter '{id}' for SpyServer"
            )));
        }
    }
    ctl.set(SET_IQ_DIGITAL_GAIN, info.digital_gain(gain, decimation))?;

    let stop = Arc::new(AtomicBool::new(false));
    let rx_sock = sock
        .try_clone()
        .map_err(|e| DeviceError::Driver(format!("SpyServer: {e}")))?;
    let (stop_t, addr_t) = (stop.clone(), addr.clone());
    let thread = std::thread::Builder::new()
        .name("spyserver-rx".into())
        .spawn(move || rx_loop(rx_sock, sink, state, stop_t, addr_t))
        .map_err(|e| DeviceError::Driver(e.to_string()))?;
    ctl.set(SET_STREAMING_ENABLED, 1)?;
    tracing::info!(
        server = %addr,
        device = info.name(),
        serial = format!("{:08X}", info.serial),
        rate,
        can_control = sync.can_control,
        center = opts.center_freq,
        "SpyServer streaming"
    );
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
    use std::io::Read;
    use std::net::TcpListener;

    fn msg(msg_type: u32, body: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        for w in [PROTOCOL_VERSION, msg_type, 0, 0, body.len() as u32] {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v.extend_from_slice(body);
        v
    }

    fn le(ws: &[u32]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// Fake SpyServer (RTL-SDR, 2.4 MS/s, 5 stages); records settings; streams INT16 IQ with a
    /// digital gain of 6 dB flagged in the message type.
    type Recorded = Arc<Mutex<Vec<(u32, u32)>>>;

    fn fake_server(can_control: bool) -> (String, Recorded) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let settings = Arc::new(Mutex::new(Vec::new()));
        let st = settings.clone();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut h = [0u8; 8];
            s.read_exact(&mut h).unwrap();
            let len = u32::from_le_bytes(h[4..].try_into().unwrap()) as usize;
            let mut b = vec![0u8; len];
            s.read_exact(&mut b).unwrap();
            assert_eq!(u32::from_le_bytes(h[..4].try_into().unwrap()), CMD_HELLO);
            assert_eq!(
                u32::from_le_bytes(b[..4].try_into().unwrap()),
                PROTOCOL_VERSION
            );
            let info = le(&[
                3,
                0x1234,
                2_400_000,
                2_000_000,
                5,
                1,
                28,
                24_000_000,
                1_766_000_000,
                32,
                0,
                0,
            ]);
            s.write_all(&msg(MSG_DEVICE_INFO, &info)).unwrap();
            let sync = le(&[
                can_control as u32,
                10,
                145_000_000,
                145_000_000,
                0,
                144_000_000,
                146_000_000,
                0,
                0,
            ]);
            s.write_all(&msg(MSG_CLIENT_SYNC, &sync)).unwrap();
            let mut r = s.try_clone().unwrap();
            let st2 = st.clone();
            std::thread::spawn(move || {
                let mut c = [0u8; 16];
                while r.read_exact(&mut c).is_ok() {
                    let w: Vec<u32> = words(&c).collect();
                    st2.lock().unwrap().push((w[2], w[3]));
                }
            });
            // Wait for STREAMING_ENABLED, then stream (0.5, -0.5) × 2 (6 dB) as int16.
            while !st.lock().unwrap().contains(&(SET_STREAMING_ENABLED, 1)) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let body: Vec<u8> = (0..4096)
                .flat_map(|i| {
                    let v: i16 = if i % 2 == 0 { 32767 } else { -32767 };
                    v.to_le_bytes()
                })
                .collect();
            while s.write_all(&msg(MSG_INT16_IQ | (6 << 16), &body)).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        (addr, settings)
    }

    #[test]
    fn handshake_settings_and_iq() {
        let (addr, settings) = fake_server(true);
        let opts = LiveOptions {
            serial: Some(addr),
            sample_rate: Some(600_000.0),
            center_freq: 144_800_000.0,
            params: vec![("gain".into(), ParamValue::Int(20))],
            ..Default::default()
        };
        let mut dev = open(&opts).unwrap();
        assert_eq!(dev.control.sample_rate(), 600_000.0);
        assert_eq!(
            dev.control.sample_rates(),
            vec![
                2_400_000.0,
                1_200_000.0,
                600_000.0,
                300_000.0,
                150_000.0,
                75_000.0
            ]
        );
        let mut buf = SampleBuf::Complex(Vec::new());
        dev.source.read(1000, &mut buf).unwrap();
        let SampleBuf::Complex(v) = &buf else {
            panic!()
        };
        // 32767 / 32768 / 10^(6/20) ≈ 0.501
        assert!(
            (v[0].re - 0.501).abs() < 0.01 && (v[0].im + 0.501).abs() < 0.01,
            "{}",
            v[0]
        );
        dev.control.set_center_freq(145_500_000.0).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let s = settings.lock().unwrap().clone();
        assert!(s.contains(&(SET_STREAMING_MODE, STREAM_MODE_IQ_ONLY)));
        assert!(s.contains(&(SET_IQ_FORMAT, FORMAT_INT16)));
        assert!(s.contains(&(SET_IQ_DECIMATION, 2)));
        assert!(s.contains(&(SET_IQ_FREQUENCY, 144_800_000)));
        assert!(s.contains(&(SET_IQ_FREQUENCY, 145_500_000)));
        assert!(s.contains(&(SET_GAIN, 20)));
        assert!(s.contains(&(SET_IQ_DIGITAL_GAIN, 6))); // 2 stages × 3.01 dB (RTL-SDR)
    }

    #[test]
    fn listener_without_control_is_limited() {
        let (addr, settings) = fake_server(false);
        let opts = LiveOptions {
            serial: Some(addr),
            center_freq: 144_800_000.0,
            ..Default::default()
        };
        let dev = open(&opts).unwrap();
        assert_eq!(dev.control.sample_rate(), 2_400_000.0);
        assert!(dev.control.set_center_freq(150_000_000.0).is_err());
        assert!(dev.control.set_param("gain", &ParamValue::Int(5)).is_err());
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!settings.lock().unwrap().iter().any(|(k, _)| *k == SET_GAIN));
    }

    #[test]
    fn rejects_out_of_band_start_without_control() {
        let (addr, _) = fake_server(false);
        let opts = LiveOptions {
            serial: Some(addr),
            center_freq: 430_000_000.0,
            ..Default::default()
        };
        let e = open(&opts).err().unwrap().to_string();
        assert!(e.contains("outside the range"), "{e}");
    }
}
