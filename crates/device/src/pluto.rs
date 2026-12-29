//! ADALM-Pluto and Pluto clones (Zynq + AD9363/AD9364) via libiio, loaded at runtime.
//! RX + TX, full duplex. Device selected by URI: `ip:192.168.2.1` (default), `usb:1.2.5`, …
//!
//! Written against the libiio 0.25 API. Verified on a Pluto Rev.B clone (Z7010 + AD9364,
//! firmware v0.38) over `ip:`: RX, TX on air (decoded by Dire Wolf), live sample-rate change.

use std::ffi::{c_char, c_int, c_longlong, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use libloading::Library;

use crate::dynlib::{candidates, open_first, sym};
use crate::live::{
    apply_params, capture_ring, CaptureStats, DeviceControl, DeviceListing, LiveOptions,
    OpenedDevice, RingSource,
};
use crate::params::{ParamDesc, ParamKind, ParamValue};
use crate::tx::{TxKind, TxSink};
use crate::{DeviceError, Result, C32};

type Ptr = *mut c_void;

#[allow(dead_code)]
struct Api {
    lib: Library,
    create_context_from_uri: unsafe extern "C" fn(*const c_char) -> Ptr,
    context_destroy: unsafe extern "C" fn(Ptr),
    context_set_timeout: unsafe extern "C" fn(Ptr, u32) -> c_int,
    context_find_device: unsafe extern "C" fn(Ptr, *const c_char) -> Ptr,
    device_find_channel: unsafe extern "C" fn(Ptr, *const c_char, bool) -> Ptr,
    channel_attr_write_longlong: unsafe extern "C" fn(Ptr, *const c_char, c_longlong) -> c_int,
    channel_attr_read_longlong: unsafe extern "C" fn(Ptr, *const c_char, *mut c_longlong) -> c_int,
    channel_attr_write_double: unsafe extern "C" fn(Ptr, *const c_char, f64) -> c_int,
    channel_attr_write: unsafe extern "C" fn(Ptr, *const c_char, *const c_char) -> isize,
    channel_enable: unsafe extern "C" fn(Ptr),
    channel_disable: unsafe extern "C" fn(Ptr),
    device_create_buffer: unsafe extern "C" fn(Ptr, usize, bool) -> Ptr,
    buffer_destroy: unsafe extern "C" fn(Ptr),
    buffer_refill: unsafe extern "C" fn(Ptr) -> isize,
    buffer_push: unsafe extern "C" fn(Ptr) -> isize,
    buffer_start: unsafe extern "C" fn(Ptr) -> *mut c_void,
    buffer_end: unsafe extern "C" fn(Ptr) -> *mut c_void,
    buffer_step: unsafe extern "C" fn(Ptr) -> isize,
    create_scan_context: unsafe extern "C" fn(*const c_char, u32) -> Ptr,
    scan_context_get_info_list: unsafe extern "C" fn(Ptr, *mut *mut Ptr) -> isize,
    context_info_get_description: unsafe extern "C" fn(Ptr) -> *const c_char,
    context_info_get_uri: unsafe extern "C" fn(Ptr) -> *const c_char,
    context_info_list_free: unsafe extern "C" fn(*mut Ptr),
    scan_context_destroy: unsafe extern "C" fn(Ptr),
    strerror: unsafe extern "C" fn(c_int, *mut c_char, usize),
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DeviceError::Library(e.clone()))
}

fn load() -> Result<Api> {
    let mut names = candidates("iio", &["0", "1"]);
    if cfg!(target_os = "macos") {
        // ADI's macOS installer ships libiio as a framework, not a dylib.
        names.push("/Library/Frameworks/iio.framework/iio".into());
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let lib = open_first("libiio", &refs)?;
    // SAFETY: signatures match iio.h (libiio 0.2x).
    unsafe {
        Ok(Api {
            create_context_from_uri: sym(&lib, "iio_create_context_from_uri")?,
            context_destroy: sym(&lib, "iio_context_destroy")?,
            context_set_timeout: sym(&lib, "iio_context_set_timeout")?,
            context_find_device: sym(&lib, "iio_context_find_device")?,
            device_find_channel: sym(&lib, "iio_device_find_channel")?,
            channel_attr_write_longlong: sym(&lib, "iio_channel_attr_write_longlong")?,
            channel_attr_read_longlong: sym(&lib, "iio_channel_attr_read_longlong")?,
            channel_attr_write_double: sym(&lib, "iio_channel_attr_write_double")?,
            channel_attr_write: sym(&lib, "iio_channel_attr_write")?,
            channel_enable: sym(&lib, "iio_channel_enable")?,
            channel_disable: sym(&lib, "iio_channel_disable")?,
            device_create_buffer: sym(&lib, "iio_device_create_buffer")?,
            buffer_destroy: sym(&lib, "iio_buffer_destroy")?,
            buffer_refill: sym(&lib, "iio_buffer_refill")?,
            buffer_push: sym(&lib, "iio_buffer_push")?,
            buffer_start: sym(&lib, "iio_buffer_start")?,
            buffer_end: sym(&lib, "iio_buffer_end")?,
            buffer_step: sym(&lib, "iio_buffer_step")?,
            create_scan_context: sym(&lib, "iio_create_scan_context")?,
            scan_context_get_info_list: sym(&lib, "iio_scan_context_get_info_list")?,
            context_info_get_description: sym(&lib, "iio_context_info_get_description")?,
            context_info_get_uri: sym(&lib, "iio_context_info_get_uri")?,
            context_info_list_free: sym(&lib, "iio_context_info_list_free")?,
            scan_context_destroy: sym(&lib, "iio_scan_context_destroy")?,
            strerror: sym(&lib, "iio_strerror")?,
            lib,
        })
    }
}

fn errstr(code: c_int) -> String {
    let Ok(api) = api() else {
        return format!("error {code}");
    };
    let mut buf = [0 as c_char; 128];
    unsafe { (api.strerror)(code.abs(), buf.as_mut_ptr(), buf.len()) };
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .to_string()
}

fn cs(s: &str) -> CString {
    CString::new(s).expect("no NUL")
}

pub const DEFAULT_URI: &str = "ip:192.168.2.1";
pub const SAMPLE_RATES: &[f64] = &[
    2_100_000.0,
    2_400_000.0,
    3_000_000.0,
    4_000_000.0,
    5_000_000.0,
    6_000_000.0,
    8_000_000.0,
    10_000_000.0,
];
pub const DEFAULT_RATE: f64 = 2_400_000.0;
/// TX LO sits this far below the TX frequency so LO leakage stays off the signal.
pub const TX_IF: f64 = 100_000.0;

/// Plutos found by libiio on USB and on the network (mDNS, ~1 s). Network ones are listed by
/// IP address (`ip:192.168.2.1`) rather than `ip:pluto.local`, which not every system resolves.
/// For a network context, `ip:<address>` from the description ("192.168.2.1 (Analog …)").
fn ip_uri(uri: &str, desc: &str) -> String {
    if uri.starts_with("ip:") {
        if let Some(addr) = desc.split_whitespace().next() {
            if addr.parse::<std::net::IpAddr>().is_ok() {
                return format!("ip:{addr}");
            }
        }
    }
    uri.to_string()
}

/// A Pluto on USB that libiio could not list is almost always a permissions problem
/// (Linux: no udev rule). Returns a note for `--list-devices`.
pub fn usb_access_hint() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let dirs = std::fs::read_dir("/sys/bus/usb/devices").ok()?;
        for d in dirs.flatten() {
            let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap_or_default();
            if read("idVendor").trim() == "0456"
                && matches!(read("idProduct").trim(), "b673" | "b672")
            {
                return Some(
                    "pluto: a Pluto is plugged in on USB but libiio cannot open it (permissions). \
                     It still works over its network link (ip:192.168.2.1); for usb: access install \
                     Analog Devices' udev rule 53-adi-plutosdr-usb.rules and replug"
                        .into(),
                );
            }
        }
    }
    None
}

pub fn list() -> Result<Vec<DeviceListing>> {
    let api = api()?;
    // On macOS libiio's network (Bonjour) scan runs the calling thread's CFRunLoop. On the
    // GUI's main thread that re-enters the window event loop and the app aborts, so the scan
    // always runs on a thread of its own.
    let scan = std::thread::Builder::new()
        .name("pluto-scan".into())
        .spawn(move || scan(api))
        .map_err(|e| DeviceError::Driver(format!("Pluto scan thread: {e}")))?;
    let out = scan
        .join()
        .map_err(|_| DeviceError::Driver("Pluto scan panicked".into()))?;
    Ok(probe_default(out))
}

fn scan(api: &'static Api) -> Vec<DeviceListing> {
    let mut out = Vec::new();
    unsafe {
        let mut sc = (api.create_scan_context)(cs("usb:ip").as_ptr(), 0);
        if sc.is_null() {
            // libiio without DNS-SD (the bundled Linux build) can't scan "ip".
            sc = (api.create_scan_context)(cs("usb").as_ptr(), 0);
        }
        if sc.is_null() {
            return out;
        }
        let mut list: *mut Ptr = std::ptr::null_mut();
        let n = (api.scan_context_get_info_list)(sc, &mut list);
        for i in 0..n.max(0) as usize {
            let info = *list.add(i);
            let uri = CStr::from_ptr((api.context_info_get_uri)(info))
                .to_string_lossy()
                .to_string();
            let desc = CStr::from_ptr((api.context_info_get_description)(info))
                .to_string_lossy()
                .to_string();
            let uri = ip_uri(&uri, &desc);
            let desc = desc.trim_end_matches(", serial=").to_string();
            if desc.to_ascii_lowercase().contains("pluto")
                || desc.contains("9363")
                || desc.contains("9364")
            {
                out.push(DeviceListing {
                    kind: "pluto",
                    index: i as u32,
                    serial: uri,
                    description: desc,
                });
            }
        }
        if !list.is_null() {
            (api.context_info_list_free)(list);
        }
        (api.scan_context_destroy)(sc);
    }
    out
}

/// Add the Pluto's default network address if nothing listed it but its IIO daemon answers
/// (scanning the network needs mDNS, which not every libiio build or network has).
fn probe_default(mut out: Vec<DeviceListing>) -> Vec<DeviceListing> {
    if out.iter().any(|d| d.serial == DEFAULT_URI) {
        return out;
    }
    let addr = std::net::SocketAddr::from(([192, 168, 2, 1], 30431));
    if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).is_ok() {
        out.push(DeviceListing {
            kind: "pluto",
            index: out.len() as u32,
            serial: DEFAULT_URI.into(),
            description: "Pluto on the network (192.168.2.1)".into(),
        });
    }
    out
}

/// Raw libiio handles shared by RX thread, control and TX sink.
struct Handles {
    ctx: Ptr,
    phy_rx: Ptr, // ad9361-phy voltage0 input
    phy_tx: Ptr, // ad9361-phy voltage0 output
    rx_lo: Ptr,  // altvoltage0
    tx_lo: Ptr,  // altvoltage1
    rxdev: Ptr,
    txdev: Ptr,
    rx_i: Ptr,
    rx_q: Ptr,
    tx_i: Ptr,
    tx_q: Ptr,
}

struct State {
    center: f64,
    tx_center: f64,
    rate: f64,
    values: Vec<(String, ParamValue)>,
}

struct Shared {
    h: Handles,
    state: Mutex<State>,
    stats: Arc<CaptureStats>,
    closed: AtomicBool,
}

// SAFETY: libiio handles are used under the state mutex (attributes) or by a single owner
// (RX buffer in the RX thread, TX buffer in the TX sink).
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

fn check(what: &str, rc: c_int) -> Result<()> {
    if rc < 0 {
        Err(DeviceError::Driver(format!("pluto {what}: {}", errstr(rc))))
    } else {
        Ok(())
    }
}

impl Shared {
    fn write_ll(&self, chn: Ptr, attr: &str, v: i64) -> Result<()> {
        let api = api()?;
        check(attr, unsafe {
            (api.channel_attr_write_longlong)(chn, cs(attr).as_ptr(), v)
        })
    }

    fn read_ll(&self, chn: Ptr, attr: &str) -> Result<i64> {
        let api = api()?;
        let mut v: c_longlong = 0;
        check(attr, unsafe {
            (api.channel_attr_read_longlong)(chn, cs(attr).as_ptr(), &mut v)
        })?;
        Ok(v as i64)
    }

    fn write_str(&self, chn: Ptr, attr: &str, v: &str) -> Result<()> {
        let api = api()?;
        let rc = unsafe { (api.channel_attr_write)(chn, cs(attr).as_ptr(), cs(v).as_ptr()) };
        check(attr, rc as c_int)
    }

    fn write_f(&self, chn: Ptr, attr: &str, v: f64) -> Result<()> {
        let api = api()?;
        check(attr, unsafe {
            (api.channel_attr_write_double)(chn, cs(attr).as_ptr(), v)
        })
    }
}

fn descs() -> Vec<ParamDesc> {
    let manual = Some(("gain_mode", "manual"));
    vec![
        ParamDesc {
            id: "gain_mode",
            label: "RX gain mode",
            group: "Gain",
            kind: ParamKind::Choice(vec![
                "manual".into(),
                "slow_attack".into(),
                "fast_attack".into(),
                "hybrid".into(),
            ]),
            unit: "",
            tooltip: "AD936x AGC mode; manual is best for packet",
            default: ParamValue::Text("manual".into()),
            visible_when: None,
        },
        ParamDesc {
            id: "rx_gain",
            label: "RX gain",
            group: "Gain",
            kind: ParamKind::Float {
                min: -3.0,
                max: 71.0,
                values: None,
            },
            unit: "dB",
            tooltip: "Manual RX gain",
            default: ParamValue::Float(50.0),
            visible_when: manual,
        },
        ParamDesc {
            id: "rf_bandwidth",
            label: "RF bandwidth",
            group: "Tuning",
            kind: ParamKind::Float {
                min: 200_000.0,
                max: 56_000_000.0,
                values: None,
            },
            unit: "Hz",
            tooltip: "Analog filter bandwidth (RX and TX)",
            default: ParamValue::Float(2_000_000.0),
            visible_when: None,
        },
        ParamDesc {
            id: "tx_attenuation",
            label: "TX attenuation",
            group: "Transmit",
            kind: ParamKind::Float {
                min: 0.0,
                max: 89.75,
                values: None,
            },
            unit: "dB",
            tooltip: "0 dB = full power (≈ +7 dBm on a Pluto). Start high and reduce",
            default: ParamValue::Float(30.0),
            visible_when: None,
        },
    ]
}

struct Control(Arc<Shared>);

impl DeviceControl for Control {
    fn params(&self) -> Vec<ParamDesc> {
        descs()
    }

    fn get_param(&self, id: &str) -> Option<ParamValue> {
        let st = self.0.state.lock().unwrap();
        st.values
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
            .or_else(|| descs().into_iter().find(|d| d.id == id).map(|d| d.default))
    }

    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()> {
        let d = descs()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| DeviceError::Config(format!("unknown pluto parameter '{id}'")))?;
        let v = d.coerce(value).map_err(DeviceError::Config)?;
        let mut st = self.0.state.lock().unwrap();
        if self.0.closed.load(Ordering::Relaxed) {
            return Err(DeviceError::Driver("device closed".into()));
        }
        let h = &self.0.h;
        match id {
            "gain_mode" => self.0.write_str(
                h.phy_rx,
                "gain_control_mode",
                v.as_text().unwrap_or("manual"),
            )?,
            "rx_gain" => self
                .0
                .write_f(h.phy_rx, "hardwaregain", v.as_f64().unwrap_or(50.0))?,
            "rf_bandwidth" => {
                let bw = v.as_f64().unwrap_or(2e6) as i64;
                self.0.write_ll(h.phy_rx, "rf_bandwidth", bw)?;
                self.0.write_ll(h.phy_tx, "rf_bandwidth", bw)?;
            }
            // Driver convention: TX hardwaregain is negative attenuation.
            "tx_attenuation" => {
                self.0
                    .write_f(h.phy_tx, "hardwaregain", -v.as_f64().unwrap_or(30.0))?
            }
            _ => unreachable!(),
        }
        st.values.retain(|(k, _)| k != id);
        st.values.push((id.to_string(), v));
        Ok(())
    }

    fn center_freq(&self) -> f64 {
        self.0.state.lock().unwrap().center
    }

    fn set_center_freq(&self, hz: f64) -> Result<f64> {
        if !(70e6..=6e9).contains(&hz) {
            return Err(DeviceError::Config(format!(
                "Pluto tunes 70 MHz – 6 GHz (AD9364 range), not {hz} Hz"
            )));
        }
        let mut st = self.0.state.lock().unwrap();
        self.0
            .write_ll(self.0.h.rx_lo, "frequency", hz.round() as i64)?;
        st.center = hz.round();
        Ok(st.center)
    }

    fn sample_rate(&self) -> f64 {
        self.0.state.lock().unwrap().rate
    }

    fn sample_rates(&self) -> Vec<f64> {
        SAMPLE_RATES.to_vec()
    }

    fn dropped_samples(&self) -> u64 {
        self.0.stats.dropped.load(Ordering::Relaxed)
    }
}

struct RxDriver {
    /// Keeps the IIO context alive while the RX thread runs.
    #[allow(dead_code)]
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for RxDriver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // TX sink may still hold a reference; the context is destroyed when the last owner
        // drops (see Shared::drop).
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            self.closed.store(true, Ordering::Relaxed);
            unsafe {
                // Make sure the transmitter is silent before releasing the device.
                let _ =
                    (api.channel_attr_write_longlong)(self.h.tx_lo, cs("powerdown").as_ptr(), 1);
                (api.context_destroy)(self.h.ctx);
            }
        }
    }
}

/// Longest transmission (samples) sent as one preloaded cyclic buffer (8 M ≈ 3.3 s at 2.4 MS/s,
/// 32 MB in the Pluto's DMA memory; 77 MB failed on a Pluto+ clone). Longer ones are streamed.
const MAX_PRELOAD: usize = 8 << 20;
/// Silence before the waveform in a preloaded buffer: covers the TX LO power-up after the push.
const PRELOAD_LEAD_S: f64 = 0.02;
/// Silence after it: the buffer repeats until destroyed, so a late LO power-down only repeats zeros.
const PRELOAD_TAIL_S: f64 = 0.1;

/// Pluto TX sink: IQ at the shared AD936x sample rate.
///
/// A transmission is collected in memory and, at key-down, uploaded as one cyclic DMA buffer
/// that plays from the Pluto's RAM, with the TX LO powered up only for its duration. Streaming
/// block by block underflows over the network link (2.4 MS/s TX next to 2.4 MS/s RX leaves no
/// margin): gaps of 0.3–3 ms every few ms, which corrupt every packet. Transmissions longer
/// than [`MAX_PRELOAD`] fall back to streaming.
pub struct PlutoTx {
    shared: Arc<Shared>,
    /// Streaming buffer (fallback only; destroyed at key-down).
    buf: Ptr,
    block: usize,
    fill: usize,
    pending: Vec<C32>,
    streaming: bool,
}

unsafe impl Send for PlutoTx {}

fn to_dac(x: C32) -> (i16, i16) {
    // 12-bit DAC, MSB-aligned.
    (
        ((x.re.clamp(-1.0, 1.0) * 2047.0) as i16) << 4,
        ((x.im.clamp(-1.0, 1.0) * 2047.0) as i16) << 4,
    )
}

impl PlutoTx {
    fn lo_power(&self, on: bool) -> Result<()> {
        if on {
            // Interlock: the frequency check upstream is only as good as the LO actually being
            // where we think it is. Read it back from the chip before radiating anything.
            let want = self.shared.state.lock().unwrap().tx_center;
            let got = self.shared.read_ll(self.shared.h.tx_lo, "frequency")? as f64;
            if (got - want).abs() > 1_000.0 {
                return Err(DeviceError::Config(format!(
                    "pluto: TX LO reads {got} Hz but {want} Hz was set; refusing to transmit"
                )));
            }
        }
        self.shared
            .write_ll(self.shared.h.tx_lo, "powerdown", if on { 0 } else { 1 })
    }

    fn destroy_buf(&mut self) {
        if !self.buf.is_null() {
            if let Ok(api) = api() {
                unsafe { (api.buffer_destroy)(self.buf) };
            }
            self.buf = std::ptr::null_mut();
        }
    }

    fn push_block(&mut self) -> Result<()> {
        let api = api()?;
        if self.buf.is_null() {
            return Ok(());
        }
        // Zero the unused tail of a partial block.
        unsafe {
            let start = (api.buffer_start)(self.buf) as *mut i16;
            for k in self.fill..self.block {
                *start.add(2 * k) = 0;
                *start.add(2 * k + 1) = 0;
            }
            let rc = (api.buffer_push)(self.buf);
            if rc < 0 {
                return Err(DeviceError::Driver(format!(
                    "pluto TX push: {}",
                    errstr(rc as c_int)
                )));
            }
        }
        self.fill = 0;
        Ok(())
    }

    /// Switch to block streaming (transmission too long to preload) and send what is pending.
    fn start_streaming(&mut self) -> Result<()> {
        let api = api()?;
        tracing::warn!(
            "pluto: transmission longer than {:.1} s; streaming (may underflow over the network link)",
            MAX_PRELOAD as f64 / self.sample_rate()
        );
        let b = unsafe { (api.device_create_buffer)(self.shared.h.txdev, self.block, false) };
        if b.is_null() {
            return Err(DeviceError::Driver("pluto: cannot create TX buffer".into()));
        }
        self.buf = b;
        self.fill = 0;
        self.streaming = true;
        self.lo_power(true)?;
        let pending = std::mem::take(&mut self.pending);
        self.stream(&pending)
    }

    fn stream(&mut self, iq: &[C32]) -> Result<()> {
        let api = api()?;
        for &x in iq {
            let (i, q) = to_dac(x);
            unsafe {
                let start = (api.buffer_start)(self.buf) as *mut i16;
                *start.add(2 * self.fill) = i;
                *start.add(2 * self.fill + 1) = q;
            }
            self.fill += 1;
            if self.fill == self.block {
                self.push_block()?;
            }
        }
        Ok(())
    }

    /// Upload the pending waveform as a cyclic buffer, key the LO for its duration, unkey.
    fn send_preloaded(&mut self) -> Result<()> {
        let api = api()?;
        let rate = self.sample_rate();
        let lead = (PRELOAD_LEAD_S * rate) as usize;
        let tail = (PRELOAD_TAIL_S * rate) as usize;
        let n = self.pending.len();
        let total = lead + n + tail;
        let b = unsafe { (api.device_create_buffer)(self.shared.h.txdev, total, true) };
        if b.is_null() {
            return Err(DeviceError::Driver(format!(
                "pluto: cannot create a {total}-sample TX buffer"
            )));
        }
        self.buf = b;
        unsafe {
            let start = (api.buffer_start)(b) as *mut i16;
            std::ptr::write_bytes(start, 0, 2 * total);
            for (k, &x) in self.pending.iter().enumerate() {
                let (i, q) = to_dac(x);
                *start.add(2 * (lead + k)) = i;
                *start.add(2 * (lead + k) + 1) = q;
            }
            let rc = (api.buffer_push)(b);
            if rc < 0 {
                self.destroy_buf();
                return Err(DeviceError::Driver(format!(
                    "pluto TX push: {}",
                    errstr(rc as c_int)
                )));
            }
        }
        // Playback starts when the push returns; the lead silence covers the LO power-up.
        let t0 = std::time::Instant::now();
        let r = self.lo_power(true);
        if r.is_ok() {
            let dur = (lead + n) as f64 / rate + 0.01;
            std::thread::sleep(
                std::time::Duration::from_secs_f64(dur).saturating_sub(t0.elapsed()),
            );
        }
        let down = self.lo_power(false);
        self.destroy_buf();
        self.pending.clear();
        r.and(down)
    }
}

impl TxSink for PlutoTx {
    fn kind(&self) -> TxKind {
        TxKind::Iq
    }

    fn sample_rate(&self) -> f64 {
        self.shared.state.lock().unwrap().rate
    }

    // The TX sink's centre is the TX LO (`tx_center`), not the RX centre.
    #[allow(clippy::misnamed_getters)]
    fn center(&self) -> f64 {
        self.shared.state.lock().unwrap().tx_center
    }

    fn tune(&mut self, hz: f64) -> Result<f64> {
        let lo = (hz - TX_IF).round();
        if !(70e6..=6e9).contains(&lo) {
            return Err(DeviceError::Config(format!(
                "TX frequency {hz} Hz out of range"
            )));
        }
        // Always write: the cached value must never stand in for the hardware state.
        self.shared
            .write_ll(self.shared.h.tx_lo, "frequency", lo as i64)?;
        let actual = self.shared.read_ll(self.shared.h.tx_lo, "frequency")? as f64;
        let mut st = self.shared.state.lock().unwrap();
        st.tx_center = actual;
        Ok(st.tx_center)
    }

    fn key_up(&mut self) -> Result<()> {
        // Nothing is radiated yet: samples are collected until key-down (see the type docs).
        self.destroy_buf();
        self.pending.clear();
        self.streaming = false;
        Ok(())
    }

    fn write_iq(&mut self, iq: &[C32]) -> Result<()> {
        if self.streaming {
            return self.stream(iq);
        }
        self.pending.extend_from_slice(iq);
        if self.pending.len() > MAX_PRELOAD {
            self.start_streaming()?;
        }
        Ok(())
    }

    fn write_audio(&mut self, _audio: &[f32]) -> Result<()> {
        Err(DeviceError::Config("Pluto takes IQ, not audio".into()))
    }

    fn key_down(&mut self) -> Result<()> {
        if !self.streaming {
            return self.send_preloaded();
        }
        let r = (|| {
            if self.fill > 0 {
                self.push_block()?;
            }
            // Two blocks of silence so the last samples leave the DAC before the LO goes down.
            for _ in 0..2 {
                self.push_block()?;
            }
            Ok(())
        })();
        let down = self.lo_power(false);
        self.destroy_buf();
        self.streaming = false;
        r.and(down)
    }
}

impl Drop for PlutoTx {
    fn drop(&mut self) {
        let _ = self.lo_power(false);
        self.destroy_buf();
    }
}

pub fn open(opts: &LiveOptions) -> Result<OpenedDevice> {
    let api = api()?;
    let uri = opts
        .serial
        .clone()
        .unwrap_or_else(|| DEFAULT_URI.to_string());
    let ctx = unsafe { (api.create_context_from_uri)(cs(&uri).as_ptr()) };
    if ctx.is_null() {
        return Err(DeviceError::NotFound(format!(
            "no Pluto at '{uri}' (try ip:192.168.2.1 or usb:…)"
        )));
    }
    unsafe { (api.context_set_timeout)(ctx, 3000) };
    let find_dev = |name: &str| unsafe { (api.context_find_device)(ctx, cs(name).as_ptr()) };
    let chan = |dev: Ptr, name: &str, out: bool| unsafe {
        (api.device_find_channel)(dev, cs(name).as_ptr(), out)
    };
    let phy = find_dev("ad9361-phy");
    let rxdev = find_dev("cf-ad9361-lpc");
    let txdev = find_dev("cf-ad9361-dds-core-lpc");
    if phy.is_null() || rxdev.is_null() || txdev.is_null() {
        unsafe { (api.context_destroy)(ctx) };
        return Err(DeviceError::Driver(format!(
            "'{uri}' is not an AD936x/Pluto device"
        )));
    }
    let h = Handles {
        ctx,
        phy_rx: chan(phy, "voltage0", false),
        phy_tx: chan(phy, "voltage0", true),
        rx_lo: chan(phy, "altvoltage0", true),
        tx_lo: chan(phy, "altvoltage1", true),
        rxdev,
        txdev,
        rx_i: chan(rxdev, "voltage0", false),
        rx_q: chan(rxdev, "voltage1", false),
        tx_i: chan(txdev, "voltage0", true),
        tx_q: chan(txdev, "voltage1", true),
    };
    if [
        h.phy_rx, h.phy_tx, h.rx_lo, h.tx_lo, h.rx_i, h.rx_q, h.tx_i, h.tx_q,
    ]
    .iter()
    .any(|p| p.is_null())
    {
        unsafe { (api.context_destroy)(ctx) };
        return Err(DeviceError::Driver(
            "Pluto: expected IIO channels missing".into(),
        ));
    }
    let rate = opts.sample_rate.unwrap_or(DEFAULT_RATE);
    let (sink, cons, stats) = capture_ring(rate);
    let shared = Arc::new(Shared {
        h,
        state: Mutex::new(State {
            center: 0.0,
            tx_center: 0.0,
            rate,
            values: Vec::new(),
        }),
        stats: stats.clone(),
        closed: AtomicBool::new(false),
    });
    let ctl = Control(shared.clone());
    // Sample rate (shared by RX and TX), LOs, defaults, then the profile's parameters.
    shared.write_ll(shared.h.phy_rx, "sampling_frequency", rate as i64)?;
    shared.write_ll(shared.h.tx_lo, "powerdown", 1)?;
    ctl.set_center_freq(opts.center_freq)?;
    // Park the (powered-down) TX LO at the RX centre; its power-on default is elsewhere
    // (2.45 GHz) and must never be assumed.
    shared.write_ll(shared.h.tx_lo, "frequency", opts.center_freq as i64)?;
    {
        let lo = shared.read_ll(shared.h.tx_lo, "frequency")? as f64;
        let mut st = shared.state.lock().unwrap();
        st.tx_center = lo;
    }
    let mut params: Vec<(String, ParamValue)> = descs()
        .into_iter()
        .map(|d| (d.id.to_string(), d.default))
        .collect();
    params.extend(opts.params.iter().cloned());
    apply_params(&ctl, &params)?;

    unsafe {
        (api.channel_enable)(shared.h.rx_i);
        (api.channel_enable)(shared.h.rx_q);
        (api.channel_enable)(shared.h.tx_i);
        (api.channel_enable)(shared.h.tx_q);
    }
    // RX thread: refill → convert → ring.
    // Over the network every refill is a synchronous round trip while the Pluto's kernel
    // buffers keep filling, so small blocks drop most of the stream (10 ms blocks gave ~25%
    // of 2.4 MS/s over gigabit Ethernet). Use ~100 ms there; 10 ms over USB.
    let block = if uri.starts_with("ip:") {
        ((rate / 10.0) as usize).clamp(16_384, 1 << 20)
    } else {
        ((rate / 100.0) as usize).clamp(4096, 262_144)
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (sh, st2, stp) = (shared.clone(), stats.clone(), stop.clone());
    let thread = std::thread::Builder::new()
        .name("pluto-rx".into())
        .spawn(move || {
            let mut sink = sink;
            let buf = unsafe { (api.device_create_buffer)(sh.h.rxdev, block, false) };
            if buf.is_null() {
                tracing::error!("pluto: cannot create RX buffer");
                st2.stopped.store(true, Ordering::Relaxed);
                return;
            }
            while !stp.load(Ordering::Relaxed) {
                let n = unsafe { (api.buffer_refill)(buf) };
                if n < 0 {
                    tracing::error!("pluto RX refill: {}", errstr(n as c_int));
                    break;
                }
                unsafe {
                    let start = (api.buffer_start)(buf) as *const i16;
                    let end = (api.buffer_end)(buf) as *const i16;
                    let count = (end.offset_from(start) as usize) / 2;
                    let s = std::slice::from_raw_parts(start, count * 2);
                    sink.push_with(count, |i| {
                        C32::new(s[2 * i] as f32 / 2048.0, s[2 * i + 1] as f32 / 2048.0)
                    });
                }
            }
            unsafe { (api.buffer_destroy)(buf) };
            st2.stopped.store(true, Ordering::Relaxed);
        })
        .map_err(|e| DeviceError::Driver(e.to_string()))?;

    let tx = PlutoTx {
        shared: shared.clone(),
        buf: std::ptr::null_mut(),
        block: 16_384,
        fill: 0,
        pending: Vec::new(),
        streaming: false,
    };
    tracing::info!(%uri, rate, center = opts.center_freq, "Pluto streaming (RX), TX ready (LO powered down)");
    let control: Arc<dyn DeviceControl> = Arc::new(Control(shared.clone()));
    let driver = RxDriver {
        shared,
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
        control,
        tx: Some(Box::new(tx)),
    })
}
