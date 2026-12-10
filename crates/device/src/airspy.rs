//! Airspy (R2 / Mini) backend via libairspy (loaded at runtime).

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use libloading::Library;

use crate::dynlib::{candidates, open_first, sym};
use crate::live::{
    apply_params, capture_ring, select, CaptureSink, CaptureStats, DeviceControl, DeviceListing,
    LiveOptions, OpenedDevice, RingSource,
};
use crate::params::{ParamDesc, ParamKind, ParamValue};
use crate::{DeviceError, Result, C32};

type Dev = *mut c_void;

#[repr(C)]
struct Transfer {
    device: Dev,
    ctx: *mut c_void,
    samples: *mut c_void,
    sample_count: c_int,
    dropped_samples: u64,
    sample_type: c_int,
}

type SampleCb = unsafe extern "C" fn(*mut Transfer) -> c_int;

const SAMPLE_FLOAT32_IQ: c_int = 0;

#[allow(dead_code)]
struct Api {
    lib: Library,
    list_devices: unsafe extern "C" fn(*mut u64, c_int) -> c_int,
    open_sn: unsafe extern "C" fn(*mut Dev, u64) -> c_int,
    close: unsafe extern "C" fn(Dev) -> c_int,
    get_samplerates: unsafe extern "C" fn(Dev, *mut u32, u32) -> c_int,
    set_samplerate: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_sample_type: unsafe extern "C" fn(Dev, c_int) -> c_int,
    start_rx: unsafe extern "C" fn(Dev, SampleCb, *mut c_void) -> c_int,
    stop_rx: unsafe extern "C" fn(Dev) -> c_int,
    set_freq: unsafe extern "C" fn(Dev, u32) -> c_int,
    set_lna_gain: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_mixer_gain: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_vga_gain: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_lna_agc: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_mixer_agc: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_linearity_gain: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_sensitivity_gain: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_rf_bias: unsafe extern "C" fn(Dev, u8) -> c_int,
    set_packing: unsafe extern "C" fn(Dev, u8) -> c_int,
}

// SAFETY: table of C function pointers plus the library handle.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| DeviceError::Library(e.clone()))
}

fn load() -> Result<Api> {
    let names = candidates("airspy", &["0"]);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let lib = open_first("libairspy", &refs)?;
    // SAFETY: signatures match airspy.h (libairspy 1.0.x).
    unsafe {
        Ok(Api {
            list_devices: sym(&lib, "airspy_list_devices")?,
            open_sn: sym(&lib, "airspy_open_sn")?,
            close: sym(&lib, "airspy_close")?,
            get_samplerates: sym(&lib, "airspy_get_samplerates")?,
            set_samplerate: sym(&lib, "airspy_set_samplerate")?,
            set_sample_type: sym(&lib, "airspy_set_sample_type")?,
            start_rx: sym(&lib, "airspy_start_rx")?,
            stop_rx: sym(&lib, "airspy_stop_rx")?,
            set_freq: sym(&lib, "airspy_set_freq")?,
            set_lna_gain: sym(&lib, "airspy_set_lna_gain")?,
            set_mixer_gain: sym(&lib, "airspy_set_mixer_gain")?,
            set_vga_gain: sym(&lib, "airspy_set_vga_gain")?,
            set_lna_agc: sym(&lib, "airspy_set_lna_agc")?,
            set_mixer_agc: sym(&lib, "airspy_set_mixer_agc")?,
            set_linearity_gain: sym(&lib, "airspy_set_linearity_gain")?,
            set_sensitivity_gain: sym(&lib, "airspy_set_sensitivity_gain")?,
            set_rf_bias: sym(&lib, "airspy_set_rf_bias")?,
            set_packing: sym(&lib, "airspy_set_packing")?,
            lib,
        })
    }
}

fn check(what: &str, rc: c_int) -> Result<()> {
    if rc != 0 {
        Err(DeviceError::Driver(format!("airspy_{what} failed ({rc})")))
    } else {
        Ok(())
    }
}

pub fn list() -> Result<Vec<DeviceListing>> {
    let api = api()?;
    let mut serials = [0u64; 16];
    let n = unsafe { (api.list_devices)(serials.as_mut_ptr(), serials.len() as c_int) };
    Ok((0..n.clamp(0, 16) as usize)
        .map(|i| DeviceListing {
            kind: "airspy",
            index: i as u32,
            serial: format!("{:016X}", serials[i]),
            description: "Airspy".into(),
        })
        .collect())
}

fn descs() -> Vec<ParamDesc> {
    let int = |min, max| ParamKind::Int { min, max };
    let manual = Some(("gain_mode", "manual"));
    vec![
        ParamDesc {
            id: "gain_mode",
            label: "Gain mode",
            group: "Gain",
            kind: ParamKind::Choice(vec!["linearity".into(), "sensitivity".into(), "manual".into()]),
            unit: "",
            tooltip: "Linearity: best for strong signals nearby. Sensitivity: best for weak signals. Manual: set LNA/Mixer/VGA yourself",
            default: ParamValue::Text("linearity".into()),
            visible_when: None,
        },
        ParamDesc {
            id: "gain",
            label: "Gain",
            group: "Gain",
            kind: int(0, 21),
            unit: "",
            tooltip: "Combined gain step for the linearity/sensitivity presets",
            default: ParamValue::Int(14),
            visible_when: None,
        },
        ParamDesc {
            id: "lna_gain",
            label: "LNA",
            group: "Gain",
            kind: int(0, 14),
            unit: "",
            tooltip: "Low-noise amplifier gain step",
            default: ParamValue::Int(10),
            visible_when: manual,
        },
        ParamDesc {
            id: "mixer_gain",
            label: "Mixer",
            group: "Gain",
            kind: int(0, 15),
            unit: "",
            tooltip: "Mixer gain step",
            default: ParamValue::Int(10),
            visible_when: manual,
        },
        ParamDesc {
            id: "vga_gain",
            label: "VGA",
            group: "Gain",
            kind: int(0, 15),
            unit: "",
            tooltip: "IF (VGA) gain step",
            default: ParamValue::Int(8),
            visible_when: manual,
        },
        ParamDesc {
            id: "lna_agc",
            label: "LNA AGC",
            group: "Gain",
            kind: ParamKind::Bool,
            unit: "",
            tooltip: "Automatic LNA gain (manual mode)",
            default: ParamValue::Bool(false),
            visible_when: manual,
        },
        ParamDesc {
            id: "mixer_agc",
            label: "Mixer AGC",
            group: "Gain",
            kind: ParamKind::Bool,
            unit: "",
            tooltip: "Automatic mixer gain (manual mode)",
            default: ParamValue::Bool(false),
            visible_when: manual,
        },
        ParamDesc {
            id: "bias_tee",
            label: "Bias-T",
            group: "Hardware",
            kind: ParamKind::Bool,
            unit: "",
            tooltip: "Supply 4.5 V on the antenna input (for LNAs)",
            default: ParamValue::Bool(false),
            visible_when: None,
        },
        ParamDesc {
            id: "packing",
            label: "USB packing",
            group: "Hardware",
            kind: ParamKind::Bool,
            unit: "",
            tooltip: "12-bit sample packing: less USB bandwidth (helps on Raspberry Pi / busy hubs)",
            default: ParamValue::Bool(false),
            visible_when: None,
        },
    ]
}

struct State {
    center: f64,
    rate: f64,
    values: Vec<(String, ParamValue)>,
}

struct AirspyControl {
    dev: Dev,
    rates: Vec<f64>,
    state: Mutex<State>,
    stats: Arc<CaptureStats>,
    closed: AtomicBool,
}

// SAFETY: libairspy control calls are allowed while streaming; we serialise them.
unsafe impl Send for AirspyControl {}
unsafe impl Sync for AirspyControl {}

impl AirspyControl {
    fn value(st: &State, id: &str) -> ParamValue {
        st.values
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| descs().into_iter().find(|d| d.id == id).unwrap().default)
    }

    /// Re-apply the gain configuration implied by the current values.
    fn apply_gain(&self, st: &State) -> Result<()> {
        let api = api()?;
        let d = self.dev;
        let u = |id: &str| Self::value(st, id).as_i64().unwrap_or(0) as u8;
        let b = |id: &str| Self::value(st, id).as_bool().unwrap_or(false) as u8;
        unsafe {
            match Self::value(st, "gain_mode").as_text() {
                Some("sensitivity") => check(
                    "set_sensitivity_gain",
                    (api.set_sensitivity_gain)(d, u("gain")),
                ),
                Some("manual") => {
                    check("set_lna_agc", (api.set_lna_agc)(d, b("lna_agc")))?;
                    check("set_mixer_agc", (api.set_mixer_agc)(d, b("mixer_agc")))?;
                    check("set_lna_gain", (api.set_lna_gain)(d, u("lna_gain")))?;
                    check("set_mixer_gain", (api.set_mixer_gain)(d, u("mixer_gain")))?;
                    check("set_vga_gain", (api.set_vga_gain)(d, u("vga_gain")))
                }
                _ => check("set_linearity_gain", (api.set_linearity_gain)(d, u("gain"))),
            }
        }
    }
}

impl DeviceControl for AirspyControl {
    fn params(&self) -> Vec<ParamDesc> {
        descs()
    }

    fn get_param(&self, id: &str) -> Option<ParamValue> {
        descs()
            .iter()
            .any(|d| d.id == id)
            .then(|| Self::value(&self.state.lock().unwrap(), id))
    }

    fn set_param(&self, id: &str, value: &ParamValue) -> Result<()> {
        let api = api()?;
        let desc = descs()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| DeviceError::Config(format!("unknown airspy parameter '{id}'")))?;
        let v = desc.coerce(value).map_err(DeviceError::Config)?;
        let mut st = self.state.lock().unwrap();
        if self.closed.load(Ordering::Relaxed) {
            return Err(DeviceError::Driver("device closed".into()));
        }
        let old = st.values.clone();
        st.values.retain(|(k, _)| k != id);
        st.values.push((id.to_string(), v.clone()));
        let r = unsafe {
            match id {
                "bias_tee" => check(
                    "set_rf_bias",
                    (api.set_rf_bias)(self.dev, v.as_bool().unwrap_or(false) as u8),
                ),
                "packing" => check(
                    "set_packing",
                    (api.set_packing)(self.dev, v.as_bool().unwrap_or(false) as u8),
                ),
                _ => self.apply_gain(&st),
            }
        };
        if r.is_err() {
            st.values = old;
        }
        r
    }

    fn center_freq(&self) -> f64 {
        self.state.lock().unwrap().center
    }

    fn set_center_freq(&self, hz: f64) -> Result<f64> {
        let api = api()?;
        if !(24e6..=1.8e9).contains(&hz) {
            return Err(DeviceError::Config(format!(
                "Airspy tunes 24 MHz – 1.8 GHz, not {hz} Hz"
            )));
        }
        let mut st = self.state.lock().unwrap();
        if self.closed.load(Ordering::Relaxed) {
            return Err(DeviceError::Driver("device closed".into()));
        }
        unsafe { check("set_freq", (api.set_freq)(self.dev, hz.round() as u32))? };
        st.center = hz.round();
        Ok(st.center)
    }

    fn sample_rate(&self) -> f64 {
        self.state.lock().unwrap().rate
    }

    fn sample_rates(&self) -> Vec<f64> {
        self.rates.clone()
    }

    fn dropped_samples(&self) -> u64 {
        self.stats.dropped.load(Ordering::Relaxed)
    }
}

struct CbCtx {
    sink: CaptureSink,
}

unsafe extern "C" fn on_samples(t: *mut Transfer) -> c_int {
    let t = &*t;
    let ctx = &mut *(t.ctx as *mut CbCtx);
    if t.dropped_samples > 0 {
        ctx.sink
            .stats
            .dropped
            .fetch_add(t.dropped_samples, Ordering::Relaxed);
    }
    let n = t.sample_count.max(0) as usize;
    let s = std::slice::from_raw_parts(t.samples as *const f32, 2 * n);
    ctx.sink.push_with(n, |i| C32::new(s[2 * i], s[2 * i + 1]));
    0
}

struct Driver {
    ctl: Arc<AirspyControl>,
    ctx: *mut CbCtx,
}

// SAFETY: ctx is only touched by the libairspy thread until stop_rx returns.
unsafe impl Send for Driver {}

impl Drop for Driver {
    fn drop(&mut self) {
        if let Ok(api) = api() {
            let _st = self.ctl.state.lock().unwrap();
            self.ctl.closed.store(true, Ordering::Relaxed);
            unsafe {
                (api.stop_rx)(self.ctl.dev);
                (api.close)(self.ctl.dev);
                drop(Box::from_raw(self.ctx));
            }
        }
    }
}

pub fn open(opts: &LiveOptions) -> Result<OpenedDevice> {
    let api = api()?;
    let devs = list()?;
    let pick = select(&devs, opts, "Airspy")?.clone();
    let serial = u64::from_str_radix(&pick.serial, 16).unwrap_or(0);
    let mut dev: Dev = std::ptr::null_mut();
    unsafe { check("open_sn", (api.open_sn)(&mut dev, serial))? };
    let fail = |e: DeviceError| {
        unsafe { (api.close)(dev) };
        e
    };

    let mut count = 0u32;
    unsafe { (api.get_samplerates)(dev, &mut count, 0) };
    let mut rates_u = vec![0u32; count as usize];
    if count > 0 {
        unsafe { (api.get_samplerates)(dev, rates_u.as_mut_ptr(), count) };
    }
    let mut rates: Vec<f64> = rates_u.iter().map(|&r| r as f64).collect();
    rates.sort_by(f64::total_cmp);
    let rate = match opts.sample_rate {
        Some(r) => *rates
            .iter()
            .find(|&&x| (x - r).abs() < 1.0)
            .ok_or_else(|| {
                fail(DeviceError::Config(format!(
                    "Airspy rate {r} not supported; available: {rates:?}"
                )))
            })?,
        // Smallest rate keeps CPU low (2.5 MSPS on R2, 3 MSPS on Mini).
        None => *rates.first().unwrap_or(&2_500_000.0),
    };
    unsafe {
        check(
            "set_sample_type",
            (api.set_sample_type)(dev, SAMPLE_FLOAT32_IQ),
        )
        .map_err(fail)?;
        check("set_samplerate", (api.set_samplerate)(dev, rate as u32)).map_err(fail)?;
    }

    let (sink, cons, stats) = capture_ring(rate);
    let ctl = Arc::new(AirspyControl {
        dev,
        rates,
        state: Mutex::new(State {
            center: 0.0,
            rate,
            values: Vec::new(),
        }),
        stats: stats.clone(),
        closed: AtomicBool::new(false),
    });
    ctl.set_center_freq(opts.center_freq).map_err(fail)?;
    {
        let st = ctl.state.lock().unwrap();
        ctl.apply_gain(&st).map_err(fail)?;
    }
    apply_params(ctl.as_ref(), &opts.params).map_err(fail)?;

    let ctx = Box::into_raw(Box::new(CbCtx { sink }));
    if let Err(e) = unsafe {
        check(
            "start_rx",
            (api.start_rx)(dev, on_samples, ctx as *mut c_void),
        )
    } {
        unsafe { drop(Box::from_raw(ctx)) };
        return Err(fail(e));
    }
    tracing::info!(serial = %pick.serial, rate, center = opts.center_freq, "Airspy streaming");
    let center = ctl.center_freq();
    let driver = Driver {
        ctl: ctl.clone(),
        ctx,
    };
    Ok(OpenedDevice {
        source: Box::new(RingSource::new(cons, rate, center, stats, Box::new(driver))),
        control: ctl,
        tx: None,
    })
}
