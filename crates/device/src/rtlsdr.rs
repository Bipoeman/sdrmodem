//! RTL-SDR backend via librtlsdr (loaded at runtime).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use libloading::Library;

use crate::dynlib::{candidates, open_first, sym};
use crate::live::{
    apply_params, capture_ring, select, CaptureSink, CaptureStats, DeviceControl, DeviceListing,
    LiveOptions, OpenedDevice, RingSource,
};
use crate::params::{ParamDesc, ParamKind, ParamValue};
use crate::{DeviceError, Result, C32};

type Dev = *mut c_void;
type ReadCb = unsafe extern "C" fn(buf: *mut u8, len: u32, ctx: *mut c_void);

#[allow(dead_code)]
struct Api {
    lib: Library,
    get_device_count: unsafe extern "C" fn() -> u32,
    get_device_name: unsafe extern "C" fn(u32) -> *const c_char,
    get_device_usb_strings:
        unsafe extern "C" fn(u32, *mut c_char, *mut c_char, *mut c_char) -> c_int,
    open: unsafe extern "C" fn(*mut Dev, u32) -> c_int,
    close: unsafe extern "C" fn(Dev) -> c_int,
    set_center_freq: unsafe extern "C" fn(Dev, u32) -> c_int,
    get_center_freq: unsafe extern "C" fn(Dev) -> u32,
    set_freq_correction: unsafe extern "C" fn(Dev, c_int) -> c_int,
    get_tuner_gains: unsafe extern "C" fn(Dev, *mut c_int) -> c_int,
    set_tuner_gain: unsafe extern "C" fn(Dev, c_int) -> c_int,
    set_tuner_gain_mode: unsafe extern "C" fn(Dev, c_int) -> c_int,
    set_sample_rate: unsafe extern "C" fn(Dev, u32) -> c_int,
    get_sample_rate: unsafe extern "C" fn(Dev) -> u32,
    set_agc_mode: unsafe extern "C" fn(Dev, c_int) -> c_int,
    set_direct_sampling: unsafe extern "C" fn(Dev, c_int) -> c_int,
    set_offset_tuning: unsafe extern "C" fn(Dev, c_int) -> c_int,
    reset_buffer: unsafe extern "C" fn(Dev) -> c_int,
    read_async: unsafe extern "C" fn(Dev, ReadCb, *mut c_void, u32, u32) -> c_int,
    cancel_async: unsafe extern "C" fn(Dev) -> c_int,
    /// Not present in very old librtlsdr builds.
    set_bias_tee: Option<unsafe extern "C" fn(Dev, c_int) -> c_int>,
}

// SAFETY: the API is a table of C function pointers plus the library handle.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DeviceError::Library(e.clone()))
}

fn load() -> Result<Api> {
    let names = candidates("rtlsdr", &["2", "0"]);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let lib = open_first("librtlsdr", &refs)?;
    // SAFETY: signatures match rtl-sdr.h.
    unsafe {
        Ok(Api {
            get_device_count: sym(&lib, "rtlsdr_get_device_count")?,
            get_device_name: sym(&lib, "rtlsdr_get_device_name")?,
            get_device_usb_strings: sym(&lib, "rtlsdr_get_device_usb_strings")?,
            open: sym(&lib, "rtlsdr_open")?,
            close: sym(&lib, "rtlsdr_close")?,
            set_center_freq: sym(&lib, "rtlsdr_set_center_freq")?,
            get_center_freq: sym(&lib, "rtlsdr_get_center_freq")?,
            set_freq_correction: sym(&lib, "rtlsdr_set_freq_correction")?,
            get_tuner_gains: sym(&lib, "rtlsdr_get_tuner_gains")?,
            set_tuner_gain: sym(&lib, "rtlsdr_set_tuner_gain")?,
            set_tuner_gain_mode: sym(&lib, "rtlsdr_set_tuner_gain_mode")?,
            set_sample_rate: sym(&lib, "rtlsdr_set_sample_rate")?,
            get_sample_rate: sym(&lib, "rtlsdr_get_sample_rate")?,
            set_agc_mode: sym(&lib, "rtlsdr_set_agc_mode")?,
            set_direct_sampling: sym(&lib, "rtlsdr_set_direct_sampling")?,
            set_offset_tuning: sym(&lib, "rtlsdr_set_offset_tuning")?,
            reset_buffer: sym(&lib, "rtlsdr_reset_buffer")?,
            read_async: sym(&lib, "rtlsdr_read_async")?,
            cancel_async: sym(&lib, "rtlsdr_cancel_async")?,
            set_bias_tee: sym(&lib, "rtlsdr_set_bias_tee").ok(),
            lib,
        })
    }
}

fn check(what: &str, rc: c_int) -> Result<()> {
    if rc < 0 {
        Err(DeviceError::Driver(format!("rtlsdr_{what} failed ({rc})")))
    } else {
        Ok(())
    }
}

pub fn list() -> Result<Vec<DeviceListing>> {
    let api = api()?;
    let n = unsafe { (api.get_device_count)() };
    let mut out = Vec::new();
    for i in 0..n {
        let mut m = [0 as c_char; 256];
        let mut p = [0 as c_char; 256];
        let mut s = [0 as c_char; 256];
        let rc = unsafe {
            (api.get_device_usb_strings)(i, m.as_mut_ptr(), p.as_mut_ptr(), s.as_mut_ptr())
        };
        let cs = |b: &[c_char]| {
            unsafe { CStr::from_ptr(b.as_ptr()) }
                .to_string_lossy()
                .trim()
                .to_string()
        };
        let name = unsafe { CStr::from_ptr((api.get_device_name)(i)) }
            .to_string_lossy()
            .to_string();
        let description = if rc == 0 {
            format!("{} {} ({name})", cs(&m), cs(&p))
        } else {
            name
        };
        out.push(DeviceListing {
            kind: "rtlsdr",
            index: i,
            serial: if rc == 0 { cs(&s) } else { String::new() },
            description,
        });
    }
    Ok(out)
}

pub const SAMPLE_RATES: &[f64] = &[
    250_000.0,
    1_024_000.0,
    1_536_000.0,
    1_800_000.0,
    1_920_000.0,
    2_048_000.0,
    2_400_000.0,
    2_560_000.0,
    2_880_000.0,
    3_200_000.0,
];
pub const DEFAULT_RATE: f64 = 2_400_000.0;

struct State {
    center: f64,
    rate: f64,
    values: Vec<(String, ParamValue)>,
}

struct RtlControl {
    dev: Dev,
    gains_db: Vec<f64>,
    state: Mutex<State>,
    stats: Arc<CaptureStats>,
    /// Set (under the state lock) once the device handle is closed.
    closed: std::sync::atomic::AtomicBool,
}

// SAFETY: librtlsdr allows control calls from another thread while read_async runs; the
// mutex serialises our control calls.
unsafe impl Send for RtlControl {}
unsafe impl Sync for RtlControl {}

impl RtlControl {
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
                    min: 0.0,
                    max,
                    values: Some(self.gains_db.clone()),
                },
                unit: "dB",
                tooltip: "Fixed tuner gain; snaps to the steps the tuner supports",
                default: ParamValue::Float(
                    self.gains_db
                        .iter()
                        .copied()
                        .find(|g| *g >= 30.0)
                        .unwrap_or(max),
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
                tooltip: "Crystal error correction",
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
                tooltip:
                    "Supply 4.5 V on the antenna input (for LNAs). Never into a shorted antenna!",
                default: ParamValue::Bool(false),
                visible_when: None,
            },
        ]
    }
}

impl DeviceControl for RtlControl {
    fn params(&self) -> Vec<ParamDesc> {
        self.descs()
    }

    fn get_param(&self, id: &str) -> Option<ParamValue> {
        let st = self.state.lock().unwrap();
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

    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()> {
        let api = api()?;
        let desc = self
            .descs()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| DeviceError::Config(format!("unknown rtlsdr parameter '{id}'")))?;
        let v = desc.coerce(value).map_err(DeviceError::Config)?;
        let mut st = self.state.lock().unwrap();
        if self.closed.load(Ordering::Relaxed) {
            return Err(DeviceError::Driver("device closed".into()));
        }
        let d = self.dev;
        unsafe {
            match id {
                "gain_mode" => {
                    let manual = v.as_text() == Some("manual");
                    check(
                        "set_tuner_gain_mode",
                        (api.set_tuner_gain_mode)(d, manual as c_int),
                    )?;
                    if manual {
                        let g = st
                            .values
                            .iter()
                            .find(|(k, _)| k == "tuner_gain")
                            .and_then(|(_, v)| v.as_f64())
                            .or_else(|| self.descs()[1].default.as_f64())
                            .unwrap_or(30.0);
                        check(
                            "set_tuner_gain",
                            (api.set_tuner_gain)(d, (g * 10.0).round() as c_int),
                        )?;
                    }
                }
                "tuner_gain" => {
                    let g = v.as_f64().unwrap_or(0.0);
                    check("set_tuner_gain_mode", (api.set_tuner_gain_mode)(d, 1))?;
                    check(
                        "set_tuner_gain",
                        (api.set_tuner_gain)(d, (g * 10.0).round() as c_int),
                    )?;
                }
                "rtl_agc" => check(
                    "set_agc_mode",
                    (api.set_agc_mode)(d, v.as_bool().unwrap_or(false) as c_int),
                )?,
                "ppm" => {
                    let rc = (api.set_freq_correction)(d, v.as_i64().unwrap_or(0) as c_int);
                    // -2 means "unchanged", which is fine.
                    if rc < 0 && rc != -2 {
                        check("set_freq_correction", rc)?;
                    }
                }
                "offset_tuning" => check(
                    "set_offset_tuning",
                    (api.set_offset_tuning)(d, v.as_bool().unwrap_or(false) as c_int),
                )?,
                "direct_sampling" => {
                    let m = match v.as_text() {
                        Some("i") => 1,
                        Some("q") => 2,
                        _ => 0,
                    };
                    check("set_direct_sampling", (api.set_direct_sampling)(d, m))?;
                }
                "bias_tee" => match api.set_bias_tee {
                    Some(f) => check("set_bias_tee", f(d, v.as_bool().unwrap_or(false) as c_int))?,
                    None => {
                        return Err(DeviceError::Driver(
                            "this librtlsdr has no bias-tee support".into(),
                        ))
                    }
                },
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
        if !(0.0..=u32::MAX as f64).contains(&hz) {
            return Err(DeviceError::Config(format!("frequency {hz} out of range")));
        }
        let mut st = self.state.lock().unwrap();
        if self.closed.load(Ordering::Relaxed) {
            return Err(DeviceError::Driver("device closed".into()));
        }
        unsafe {
            check(
                "set_center_freq",
                (api.set_center_freq)(self.dev, hz.round() as u32),
            )?;
            st.center = (api.get_center_freq)(self.dev) as f64;
        }
        Ok(st.center)
    }

    fn sample_rate(&self) -> f64 {
        self.state.lock().unwrap().rate
    }

    fn sample_rates(&self) -> Vec<f64> {
        SAMPLE_RATES.to_vec()
    }

    fn dropped_samples(&self) -> u64 {
        self.stats.dropped.load(Ordering::Relaxed)
    }
}

/// Owns the device handle and the async-read thread; dropping it stops and closes the device.
struct Driver {
    ctl: Arc<RtlControl>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            unsafe { (api.cancel_async)(self.ctl.dev) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            let _st = self.ctl.state.lock().unwrap();
            self.ctl.closed.store(true, Ordering::Relaxed);
            unsafe { (api.close)(self.ctl.dev) };
        }
    }
}

struct CbCtx {
    sink: CaptureSink,
}

unsafe extern "C" fn on_samples(buf: *mut u8, len: u32, ctx: *mut c_void) {
    let ctx = &mut *(ctx as *mut CbCtx);
    let bytes = std::slice::from_raw_parts(buf, len as usize);
    ctx.sink.push_with(bytes.len() / 2, |i| {
        C32::new(
            (bytes[2 * i] as f32 - 127.4) / 128.0,
            (bytes[2 * i + 1] as f32 - 127.4) / 128.0,
        )
    });
}

pub fn open(opts: &LiveOptions) -> Result<OpenedDevice> {
    let api = api()?;
    let devs = list()?;
    let pick = select(&devs, opts, "RTL-SDR")?.clone();
    let mut dev: Dev = std::ptr::null_mut();
    unsafe { check("open", (api.open)(&mut dev, pick.index))? };

    // Tuner gain table.
    let n = unsafe { (api.get_tuner_gains)(dev, std::ptr::null_mut()) };
    let mut g = vec![0 as c_int; n.max(0) as usize];
    if n > 0 {
        unsafe { (api.get_tuner_gains)(dev, g.as_mut_ptr()) };
    }
    let gains_db: Vec<f64> = g.iter().map(|&x| x as f64 / 10.0).collect();

    let rate = opts.sample_rate.unwrap_or(DEFAULT_RATE);
    let setup = || -> Result<()> {
        unsafe {
            check(
                "set_sample_rate",
                (api.set_sample_rate)(dev, rate.round() as u32),
            )?;
            check(
                "set_center_freq",
                (api.set_center_freq)(dev, opts.center_freq.round() as u32),
            )?;
            check("reset_buffer", (api.reset_buffer)(dev))?;
        }
        Ok(())
    };
    if let Err(e) = setup() {
        unsafe { (api.close)(dev) };
        return Err(e);
    }
    let actual_rate = unsafe { (api.get_sample_rate)(dev) } as f64;
    let center = unsafe { (api.get_center_freq)(dev) } as f64;

    let (sink, cons, stats) = capture_ring(actual_rate);
    let ctl = Arc::new(RtlControl {
        dev,
        gains_db,
        state: Mutex::new(State {
            center,
            rate: actual_rate,
            values: Vec::new(),
        }),
        stats: stats.clone(),
        closed: Default::default(),
    });
    // Defaults first (manual gain ~30 dB), then the profile's values.
    let mut params: Vec<(String, ParamValue)> =
        vec![("gain_mode".into(), ParamValue::Text("manual".into()))];
    params.extend(opts.params.iter().cloned());
    if let Err(e) = apply_params(ctl.as_ref(), &params) {
        unsafe { (api.close)(dev) };
        return Err(e);
    }

    let ctx = Box::new(CbCtx { sink });
    let dev_addr = dev as usize;
    let stats_t = stats.clone();
    let thread = std::thread::Builder::new()
        .name("rtlsdr-rx".into())
        .spawn(move || {
            let ctx_ptr = Box::into_raw(ctx);
            // 15 buffers × 256 KiB (multiple of 512 as librtlsdr requires): ~0.8 s at 2.4 MSPS.
            let rc = unsafe {
                (api.read_async)(
                    dev_addr as Dev,
                    on_samples,
                    ctx_ptr as *mut c_void,
                    15,
                    262_144,
                )
            };
            // SAFETY: read_async has returned, so the callback can no longer run.
            drop(unsafe { Box::from_raw(ctx_ptr) });
            if rc < 0 {
                tracing::error!("rtlsdr_read_async ended with {rc} (device unplugged?)");
            }
            stats_t.stopped.store(true, Ordering::Relaxed);
        })
        .map_err(|e| DeviceError::Driver(e.to_string()))?;

    tracing::info!(serial = %pick.serial, device = %pick.description, rate = actual_rate, center, "RTL-SDR streaming");
    let driver = Driver {
        ctl: ctl.clone(),
        thread: Some(thread),
    };
    Ok(OpenedDevice {
        source: Box::new(RingSource::new(
            cons,
            actual_rate,
            center,
            stats,
            Box::new(driver),
        )),
        control: ctl,
        tx: None,
    })
}
