//! SoapySDR backend (libSoapySDR 0.8, loaded at runtime), mainly for SoapyRemote: an SDR on
//! another machine served by `SoapySDRServer`. Any local Soapy device works too.
//!
//! The device is chosen by a Soapy argument string, e.g. `driver=remote,remote=tcp://pi:55132`
//! or `driver=hackrf`. A bare `host` / `host:port` is taken as a SoapyRemote server. SoapySDR
//! itself, and for remote use its SoapyRemote module, come from the system (they are not
//! bundled): `soapysdr-module-remote` (Debian/Ubuntu), `soapyremote` (Homebrew), PothosSDR
//! (Windows).
//!
//! RX streams CF32. Devices with TX channels also get a transmitter; each transmission is
//! collected and written as one burst, so the modulator's pace can't cause underruns.

use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use libloading::Library;

use crate::dynlib::{candidates, open_first, sym};
use crate::live::{
    apply_params, capture_ring, CaptureSink, CaptureStats, DeviceControl, DeviceListing,
    LiveOptions, OpenedDevice, RingSource,
};
use crate::params::{ParamDesc, ParamKind, ParamValue};
use crate::tx::{TxKind, TxSink};
use crate::{DeviceError, Result, C32};

type Dev = *mut c_void;
type Stream = *mut c_void;

const TX: c_int = 0;
const RX: c_int = 1;
const END_BURST: c_int = 1 << 1;
const ERR_TIMEOUT: c_int = -1;
const ERR_OVERFLOW: c_int = -4;
const ERR_UNDERFLOW: c_int = -7;

/// SoapyRemote's default server port.
pub const REMOTE_PORT: u16 = 55132;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Range {
    minimum: f64,
    maximum: f64,
    step: f64,
}

#[repr(C)]
struct Kwargs {
    size: usize,
    keys: *mut *mut c_char,
    vals: *mut *mut c_char,
}

type LogHandler = unsafe extern "C" fn(c_int, *const c_char);

#[allow(dead_code)]
struct Api {
    lib: Library,
    abi_version: unsafe extern "C" fn() -> *const c_char,
    last_error: unsafe extern "C" fn() -> *const c_char,
    err_to_str: unsafe extern "C" fn(c_int) -> *const c_char,
    register_log_handler: unsafe extern "C" fn(LogHandler),
    enumerate: unsafe extern "C" fn(*const c_char, *mut usize) -> *mut Kwargs,
    kwargs_list_clear: unsafe extern "C" fn(*mut Kwargs, usize),
    kwargs_to_string: unsafe extern "C" fn(*const Kwargs) -> *mut c_char,
    kwargs_get: unsafe extern "C" fn(*const Kwargs, *const c_char) -> *const c_char,
    free: unsafe extern "C" fn(*mut c_void),
    strings_clear: unsafe extern "C" fn(*mut *mut *mut c_char, usize),
    make: unsafe extern "C" fn(*const c_char) -> Dev,
    unmake: unsafe extern "C" fn(Dev) -> c_int,
    driver_key: unsafe extern "C" fn(Dev) -> *mut c_char,
    hardware_key: unsafe extern "C" fn(Dev) -> *mut c_char,
    num_channels: unsafe extern "C" fn(Dev, c_int) -> usize,
    setup_stream: unsafe extern "C" fn(
        Dev,
        c_int,
        *const c_char,
        *const usize,
        usize,
        *const Kwargs,
    ) -> Stream,
    close_stream: unsafe extern "C" fn(Dev, Stream) -> c_int,
    stream_mtu: unsafe extern "C" fn(Dev, Stream) -> usize,
    activate_stream: unsafe extern "C" fn(Dev, Stream, c_int, i64, usize) -> c_int,
    deactivate_stream: unsafe extern "C" fn(Dev, Stream, c_int, i64) -> c_int,
    read_stream: unsafe extern "C" fn(
        Dev,
        Stream,
        *const *mut c_void,
        usize,
        *mut c_int,
        *mut i64,
        c_long,
    ) -> c_int,
    write_stream: unsafe extern "C" fn(
        Dev,
        Stream,
        *const *const c_void,
        usize,
        *mut c_int,
        i64,
        c_long,
    ) -> c_int,
    list_antennas: unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut *mut c_char,
    set_antenna: unsafe extern "C" fn(Dev, c_int, usize, *const c_char) -> c_int,
    has_freq_correction: unsafe extern "C" fn(Dev, c_int, usize) -> bool,
    set_freq_correction: unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int,
    has_gain_mode: unsafe extern "C" fn(Dev, c_int, usize) -> bool,
    set_gain_mode: unsafe extern "C" fn(Dev, c_int, usize, bool) -> c_int,
    set_gain: unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int,
    gain_range: unsafe extern "C" fn(Dev, c_int, usize) -> Range,
    set_frequency: unsafe extern "C" fn(Dev, c_int, usize, f64, *const Kwargs) -> c_int,
    get_frequency: unsafe extern "C" fn(Dev, c_int, usize) -> f64,
    set_sample_rate: unsafe extern "C" fn(Dev, c_int, usize, f64) -> c_int,
    get_sample_rate: unsafe extern "C" fn(Dev, c_int, usize) -> f64,
    list_sample_rates: unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut f64,
    sample_rate_range: unsafe extern "C" fn(Dev, c_int, usize, *mut usize) -> *mut Range,
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DeviceError::Library(e.clone()))
}

fn load() -> Result<Api> {
    let names = candidates("SoapySDR", &["0.8"]);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let lib = open_first("SoapySDR", &refs).map_err(|e| {
        DeviceError::Library(format!(
            "{e}. Install SoapySDR 0.8 and, for network use, its SoapyRemote module"
        ))
    })?;
    unsafe {
        let api = Api {
            abi_version: sym(&lib, "SoapySDR_getABIVersion")?,
            last_error: sym(&lib, "SoapySDRDevice_lastError")?,
            err_to_str: sym(&lib, "SoapySDR_errToStr")?,
            register_log_handler: sym(&lib, "SoapySDR_registerLogHandler")?,
            enumerate: sym(&lib, "SoapySDRDevice_enumerateStrArgs")?,
            kwargs_list_clear: sym(&lib, "SoapySDRKwargsList_clear")?,
            kwargs_to_string: sym(&lib, "SoapySDRKwargs_toString")?,
            kwargs_get: sym(&lib, "SoapySDRKwargs_get")?,
            free: sym(&lib, "SoapySDR_free")?,
            strings_clear: sym(&lib, "SoapySDRStrings_clear")?,
            make: sym(&lib, "SoapySDRDevice_makeStrArgs")?,
            unmake: sym(&lib, "SoapySDRDevice_unmake")?,
            driver_key: sym(&lib, "SoapySDRDevice_getDriverKey")?,
            hardware_key: sym(&lib, "SoapySDRDevice_getHardwareKey")?,
            num_channels: sym(&lib, "SoapySDRDevice_getNumChannels")?,
            setup_stream: sym(&lib, "SoapySDRDevice_setupStream")?,
            close_stream: sym(&lib, "SoapySDRDevice_closeStream")?,
            stream_mtu: sym(&lib, "SoapySDRDevice_getStreamMTU")?,
            activate_stream: sym(&lib, "SoapySDRDevice_activateStream")?,
            deactivate_stream: sym(&lib, "SoapySDRDevice_deactivateStream")?,
            read_stream: sym(&lib, "SoapySDRDevice_readStream")?,
            write_stream: sym(&lib, "SoapySDRDevice_writeStream")?,
            list_antennas: sym(&lib, "SoapySDRDevice_listAntennas")?,
            set_antenna: sym(&lib, "SoapySDRDevice_setAntenna")?,
            has_freq_correction: sym(&lib, "SoapySDRDevice_hasFrequencyCorrection")?,
            set_freq_correction: sym(&lib, "SoapySDRDevice_setFrequencyCorrection")?,
            has_gain_mode: sym(&lib, "SoapySDRDevice_hasGainMode")?,
            set_gain_mode: sym(&lib, "SoapySDRDevice_setGainMode")?,
            set_gain: sym(&lib, "SoapySDRDevice_setGain")?,
            gain_range: sym(&lib, "SoapySDRDevice_getGainRange")?,
            set_frequency: sym(&lib, "SoapySDRDevice_setFrequency")?,
            get_frequency: sym(&lib, "SoapySDRDevice_getFrequency")?,
            set_sample_rate: sym(&lib, "SoapySDRDevice_setSampleRate")?,
            get_sample_rate: sym(&lib, "SoapySDRDevice_getSampleRate")?,
            list_sample_rates: sym(&lib, "SoapySDRDevice_listSampleRates")?,
            sample_rate_range: sym(&lib, "SoapySDRDevice_getSampleRateRange")?,
            lib,
        };
        // setupStream's signature changed in 0.8; refuse other ABIs instead of crashing.
        let abi = CStr::from_ptr((api.abi_version)()).to_string_lossy();
        if !abi.starts_with("0.8") {
            return Err(DeviceError::Library(format!(
                "SoapySDR ABI {abi} is not supported (needs 0.8)"
            )));
        }
        (api.register_log_handler)(log_handler);
        Ok(api)
    }
}

/// Route SoapySDR's log (normally printed to stderr) into tracing.
unsafe extern "C" fn log_handler(level: c_int, msg: *const c_char) {
    if msg.is_null() {
        return;
    }
    let m = CStr::from_ptr(msg).to_string_lossy();
    match level {
        ..=3 => tracing::error!(target: "soapy", "{m}"),
        4 => tracing::warn!(target: "soapy", "{m}"),
        5 | 6 => tracing::info!(target: "soapy", "{m}"),
        _ => tracing::debug!(target: "soapy", "{m}"),
    }
}

fn last_error(api: &Api) -> String {
    unsafe { CStr::from_ptr((api.last_error)()) }
        .to_string_lossy()
        .to_string()
}

fn check(api: &Api, what: &str, rc: c_int) -> Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        let e = unsafe { CStr::from_ptr((api.err_to_str)(rc)) }.to_string_lossy();
        Err(DeviceError::Driver(format!("soapy {what}: {e} ({rc})")))
    }
}

fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap()
}

unsafe fn take_string(api: &Api, p: *mut c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = CStr::from_ptr(p).to_string_lossy().to_string();
    (api.free)(p as *mut c_void);
    s
}

unsafe fn take_strings(api: &Api, mut p: *mut *mut c_char, n: usize) -> Vec<String> {
    if p.is_null() {
        return Vec::new();
    }
    let v = (0..n)
        .map(|i| CStr::from_ptr(*p.add(i)).to_string_lossy().to_string())
        .collect();
    (api.strings_clear)(&mut p, n);
    v
}

/// The Soapy argument string for an address: argument strings pass through; a bare host or
/// `host:port` (or `tcp://host:port`) becomes a SoapyRemote connection.
pub fn device_args(addr: &str) -> String {
    let a = addr.trim();
    if a.contains('=') {
        return a.to_string();
    }
    let host = a.strip_prefix("tcp://").unwrap_or(a).trim_end_matches('/');
    let has_port = host
        .rsplit_once(':')
        .is_some_and(|(h, p)| p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
    let host = if has_port {
        host.to_string()
    } else {
        format!("{host}:{REMOTE_PORT}")
    };
    format!("driver=remote,remote=tcp://{host}")
}

/// SoapyRemote servers found on the local network (SSDP / mDNS discovery, ~1-2 s).
pub fn list() -> Result<Vec<DeviceListing>> {
    let api = api()?;
    let mut out = Vec::new();
    unsafe {
        let mut n = 0usize;
        let list = (api.enumerate)(cs("driver=remote").as_ptr(), &mut n);
        if list.is_null() {
            return Ok(out);
        }
        for i in 0..n {
            let kw = list.add(i);
            let args = take_string(api, (api.kwargs_to_string)(kw));
            let get = |k: &str| {
                let p = (api.kwargs_get)(kw, cs(k).as_ptr());
                (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().to_string())
            };
            let label = get("label")
                .or_else(|| get("remote:driver"))
                .unwrap_or_else(|| "Soapy device".into());
            let server = get("remote").unwrap_or_default();
            out.push(DeviceListing {
                kind: "soapy",
                index: i as u32,
                serial: args,
                description: format!("{label} on {server}"),
            });
        }
        (api.kwargs_list_clear)(list, n);
    }
    Ok(out)
}

/// The device handle, shared by the receive side, the control and the transmitter; unmade
/// when the last of them goes.
struct Shared {
    dev: Dev,
    /// Serialises control calls.
    lock: Mutex<()>,
}

unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            unsafe { (api.unmake)(self.dev) };
        }
    }
}

struct State {
    center: f64,
    values: Vec<(String, ParamValue)>,
}

struct Control {
    shared: Arc<Shared>,
    rate: f64,
    rates: Vec<f64>,
    descs: Vec<ParamDesc>,
    state: Mutex<State>,
    stats: Arc<CaptureStats>,
    /// The device has a transmitter.
    has_tx: bool,
}

fn gain_desc(id: &'static str, label: &'static str, r: Range, default: f64) -> ParamDesc {
    ParamDesc {
        id,
        label,
        group: "Gain",
        kind: ParamKind::Float {
            min: r.minimum,
            max: r.maximum,
            values: None,
        },
        unit: "dB",
        tooltip: if id == "tx_gain" {
            "Transmit gain. Starts at the minimum; raise it carefully"
        } else {
            "Overall receive gain (the driver distributes it over its gain stages)"
        },
        default: ParamValue::Float(default.clamp(r.minimum, r.maximum)),
        visible_when: (id == "gain").then_some(("gain_mode", "manual")),
    }
}

fn build_descs(api: &Api, dev: Dev, has_tx: bool) -> Vec<ParamDesc> {
    let mut v = Vec::new();
    unsafe {
        if (api.has_gain_mode)(dev, RX, 0) {
            v.push(ParamDesc {
                id: "gain_mode",
                label: "Gain mode",
                group: "Gain",
                kind: ParamKind::Choice(vec!["auto".into(), "manual".into()]),
                unit: "",
                tooltip: "Automatic gain control in the device, or a fixed gain",
                default: ParamValue::Text("manual".into()),
                visible_when: None,
            });
        }
        let r = (api.gain_range)(dev, RX, 0);
        if r.maximum > r.minimum {
            let mut d = gain_desc("gain", "Gain", r, r.minimum + 0.6 * (r.maximum - r.minimum));
            if v.is_empty() {
                d.visible_when = None;
            }
            v.push(d);
        }
        let mut n = 0;
        let ants = take_strings(api, (api.list_antennas)(dev, RX, 0, &mut n), n);
        if ants.len() > 1 {
            v.push(ParamDesc {
                id: "antenna",
                label: "Antenna",
                group: "Hardware",
                kind: ParamKind::Choice(ants.iter().map(|a| a.to_ascii_lowercase()).collect()),
                unit: "",
                tooltip: "Receive antenna port",
                default: ParamValue::Text(ants[0].to_ascii_lowercase()),
                visible_when: None,
            });
        }
        if (api.has_freq_correction)(dev, RX, 0) {
            v.push(ParamDesc {
                id: "ppm",
                label: "Frequency correction",
                group: "Tuning",
                kind: ParamKind::Int {
                    min: -200,
                    max: 200,
                },
                unit: "ppm",
                tooltip: "Crystal error correction",
                default: ParamValue::Int(0),
                visible_when: None,
            });
        }
        if has_tx {
            let r = (api.gain_range)(dev, TX, 0);
            if r.maximum > r.minimum {
                let mut d = gain_desc("tx_gain", "TX gain", r, r.minimum);
                d.group = "Transmit";
                v.push(d);
            }
            let mut n = 0;
            let ants = take_strings(api, (api.list_antennas)(dev, TX, 0, &mut n), n);
            if ants.len() > 1 {
                v.push(ParamDesc {
                    id: "tx_antenna",
                    label: "TX antenna",
                    group: "Transmit",
                    kind: ParamKind::Choice(ants.iter().map(|a| a.to_ascii_lowercase()).collect()),
                    unit: "",
                    tooltip: "Transmit antenna port",
                    default: ParamValue::Text(ants[0].to_ascii_lowercase()),
                    visible_when: None,
                });
            }
        }
    }
    v
}

/// Rates for the selector: the device's list, or common rates inside its ranges.
fn rate_list(api: &Api, dev: Dev) -> Vec<f64> {
    unsafe {
        let mut n = 0;
        let p = (api.list_sample_rates)(dev, RX, 0, &mut n);
        let mut v: Vec<f64> = if p.is_null() {
            Vec::new()
        } else {
            let v = std::slice::from_raw_parts(p, n).to_vec();
            (api.free)(p as *mut c_void);
            v
        };
        let mut n = 0;
        let p = (api.sample_rate_range)(dev, RX, 0, &mut n);
        if !p.is_null() {
            let ranges = std::slice::from_raw_parts(p, n).to_vec();
            (api.free)(p as *mut c_void);
            const COMMON: [f64; 14] = [
                250e3, 1.0e6, 1.024e6, 1.2e6, 1.536e6, 2.0e6, 2.048e6, 2.4e6, 2.5e6, 3.2e6, 4e6,
                5e6, 6e6, 8e6,
            ];
            for r in &ranges {
                if r.maximum > r.minimum {
                    v.extend(
                        COMMON
                            .iter()
                            .copied()
                            .filter(|c| *c >= r.minimum && *c <= r.maximum),
                    );
                }
            }
        }
        v.sort_by(f64::total_cmp);
        v.dedup_by(|a, b| (*a - *b).abs() < 1.0);
        v
    }
}

impl Control {
    fn value(&self, st: &State, id: &str) -> Option<ParamValue> {
        st.values
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
            .or_else(|| {
                self.descs
                    .iter()
                    .find(|d| d.id == id)
                    .map(|d| d.default.clone())
            })
    }
}

impl DeviceControl for Control {
    fn params(&self) -> Vec<ParamDesc> {
        self.descs.clone()
    }

    fn get_param(&self, id: &str) -> Option<ParamValue> {
        let st = self.state.lock().unwrap();
        self.value(&st, id)
    }

    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()> {
        let api = api()?;
        let desc = self
            .descs
            .iter()
            .find(|d| d.id == id)
            .ok_or_else(|| DeviceError::Config(format!("unknown soapy parameter '{id}'")))?;
        let v = desc.coerce(value).map_err(DeviceError::Config)?;
        let mut st = self.state.lock().unwrap();
        let _g = self.shared.lock.lock().unwrap();
        let d = self.shared.dev;
        unsafe {
            match id {
                "gain_mode" => {
                    let manual = v.as_text() == Some("manual");
                    check(api, "setGainMode", (api.set_gain_mode)(d, RX, 0, !manual))?;
                    if manual {
                        if let Some(g) = self.value(&st, "gain").and_then(|g| g.as_f64()) {
                            check(api, "setGain", (api.set_gain)(d, RX, 0, g))?;
                        }
                    }
                }
                "gain" => {
                    if self.descs.iter().any(|d| d.id == "gain_mode") {
                        check(api, "setGainMode", (api.set_gain_mode)(d, RX, 0, false))?;
                    }
                    check(
                        api,
                        "setGain",
                        (api.set_gain)(d, RX, 0, v.as_f64().unwrap_or(0.0)),
                    )?
                }
                "tx_gain" => check(
                    api,
                    "setGain(TX)",
                    (api.set_gain)(d, TX, 0, v.as_f64().unwrap_or(0.0)),
                )?,
                "ppm" => check(
                    api,
                    "setFrequencyCorrection",
                    (api.set_freq_correction)(d, RX, 0, v.as_f64().unwrap_or(0.0)),
                )?,
                "antenna" | "tx_antenna" => {
                    // Soapy antenna names are case-sensitive; the choice list is lower case.
                    let dir = if id == "antenna" { RX } else { TX };
                    let mut n = 0;
                    let ants = take_strings(api, (api.list_antennas)(d, dir, 0, &mut n), n);
                    let want = v.as_text().unwrap_or_default();
                    let name = ants
                        .iter()
                        .find(|a| a.eq_ignore_ascii_case(want))
                        .cloned()
                        .unwrap_or_else(|| want.to_string());
                    check(
                        api,
                        "setAntenna",
                        (api.set_antenna)(d, dir, 0, cs(&name).as_ptr()),
                    )?
                }
                _ => unreachable!(),
            }
        }
        st.values.retain(|(k, _)| k != id);
        st.values.push((id.to_string(), v));
        Ok(())
    }

    fn center_freq(&self) -> f64 {
        self.state.lock().unwrap().center
    }

    fn set_center_freq(&self, hz: f64) -> Result<f64> {
        let api = api()?;
        let mut st = self.state.lock().unwrap();
        let _g = self.shared.lock.lock().unwrap();
        unsafe {
            check(
                api,
                "setFrequency",
                (api.set_frequency)(self.shared.dev, RX, 0, hz, std::ptr::null()),
            )?;
            st.center = (api.get_frequency)(self.shared.dev, RX, 0);
        }
        if st.center <= 0.0 {
            st.center = hz;
        }
        Ok(st.center)
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn sample_rates(&self) -> Vec<f64> {
        self.rates.clone()
    }

    fn dropped_samples(&self) -> u64 {
        self.stats.dropped.load(Ordering::Relaxed)
    }
}

/// Receive thread plus its stream; dropping it stops the thread, then closes the stream.
struct RxDriver {
    shared: Arc<Shared>,
    stream: Stream,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

unsafe impl Send for RxDriver {}

impl Drop for RxDriver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Ok(api) = api() {
            let _g = self.shared.lock.lock().unwrap();
            unsafe {
                (api.deactivate_stream)(self.shared.dev, self.stream, 0, 0);
                (api.close_stream)(self.shared.dev, self.stream);
            }
        }
    }
}

struct SendPtr(usize);

fn rx_loop(
    shared: Arc<Shared>,
    stream: SendPtr,
    mtu: usize,
    mut sink: CaptureSink,
    stop: Arc<AtomicBool>,
) {
    let Ok(api) = api() else { return };
    let stream = stream.0 as Stream;
    let mut buf = vec![C32::new(0.0, 0.0); mtu];
    let mut errors = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut flags = 0;
        let mut t = 0i64;
        let ptrs = [buf.as_mut_ptr() as *mut c_void];
        let n = unsafe {
            (api.read_stream)(
                shared.dev,
                stream,
                ptrs.as_ptr(),
                mtu,
                &mut flags,
                &mut t,
                100_000,
            )
        };
        match n {
            n if n > 0 => {
                errors = 0;
                let n = n as usize;
                sink.push_with(n, |i| buf[i]);
            }
            0 | ERR_TIMEOUT => {}
            ERR_OVERFLOW => {
                // Samples lost on the device / network side; the count is unknown.
                sink.stats.dropped.fetch_add(1, Ordering::Relaxed);
            }
            e => {
                errors += 1;
                if errors >= 10 {
                    let m = unsafe { CStr::from_ptr((api.err_to_str)(e)) }.to_string_lossy();
                    tracing::error!("soapy readStream: {m} ({e}); stopping");
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    sink.stats.stopped.store(true, Ordering::Relaxed);
}

/// Transmitter for Soapy devices with TX channels.
pub struct SoapyTx {
    shared: Arc<Shared>,
    stream: Stream,
    mtu: usize,
    rate: f64,
    center: f64,
    pending: Vec<C32>,
}

unsafe impl Send for SoapyTx {}

/// Silence before / after each burst (seconds): lets the TX chain settle and flush.
const TX_LEAD_S: f64 = 0.01;
const TX_TAIL_S: f64 = 0.02;

impl TxSink for SoapyTx {
    fn kind(&self) -> TxKind {
        TxKind::Iq
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn center(&self) -> f64 {
        self.center
    }

    fn tune(&mut self, hz: f64) -> Result<f64> {
        let api = api()?;
        let _g = self.shared.lock.lock().unwrap();
        unsafe {
            check(
                api,
                "setFrequency(TX)",
                (api.set_frequency)(self.shared.dev, TX, 0, hz, std::ptr::null()),
            )?;
            let f = (api.get_frequency)(self.shared.dev, TX, 0);
            self.center = if f > 0.0 { f } else { hz };
        }
        Ok(self.center)
    }

    fn key_up(&mut self) -> Result<()> {
        self.pending.clear();
        let lead = (self.rate * TX_LEAD_S) as usize;
        self.pending.resize(lead, C32::new(0.0, 0.0));
        Ok(())
    }

    fn write_iq(&mut self, iq: &[C32]) -> Result<()> {
        self.pending.extend(
            iq.iter()
                .map(|x| C32::new(x.re.clamp(-1.0, 1.0), x.im.clamp(-1.0, 1.0))),
        );
        Ok(())
    }

    fn write_audio(&mut self, _audio: &[f32]) -> Result<()> {
        Err(DeviceError::Config("soapy TX takes IQ, not audio".into()))
    }

    fn key_down(&mut self) -> Result<()> {
        let api = api()?;
        let tail = (self.rate * TX_TAIL_S) as usize;
        let total = self.pending.len() + tail;
        self.pending.resize(total, C32::new(0.0, 0.0));
        let dev = self.shared.dev;
        let start = Instant::now();
        unsafe {
            check(
                api,
                "activateStream(TX)",
                (api.activate_stream)(dev, self.stream, 0, 0, 0),
            )?;
        }
        let mut off = 0;
        let mut result = Ok(());
        while off < total {
            let n = (total - off).min(self.mtu);
            let mut flags = if off + n == total { END_BURST } else { 0 };
            let ptrs = [self.pending[off..].as_ptr() as *const c_void];
            let rc = unsafe {
                (api.write_stream)(dev, self.stream, ptrs.as_ptr(), n, &mut flags, 0, 1_000_000)
            };
            match rc {
                rc if rc > 0 => off += rc as usize,
                ERR_TIMEOUT | ERR_UNDERFLOW => continue,
                e => {
                    let m = unsafe { CStr::from_ptr((api.err_to_str)(e)) }.to_string_lossy();
                    result = Err(DeviceError::Driver(format!("soapy writeStream: {m} ({e})")));
                    break;
                }
            }
        }
        // writeStream returns once the samples are queued; wait for them to go out.
        let dur = Duration::from_secs_f64(total as f64 / self.rate) + Duration::from_millis(50);
        if let Some(rest) = dur.checked_sub(start.elapsed()) {
            std::thread::sleep(rest);
        }
        unsafe { (api.deactivate_stream)(dev, self.stream, 0, 0) };
        self.pending = Vec::new();
        result
    }
}

impl Drop for SoapyTx {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            let _g = self.shared.lock.lock().unwrap();
            unsafe {
                (api.deactivate_stream)(self.shared.dev, self.stream, 0, 0);
                (api.close_stream)(self.shared.dev, self.stream);
            }
        }
    }
}

pub fn open(opts: &LiveOptions) -> Result<OpenedDevice> {
    let api = api()?;
    let addr = opts
        .serial
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            DeviceError::Config(
                "soapy needs a device: a SoapyRemote server (host or host:port) or Soapy \
                 arguments such as driver=remote,remote=tcp://host:55132"
                    .into(),
            )
        })?;
    let args = device_args(&addr);
    let dev = unsafe { (api.make)(cs(&args).as_ptr()) };
    if dev.is_null() {
        return Err(DeviceError::NotFound(format!(
            "soapy device '{args}': {}",
            last_error(api)
        )));
    }
    let shared = Arc::new(Shared {
        dev,
        lock: Mutex::new(()),
    });
    let (driver, hardware) = unsafe {
        (
            take_string(api, (api.driver_key)(dev)),
            take_string(api, (api.hardware_key)(dev)),
        )
    };
    if unsafe { (api.num_channels)(dev, RX) } == 0 {
        return Err(DeviceError::Driver(format!(
            "soapy device '{args}' has no receive channel"
        )));
    }
    let has_tx = unsafe { (api.num_channels)(dev, TX) } > 0;

    let rates = rate_list(api, dev);
    let want = opts.sample_rate.unwrap_or_else(|| {
        rates
            .iter()
            .copied()
            .min_by(|a, b| (a - 2.4e6).abs().total_cmp(&(b - 2.4e6).abs()))
            .unwrap_or(2.4e6)
    });
    let rate = unsafe {
        check(
            api,
            "setSampleRate",
            (api.set_sample_rate)(dev, RX, 0, want),
        )?;
        let r = (api.get_sample_rate)(dev, RX, 0);
        if r > 0.0 {
            r
        } else {
            want
        }
    };
    let (sink, cons, stats) = capture_ring(rate);
    let ctl = Arc::new(Control {
        shared: shared.clone(),
        rate,
        rates,
        descs: build_descs(api, dev, has_tx),
        state: Mutex::new(State {
            center: opts.center_freq,
            values: Vec::new(),
        }),
        stats: stats.clone(),
        has_tx,
    });
    ctl.set_center_freq(opts.center_freq)?;
    let mut params: Vec<(String, ParamValue)> = Vec::new();
    for d in &ctl.descs {
        // Start from known settings: manual gain at its default, TX gain at the minimum.
        if matches!(d.id, "gain_mode" | "gain" | "tx_gain") {
            params.push((d.id.to_string(), d.default.clone()));
        }
    }
    params.extend(opts.params.iter().cloned());
    apply_params(ctl.as_ref(), &params)?;

    let rx_stream = unsafe {
        let ch = [0usize];
        (api.setup_stream)(
            dev,
            RX,
            cs("CF32").as_ptr(),
            ch.as_ptr(),
            1,
            std::ptr::null(),
        )
    };
    if rx_stream.is_null() {
        return Err(DeviceError::Driver(format!(
            "soapy setupStream(RX): {}",
            last_error(api)
        )));
    }
    let mtu = unsafe { (api.stream_mtu)(dev, rx_stream) }.clamp(1024, 1 << 18);
    unsafe {
        check(
            api,
            "activateStream",
            (api.activate_stream)(dev, rx_stream, 0, 0, 0),
        )?;
    }

    let tx: Option<Box<dyn TxSink>> = if has_tx {
        match open_tx(api, &shared, rate, opts.center_freq) {
            Ok(t) => Some(Box::new(t)),
            Err(e) => {
                tracing::warn!("soapy: transmitter not available: {e}");
                None
            }
        }
    } else {
        None
    };

    let stop = Arc::new(AtomicBool::new(false));
    let (sh, st) = (shared.clone(), stop.clone());
    let sp = SendPtr(rx_stream as usize);
    let thread = std::thread::Builder::new()
        .name("soapy-rx".into())
        .spawn(move || rx_loop(sh, sp, mtu, sink, st))
        .map_err(|e| DeviceError::Driver(e.to_string()))?;
    tracing::info!(args = %args, driver = %driver, hardware = %hardware, rate, tx = ctl.has_tx, "SoapySDR streaming");
    let rx = RxDriver {
        shared,
        stream: rx_stream,
        stop,
        thread: Some(thread),
    };
    Ok(OpenedDevice {
        source: Box::new(RingSource::new(
            cons,
            rate,
            opts.center_freq,
            stats,
            Box::new(rx),
        )),
        control: ctl,
        tx,
    })
}

fn open_tx(api: &Api, shared: &Arc<Shared>, rate: f64, center: f64) -> Result<SoapyTx> {
    let dev = shared.dev;
    unsafe {
        check(
            api,
            "setSampleRate(TX)",
            (api.set_sample_rate)(dev, TX, 0, rate),
        )?;
        check(
            api,
            "setFrequency(TX)",
            (api.set_frequency)(dev, TX, 0, center, std::ptr::null()),
        )?;
        let ch = [0usize];
        let stream = (api.setup_stream)(
            dev,
            TX,
            cs("CF32").as_ptr(),
            ch.as_ptr(),
            1,
            std::ptr::null(),
        );
        if stream.is_null() {
            return Err(DeviceError::Driver(format!(
                "setupStream(TX): {}",
                last_error(api)
            )));
        }
        let mtu = (api.stream_mtu)(dev, stream).clamp(1024, 1 << 18);
        Ok(SoapyTx {
            shared: shared.clone(),
            stream,
            mtu,
            rate,
            center,
            pending: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_to_args() {
        assert_eq!(
            device_args("pi.local"),
            "driver=remote,remote=tcp://pi.local:55132"
        );
        assert_eq!(
            device_args("10.0.0.2:1234"),
            "driver=remote,remote=tcp://10.0.0.2:1234"
        );
        assert_eq!(device_args("tcp://h:7/"), "driver=remote,remote=tcp://h:7");
        assert_eq!(device_args("[::1]:9"), "driver=remote,remote=tcp://[::1]:9");
        assert_eq!(device_args("driver=hackrf"), "driver=hackrf");
    }
}
