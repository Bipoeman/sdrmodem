//! One tab = one SDR (or file): its config, running engine handle, views and sidebar.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::Arc;

use config::{ChannelConfig, DeviceConfig, DeviceKind, Mode};
use device::{DeviceListing, ParamDesc, ParamKind, ParamValue};
use eframe::egui::{self, Color32, RichText};
use engine::{DeviceHandle, DeviceRunner, DeviceStatus, EngineCmd, EngineEvent};

use crate::spectrum::{format_freq, SpecAction, SpectrumView};

pub struct Tab {
    pub cfg: DeviceConfig,
    pub handle: Option<DeviceHandle>,
    pub status: DeviceStatus,
    pub spectrum: SpectrumView,
    pub selected: Option<usize>,
    pub error: Option<String>,
    // Text buffers for frequency fields.
    center_text: String,
    chan_text: String,
    chan_text_for: Option<usize>,
    rate_text: String,
    /// Eye diagram shown for the selected channel.
    pub scope_on: bool,
    scope_for: Option<usize>,
    scope_points: Vec<[f32; 2]>,
    scope_constellation: bool,
    /// TX pane state.
    beacon: String,
    beacon_channel: usize,
    ranges_text: String,
    /// Channel being renamed and the text typed so far.
    rename: Option<(usize, String)>,
}

/// A small filled status dot (egui's default fonts have no "●" glyph).
pub fn dot(ui: &mut egui::Ui, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
    resp
}

/// Parse a frequency typed by a user. Bare numbers below 100 000 are taken as MHz.
pub fn parse_user_freq(s: &str) -> Option<f64> {
    let s = s.trim();
    let v = config::parse_freq(s)?;
    let has_suffix = s.ends_with(|c: char| c.is_ascii_alphabetic());
    Some(if !has_suffix && v < 100_000.0 {
        v * 1e6
    } else {
        v
    })
}

fn param_to_toml(v: &ParamValue) -> toml::Value {
    match v {
        ParamValue::Bool(b) => toml::Value::Boolean(*b),
        ParamValue::Int(i) => toml::Value::Integer(*i),
        ParamValue::Float(f) => toml::Value::Float(*f),
        ParamValue::Text(s) => toml::Value::String(s.clone()),
    }
}

/// Device kinds offered in the GUI, in menu order.
pub const KINDS: [DeviceKind; 7] = [
    DeviceKind::Rtlsdr,
    DeviceKind::Airspy,
    DeviceKind::Pluto,
    DeviceKind::RtlTcp,
    DeviceKind::SpyServer,
    DeviceKind::Soapy,
    DeviceKind::File,
];

/// Address field of devices opened by address: (default shown in the picker, hint, tooltip).
fn address_help(k: DeviceKind) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match k {
        DeviceKind::Pluto => (
            device::pluto::DEFAULT_URI,
            device::pluto::DEFAULT_URI,
            "libiio URI: ip:192.168.2.1 (network) or usb:1.12.5 (USB). Empty = default",
        ),
        DeviceKind::RtlTcp => (
            device::rtltcp::DEFAULT_ADDR,
            "host:1234",
            "Address of an rtl_tcp server, e.g. 192.168.1.20 or pi.local:1234 (port 1234 if omitted). \
             Start the server with: rtl_tcp -a 0.0.0.0",
        ),
        DeviceKind::SpyServer => (
            device::spyserver::DEFAULT_ADDR,
            "host:5555",
            "Address of a SpyServer, e.g. 192.168.1.20 or myserver.example:5555 (port 5555 if omitted). \
             Only its first client may tune freely and set the gain",
        ),
        DeviceKind::Soapy => (
            "",
            "host:55132 or driver=…",
            "SoapyRemote server (host or host:port, port 55132 if omitted), or any SoapySDR \
             argument string such as driver=remote,remote=tcp://pi:55132 or driver=hackrf. \
             Needs SoapySDR 0.8 and its SoapyRemote module installed on this computer",
        ),
        _ => return None,
    })
}

/// Backend name used in device listings (`DeviceListing::kind`).
pub fn kind_str(k: DeviceKind) -> &'static str {
    match k {
        DeviceKind::File => "file",
        DeviceKind::Rtlsdr => "rtlsdr",
        DeviceKind::Airspy => "airspy",
        DeviceKind::Pluto => "pluto",
        DeviceKind::RtlTcp => "rtl_tcp",
        DeviceKind::SpyServer => "spyserver",
        DeviceKind::Soapy => "soapy",
    }
}

pub fn kind_label(k: DeviceKind) -> &'static str {
    match k {
        DeviceKind::File => "File",
        DeviceKind::Rtlsdr => "RTL-SDR",
        DeviceKind::Airspy => "Airspy",
        DeviceKind::Pluto => "Pluto",
        DeviceKind::RtlTcp => "rtl_tcp",
        DeviceKind::SpyServer => "SpyServer",
        DeviceKind::Soapy => "SoapySDR / SoapyRemote",
    }
}

/// "ch{n}" for the first n from `start` that no other channel of the tab uses.
fn free_channel_name(channels: &[ChannelConfig], start: usize) -> String {
    (start..)
        .map(|n| format!("ch{n}"))
        .find(|name| !channels.iter().any(|c| c.name.as_deref() == Some(name)))
        .unwrap()
}

impl Tab {
    pub fn new(mut cfg: DeviceConfig) -> Self {
        if cfg.kind != DeviceKind::File && cfg.center_freq.is_none() {
            cfg.center_freq = Some(144_800_000.0);
        }
        if cfg.channels.is_empty() {
            let mut ch = ChannelConfig::new(Mode::Afsk1200);
            if cfg.kind != DeviceKind::File {
                ch.freq = Some(144_390_000.0);
            }
            cfg.channels.push(ch);
        }
        // Every channel gets a stored name, so the card, the spectrum marker, the packet list
        // and the logs all show the same one (the engine would otherwise invent its own).
        for i in 0..cfg.channels.len() {
            if cfg.channels[i]
                .name
                .as_deref()
                .is_none_or(|n| n.trim().is_empty())
            {
                cfg.channels[i].name = Some(free_channel_name(&cfg.channels, i));
            }
        }
        if cfg.kind == DeviceKind::File {
            // Files play in real time in the GUI so the waterfall is watchable.
            cfg.realtime = true;
        }
        let center_text = cfg
            .center_freq
            .map(|f| format!("{:.6}", f / 1e6))
            .unwrap_or_default();
        let rate_text = cfg.sample_rate.map(|r| format!("{r}")).unwrap_or_default();
        let ranges_text = format_ranges(&cfg.tx_ranges);
        Self {
            cfg,
            handle: None,
            status: DeviceStatus::default(),
            spectrum: SpectrumView::default(),
            selected: Some(0),
            error: None,
            center_text,
            chan_text: String::new(),
            chan_text_for: None,
            rate_text,
            scope_on: false,
            scope_for: None,
            scope_points: Vec::new(),
            scope_constellation: false,
            beacon: "N0CALL>APZSDR:>sdrmodem test".into(),
            beacon_channel: 0,
            ranges_text,
            rename: None,
        }
    }

    pub fn title(&self) -> String {
        let name = self
            .cfg
            .name
            .clone()
            .unwrap_or_else(|| kind_label(self.cfg.kind).to_string());
        match (self.cfg.kind, self.cfg.center_freq) {
            (DeviceKind::File, _) | (_, None) => name,
            (_, Some(f)) => format!("{name} · {:.3}", f / 1e6),
        }
    }

    pub fn running(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn start(&mut self, events: &Sender<EngineEvent>, spectrum_cfg: (usize, f64, f32)) {
        self.stop();
        self.scope_for = None;
        self.error = None;
        let mut cfg = self.cfg.clone();
        // Safety: a tab always starts disarmed in the GUI; arm explicitly (TX indicator / TX pane).
        cfg.tx_armed = false;
        if cfg.name.is_none() {
            cfg.name = Some(kind_label(cfg.kind).to_lowercase());
        }
        match DeviceRunner::new(&cfg) {
            Ok(r) => {
                let tx = r.sender();
                let _ = tx.send(EngineCmd::SetSpectrum {
                    fft_size: spectrum_cfg.0,
                    fps: spectrum_cfg.1,
                    averaging: spectrum_cfg.2,
                });
                // Remember auto-assigned KISS ports so the profile keeps them.
                for (c, (_, addr)) in self
                    .cfg
                    .channels
                    .iter_mut()
                    .filter(|c| c.enabled)
                    .zip(r.kiss_addrs())
                {
                    c.kiss_port = Some(addr.port());
                }
                match r.spawn(
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    Some(events.clone()),
                ) {
                    Ok(h) => self.handle = Some(h),
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    pub fn stop(&mut self) {
        if let Some(h) = self.handle.take() {
            if let Err(e) = h.stop() {
                self.error = Some(format!("{e:#}"));
            }
        }
    }

    pub fn send(&self, cmd: EngineCmd) {
        if let Some(h) = &self.handle {
            h.send(cmd);
        }
    }

    /// Pull the latest status/spectrum from the engine.
    pub fn poll(&mut self, ctx: &egui::Context, visible: bool) {
        if let Some(h) = &self.handle {
            h.taps.spectrum_enabled.store(visible, Ordering::Relaxed);
            self.status = h.taps.status.lock().unwrap().clone();
            let want = if self.scope_on && visible {
                self.selected
            } else {
                None
            };
            if want != self.scope_for {
                h.send(EngineCmd::SetScope(want));
                self.scope_for = want;
                self.scope_points.clear();
            }
            if want.is_some() {
                let sc = h.taps.scope.lock().unwrap();
                self.scope_points.clone_from(&sc.points);
                self.scope_constellation = sc.constellation;
            }
            if visible {
                let frame = h.taps.spectrum.lock().unwrap().clone();
                self.spectrum.update(ctx, &frame);
            }
            if let Some(e) = &self.status.error {
                self.error = Some(e.clone());
            }
            if self.status.finished && self.handle.as_ref().is_some_and(|h| h.is_finished()) {
                self.stop();
            }
        }
    }

    pub fn apply_spectrum_action(&mut self, a: SpecAction) {
        match a {
            SpecAction::SelectChannel(i) => self.selected = Some(i),
            SpecAction::TuneChannel(i, f) => self.set_channel_freq(i, f),
            SpecAction::SetCenter(f) => self.set_center(f),
            SpecAction::RenameChannel(i) => {
                self.selected = Some(i);
                self.start_rename(i);
            }
        }
    }

    fn channel_name(&self, i: usize) -> String {
        self.cfg
            .channels
            .get(i)
            .and_then(|c| c.name.clone())
            .unwrap_or_else(|| format!("ch{i}"))
    }

    fn start_rename(&mut self, i: usize) {
        if i < self.cfg.channels.len() {
            self.rename = Some((i, self.channel_name(i)));
        }
    }

    /// Apply a new channel name (also to the running engine). Names must be unique per tab.
    fn rename_channel(&mut self, i: usize, name: &str) -> std::result::Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("a channel needs a name".into());
        }
        if self
            .cfg
            .channels
            .iter()
            .enumerate()
            .any(|(j, c)| j != i && c.name.as_deref() == Some(name))
        {
            return Err(format!("another channel is already called '{name}'"));
        }
        let Some(c) = self.cfg.channels.get_mut(i) else {
            return Ok(());
        };
        c.name = Some(name.to_string());
        self.send(EngineCmd::RenameChannel {
            channel: i,
            name: name.to_string(),
        });
        Ok(())
    }

    /// The rename dialog (opened by right-clicking a channel card or spectrum marker).
    pub fn rename_window(&mut self, ctx: &egui::Context) {
        let Some((i, mut text)) = self.rename.take() else {
            return;
        };
        let (mut apply, mut cancel) = (false, false);
        let mut problem = None;
        egui::Window::new("Rename channel")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(220.0));
                if !r.has_focus() && !r.lost_focus() {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|k| k.key_pressed(egui::Key::Enter)) {
                    apply = true;
                }
                if ui.input(|k| k.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                ui.label(
                    RichText::new(
                        "Shown on the channel card, the spectrum, the packet list and in logs",
                    )
                    .weak()
                    .small(),
                );
                ui.horizontal(|ui| {
                    apply |= ui.button("Rename").clicked();
                    cancel |= ui.button("Cancel").clicked();
                });
            });
        if apply {
            match self.rename_channel(i, &text) {
                Ok(()) => return,
                Err(e) => problem = Some(e),
            }
        }
        if let Some(e) = problem {
            self.error = Some(e);
        }
        if !cancel {
            self.rename = Some((i, text));
        }
    }

    fn set_channel_freq(&mut self, i: usize, f: f64) {
        // Snap to 100 Hz.
        let f = (f / 100.0).round() * 100.0;
        if let Some(c) = self.cfg.channels.get_mut(i) {
            c.freq = Some(f);
            c.offset = None;
        }
        self.send(EngineCmd::SetChannelFreq {
            channel: i,
            freq: f,
        });
        self.chan_text_for = None;
    }

    fn set_center(&mut self, f: f64) {
        let f = (f / 1000.0).round() * 1000.0;
        self.cfg.center_freq = Some(f);
        self.center_text = format!("{:.6}", f / 1e6);
        self.send(EngineCmd::SetCenterFreq(f));
    }

    /// Sidebar contents. Returns true if the user asked to start/stop.
    pub fn sidebar(
        &mut self,
        ui: &mut egui::Ui,
        devices: &[DeviceListing],
        events: &Sender<EngineEvent>,
        spectrum_cfg: (usize, f64, f32),
    ) {
        let running = self.running();

        // ── Start / stop ───────────────────────────────────────────────
        ui.horizontal(|ui| {
            let (label, col) = if running {
                ("Stop", Color32::from_rgb(220, 80, 70))
            } else {
                ("Start", Color32::from_rgb(80, 190, 100))
            };
            if ui
                .add_sized(
                    [110.0, 28.0],
                    egui::Button::new(RichText::new(label).strong().color(col)),
                )
                .clicked()
            {
                if running {
                    self.stop();
                } else {
                    self.start(events, spectrum_cfg);
                }
            }
            if running {
                ui.label(RichText::new("running").color(Color32::from_rgb(80, 190, 100)));
            }
        });
        if let Some(e) = &self.error {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        ui.add_space(4.0);

        // ── Source ─────────────────────────────────────────────────────
        egui::CollapsingHeader::new(RichText::new("Source").strong()).default_open(true).show(ui, |ui| {
            ui.add_enabled_ui(!running, |ui| {
                egui::Grid::new("src").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                    ui.label("Type");
                    egui::ComboBox::from_id_salt("kind").selected_text(kind_label(self.cfg.kind)).show_ui(ui, |ui| {
                        for k in KINDS {
                            if ui.selectable_value(&mut self.cfg.kind, k, kind_label(k)).changed() {
                                // A serial / URI of another backend doesn't apply.
                                self.cfg.serial = None;
                            }
                        }
                    });
                    ui.end_row();
                    ui.label("Name");
                    let mut name = self.cfg.name.clone().unwrap_or_default();
                    if ui.text_edit_singleline(&mut name).changed() {
                        self.cfg.name = (!name.is_empty()).then_some(name);
                    }
                    ui.end_row();
                    match self.cfg.kind {
                        DeviceKind::File => {
                            ui.label("File");
                            let mut p = self.cfg.input.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                            if ui
                                .add(egui::TextEdit::singleline(&mut p).hint_text("path to .wav/.flac/.cu8/…"))
                                .on_hover_text("WAV/FLAC audio, raw IQ (cu8, cs8, cs16, cf32) or .sigmf-meta")
                                .changed()
                            {
                                self.cfg.input = (!p.is_empty()).then(|| p.into());
                            }
                            ui.end_row();
                            ui.label("Real time");
                            ui.checkbox(&mut self.cfg.realtime, "").on_hover_text("Play at the recording's speed");
                            ui.end_row();
                            ui.label("IQ rate");
                            if ui
                                .add(egui::TextEdit::singleline(&mut self.rate_text).hint_text("raw IQ only, e.g. 2.4M"))
                                .changed()
                            {
                                self.cfg.sample_rate = config::parse_freq(&self.rate_text);
                            }
                            ui.end_row();
                        }
                        kind => {
                            let kind_str = kind_str(kind);
                            let addr = address_help(kind);
                            let default_label = match addr {
                                Some(("", _, _)) => "none (enter an address)".into(),
                                Some((d, _, _)) => format!("default ({d})"),
                                None => "first found".into(),
                            };
                            ui.label("Device");
                            let current = self.cfg.serial.clone().unwrap_or_else(|| default_label.clone());
                            egui::ComboBox::from_id_salt("serial").selected_text(current).show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.cfg.serial, None, default_label);
                                for d in devices.iter().filter(|d| d.kind == kind_str) {
                                    ui.selectable_value(
                                        &mut self.cfg.serial,
                                        Some(d.serial.clone()),
                                        format!("{} ({})", d.serial, d.description),
                                    );
                                }
                            });
                            ui.end_row();
                            if let Some((_, hint, tip)) = addr {
                                ui.label("Address");
                                let mut uri = self.cfg.serial.clone().unwrap_or_default();
                                if ui
                                    .add(egui::TextEdit::singleline(&mut uri).hint_text(hint))
                                    .on_hover_text(tip)
                                    .changed()
                                {
                                    let uri = uri.trim();
                                    self.cfg.serial = (!uri.is_empty()).then(|| uri.to_string());
                                }
                                ui.end_row();
                            }
                        }
                    }
                });
            });

            // Live-adjustable: centre frequency and sample rate.
            egui::Grid::new("src2").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                let iq_file = self.cfg.kind == DeviceKind::File;
                ui.label("Centre (MHz)");
                let r = ui.add(egui::TextEdit::singleline(&mut self.center_text).desired_width(120.0));
                if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    match parse_user_freq(&self.center_text) {
                        Some(f) => self.set_center(f),
                        None => self.error = Some(format!("invalid frequency '{}'", self.center_text)),
                    }
                }
                r.on_hover_text(if iq_file {
                    "Centre frequency of the IQ recording (labels only)"
                } else {
                    "Tune the SDR. Enter e.g. 144.8 or 144.8M, then press Enter. Ctrl+click on the spectrum also recentres"
                });
                ui.end_row();
                if !iq_file {
                    ui.label("Sample rate");
                    let rates: Vec<f64> = if !self.status.sample_rates.is_empty() {
                        self.status.sample_rates.clone()
                    } else if matches!(self.cfg.kind, DeviceKind::Rtlsdr | DeviceKind::RtlTcp) {
                        device::rtlsdr::SAMPLE_RATES.to_vec()
                    } else {
                        Vec::new()
                    };
                    let current = self.cfg.sample_rate.or((self.status.sample_rate > 0.0).then_some(self.status.sample_rate));
                    let label = current.map(|r| format!("{:.3} MSPS", r / 1e6)).unwrap_or_else(|| "default".into());
                    egui::ComboBox::from_id_salt("rate").selected_text(label).show_ui(ui, |ui| {
                        if rates.is_empty() {
                            ui.label("Start the device to list its rates");
                        }
                        for r in rates {
                            if ui.selectable_label(current == Some(r), format!("{:.3} MSPS", r / 1e6)).clicked() {
                                self.cfg.sample_rate = Some(r);
                                self.send(EngineCmd::SetSampleRate(r));
                            }
                        }
                    });
                    ui.end_row();
                }
            });
        });

        // ── Device settings (generated from ParamDesc) ─────────────────
        if self.cfg.kind != DeviceKind::File {
            egui::CollapsingHeader::new(RichText::new("Device settings").strong()).default_open(true).show(ui, |ui| {
                if self.status.params.is_empty() {
                    ui.label(RichText::new("Start the device to adjust gains and options. Values saved in the profile are applied on start.").weak());
                } else {
                    self.params_ui(ui);
                }
            });
        }

        // ── Channels ───────────────────────────────────────────────────
        egui::CollapsingHeader::new(RichText::new("Channels").strong())
            .default_open(true)
            .show(ui, |ui| {
                self.channels_ui(ui);
            });
        egui::CollapsingHeader::new(RichText::new("Scope").strong())
            .default_open(false)
            .show(ui, |ui| self.scope_ui(ui));
    }

    /// Eye diagram of the selected channel.
    pub fn scope_ui(&mut self, ui: &mut egui::Ui) {
        ui.checkbox(&mut self.scope_on, "Show the selected channel's eye diagram / constellation")
            .on_hover_text("Demodulator output folded on the recovered symbol clock. A wide-open eye = clean signal");
        if !self.scope_on {
            return;
        }
        let w = ui.available_width().clamp(160.0, 400.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, w * 0.6), egui::Sense::hover());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, egui::CornerRadius::ZERO, Color32::from_gray(10));
        let grid = egui::Stroke::new(1.0, Color32::from_gray(45));
        p.line_segment([rect.left_center(), rect.right_center()], grid);
        p.line_segment([rect.center_top(), rect.center_bottom()], grid);
        if self.scope_points.is_empty() {
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "no data (DCD?)",
                egui::FontId::proportional(12.0),
                Color32::GRAY,
            );
            return;
        }
        let col = Color32::from_rgba_unmultiplied(120, 220, 255, 60);
        if self.scope_constellation {
            // I/Q scatter, square plot area centred in the rect.
            let r = rect.height().min(rect.width()) * 0.48;
            let c = rect.center();
            for &[x, y] in &self.scope_points {
                let px = c.x + x.clamp(-1.0, 1.0) * r;
                let py = c.y - y.clamp(-1.0, 1.0) * r;
                p.circle_filled(egui::pos2(px, py), 1.3, col);
            }
        } else {
            for &[x, y] in &self.scope_points {
                let px = rect.left() + x.clamp(0.0, 1.0) * rect.width();
                let py = rect.center().y - (y / 1.5).clamp(-1.0, 1.0) * rect.height() * 0.5;
                p.circle_filled(egui::pos2(px, py), 1.0, col);
            }
        }
    }

    fn params_ui(&mut self, ui: &mut egui::Ui) {
        let params = self.status.params.clone();
        let value_of = |id: &str| {
            params
                .iter()
                .find(|(d, _)| d.id == id)
                .map(|(_, v)| v.clone())
        };
        let mut groups: Vec<&str> = Vec::new();
        for (d, _) in &params {
            if !groups.contains(&d.group) {
                groups.push(d.group);
            }
        }
        for g in groups {
            ui.label(RichText::new(g).weak());
            egui::Grid::new(format!("params-{g}"))
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    for (d, v) in params.iter().filter(|(d, _)| d.group == g) {
                        if let Some((dep, want)) = d.visible_when {
                            if value_of(dep)
                                .and_then(|v| v.as_text().map(str::to_string))
                                .as_deref()
                                != Some(want)
                            {
                                continue;
                            }
                        }
                        ui.label(d.label).on_hover_text(d.tooltip);
                        if let Some(nv) = param_widget(ui, d, v) {
                            self.cfg.params.insert(d.id.to_string(), param_to_toml(&nv));
                            self.send(EngineCmd::SetParam(d.id.to_string(), nv));
                        }
                        ui.end_row();
                    }
                });
        }
        if self.status.dropped > 0 {
            ui.colored_label(Color32::from_rgb(230, 170, 60), format!("Dropped samples: {}", self.status.dropped))
                .on_hover_text("The computer did not keep up with the SDR. Lower the sample rate or close other programs.");
        }
    }

    fn channels_ui(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        let n = self.cfg.channels.len();
        for i in 0..n {
            let st = self.status.channels.get(i).filter(|_| running).cloned();
            let sel = self.selected == Some(i);
            let frame = egui::Frame::group(ui.style()).fill(if sel {
                Color32::from_rgb(45, 40, 25)
            } else {
                Color32::TRANSPARENT
            });
            let resp = frame
                .show(ui, |ui| {
                    let c = &self.cfg.channels[i];
                    ui.horizontal(|ui| {
                        let dcd_col = if st.as_ref().is_some_and(|s| s.dcd) {
                            Color32::from_rgb(80, 220, 100)
                        } else {
                            Color32::from_gray(70)
                        };
                        dot(ui, dcd_col).on_hover_text("DCD: data carrier detected");
                        ui.strong(c.name.clone().unwrap_or_else(|| format!("ch{i}")))
                            .on_hover_text("Right-click the card to rename this channel");
                        ui.label(RichText::new(c.mode.label()).weak());
                    });
                    let freq = st.as_ref().map(|s| s.freq).or(c.freq);
                    if let Some(f) = freq {
                        if self.cfg.kind != DeviceKind::File || self.status.iq {
                            ui.label(RichText::new(format_freq(f)).monospace());
                        }
                    }
                    match &st {
                        Some(s) => {
                            ui.horizontal(|ui| {
                                ui.label(format!("KISS :{}", s.kiss.port()))
                                    .on_hover_text(format!("{} · {} client(s)", s.kiss, s.clients));
                                if let Some((addr, n)) = s.rigctl {
                                    let (txt, col) = if n > 0 {
                                        ("tracked by rigctld", Color32::from_rgb(120, 220, 120))
                                    } else {
                                        ("rigctld", Color32::GRAY)
                                    };
                                    ui.colored_label(col, txt).on_hover_text(format!(
                                        "{addr} · {n} client(s). Point Gpredict's radio at this host:port"
                                    ));
                                }
                                ui.label(
                                    RichText::new(format!("{} ok · {} bad", s.frames, s.bad_fcs))
                                        .weak(),
                                )
                                .on_hover_text(format!(
                                    "Frames decoded / candidates that failed CRC or FEC (dropped)\n\
                                     AX.25 {} · FX.25 {} · IL2P {} · raw {}\n\
                                     FEC-corrected symbols {} · duplicates removed {}",
                                    s.decode.hdlc, s.decode.fx25, s.decode.il2p, s.decode.raw,
                                    s.decode.corrected, s.decode.duplicates
                                ));
                            });
                            if s.freq_offset.abs() >= 50.0 || s.afc_shift != 0.0 {
                                let afc = if s.afc_shift != 0.0 {
                                    format!(" · AFC {:+.0} Hz", s.afc_shift)
                                } else {
                                    String::new()
                                };
                                ui.label(
                                    RichText::new(format!("offset {:+.0} Hz{afc}", s.freq_offset))
                                        .weak(),
                                )
                                .on_hover_text(
                                    "Measured carrier offset relative to the channel (while DCD)",
                                );
                            }
                            let lvl = ((s.level_db + 80.0) / 80.0).clamp(0.0, 1.0);
                            ui.add(
                                egui::ProgressBar::new(lvl)
                                    .desired_height(6.0)
                                    .desired_width(ui.available_width()),
                            )
                            .on_hover_text(format!("Channel level {:.1} dBFS", s.level_db));
                            if !s.in_band {
                                ui.colored_label(
                                    Color32::from_rgb(230, 170, 60),
                                    "outside the SDR bandwidth",
                                );
                            }
                        }
                        None => {
                            ui.label(
                                RichText::new(format!(
                                    "KISS :{}",
                                    c.kiss_port
                                        .map(|p| p.to_string())
                                        .unwrap_or_else(|| "auto".into())
                                ))
                                .weak(),
                            );
                        }
                    }
                })
                .response;
            let resp = resp.interact(egui::Sense::click());
            if resp.clicked() {
                self.selected = Some(i);
                self.chan_text_for = None;
            }
            if resp.double_clicked() {
                self.start_rename(i);
            }
            resp.context_menu(|ui| {
                if ui.button("Rename…").clicked() {
                    self.selected = Some(i);
                    self.start_rename(i);
                    ui.close();
                }
            });
        }

        ui.horizontal(|ui| {
            if ui
                .button("+ Add")
                .on_hover_text("Add a channel (decoder + its own KISS port)")
                .clicked()
            {
                let mut ch = ChannelConfig::new(Mode::Afsk1200);
                let base = self
                    .selected
                    .and_then(|i| self.cfg.channels.get(i))
                    .and_then(|c| c.freq)
                    .or(self.cfg.center_freq);
                if self.cfg.kind != DeviceKind::File || self.status.iq {
                    ch.freq = base.map(|f| f + 25_000.0);
                }
                ch.name = Some(free_channel_name(
                    &self.cfg.channels,
                    self.cfg.channels.len(),
                ));
                self.send(EngineCmd::AddChannel(Box::new(ch.clone())));
                self.cfg.channels.push(ch);
                self.selected = Some(self.cfg.channels.len() - 1);
            }
            let can_remove = self.selected.is_some_and(|i| i < self.cfg.channels.len())
                && self.cfg.channels.len() > 1;
            if ui
                .add_enabled(can_remove, egui::Button::new("- Remove"))
                .clicked()
            {
                let i = self.selected.unwrap();
                self.cfg.channels.remove(i);
                self.send(EngineCmd::RemoveChannel(i));
                self.selected = Some(i.saturating_sub(1));
            }
        });

        // Selected channel editor.
        if let Some(i) = self.selected.filter(|&i| i < self.cfg.channels.len()) {
            ui.separator();
            if self.chan_text_for != Some(i) {
                self.chan_text = self.cfg.channels[i]
                    .freq
                    .map(|f| format!("{:.6}", f / 1e6))
                    .unwrap_or_default();
                self.chan_text_for = Some(i);
            }
            egui::Grid::new("chedit").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                ui.label("Frequency");
                let r = ui.add(egui::TextEdit::singleline(&mut self.chan_text).desired_width(120.0));
                if r.lost_focus() && ui.input(|k| k.key_pressed(egui::Key::Enter)) {
                    if let Some(f) = parse_user_freq(&self.chan_text) {
                        self.set_channel_freq(i, f);
                    }
                }
                r.on_hover_text("MHz, or with suffix (144.39M). Or click on the spectrum");
                ui.end_row();
                ui.add_enabled_ui(!running, |ui| {
                    ui.label("KISS port");
                });
                ui.add_enabled_ui(!running, |ui| {
                    let mut p = self.cfg.channels[i].kiss_port.unwrap_or(0) as u32;
                    if ui.add(egui::DragValue::new(&mut p).range(0..=65535)).on_hover_text("0 = first free from 8001. Change while stopped").changed() {
                        self.cfg.channels[i].kiss_port = (p > 0).then_some(p as u16);
                    }
                });
                ui.end_row();
                ui.add_enabled_ui(!running, |ui| ui.label("Network"));
                ui.add_enabled_ui(!running, |ui| {
                    let mut open = self.cfg.channels[i].kiss_bind.is_some_and(|a| a.is_unspecified());
                    if ui.checkbox(&mut open, "allow LAN clients")
                        .on_hover_text("Bind KISS to 0.0.0.0. KISS has no authentication — only on trusted networks")
                        .changed()
                    {
                        self.cfg.channels[i].kiss_bind = open.then(|| "0.0.0.0".parse().unwrap());
                    }
                });
                ui.end_row();
                ui.add_enabled_ui(!running, |ui| ui.label("Mode"));
                ui.add_enabled_ui(!running, |ui| {
                    let ch = &mut self.cfg.channels[i];
                    egui::ComboBox::from_id_salt("chmode").selected_text(ch.mode.label()).show_ui(ui, |ui| {
                        for m in Mode::ALL {
                            if ui.selectable_value(&mut ch.mode, m, m.label()).changed() {
                                match m {
                                    Mode::Sx127x => {
                                        ch.sx127x.get_or_insert_with(Default::default);
                                    }
                                    Mode::Lora => {
                                        ch.lora.get_or_insert_with(Default::default);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    });
                })
                .response
                .on_hover_text("Change while stopped");
                ui.end_row();
            });
            ui.add_enabled_ui(!running, |ui| {
                let ch = &mut self.cfg.channels[i];
                ui.horizontal(|ui| {
                    let mut on = ch.rigctl_port.is_some();
                    if ui.checkbox(&mut on, "rigctld")
                        .on_hover_text("Gpredict / Hamlib frequency control for this channel (Doppler). Change while stopped")
                        .changed()
                    {
                        ch.rigctl_port = on.then_some(4532 + i as u16);
                    }
                    if let Some(p) = &mut ch.rigctl_port {
                        ui.add(egui::DragValue::new(p).range(1..=65535).prefix(":"));
                    }
                });
            });
            ui.add_enabled_ui(!running, |ui| {
                let ch = &mut self.cfg.channels[i];
                ui.horizontal(|ui| {
                    ui.checkbox(&mut ch.afc, "AFC").on_hover_text(
                        "Follow the measured carrier offset (FM modes). Change while stopped",
                    );
                    ui.add_enabled(
                        ch.afc,
                        egui::DragValue::new(&mut ch.afc_range)
                            .range(100.0..=50_000.0)
                            .prefix("±")
                            .suffix(" Hz"),
                    )
                    .on_hover_text("Maximum AFC pull from the set frequency");
                });
            });
            if matches!(self.cfg.channels[i].mode, Mode::Bpsk | Mode::Qpsk) {
                ui.add_enabled_ui(!running, |ui| {
                    psk_editor(
                        ui,
                        self.cfg.channels[i]
                            .psk
                            .get_or_insert_with(Default::default),
                    )
                });
            }
            if self.cfg.channels[i].mode == Mode::Gmsk {
                ui.add_enabled_ui(!running, |ui| {
                    gmsk_editor(
                        ui,
                        self.cfg.channels[i]
                            .gmsk
                            .get_or_insert_with(Default::default),
                    )
                });
            }
            if self.cfg.channels[i].mode == Mode::Lora {
                ui.add_enabled_ui(!running, |ui| {
                    lora_editor(
                        ui,
                        self.cfg.channels[i]
                            .lora
                            .get_or_insert_with(Default::default),
                    )
                });
            }
            if self.cfg.channels[i].mode == Mode::Sx127x {
                ui.add_enabled_ui(!running, |ui| {
                    sx127x_editor(
                        ui,
                        self.cfg.channels[i]
                            .sx127x
                            .get_or_insert_with(Default::default),
                    )
                });
            }
        }
    }
}

fn format_ranges(r: &[[f64; 2]]) -> String {
    r.iter()
        .map(|x| format!("{}-{}", x[0] / 1e6, x[1] / 1e6))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parse "144-146, 430-440" (MHz) into Hz ranges.
fn parse_ranges(t: &str) -> Option<Vec<[f64; 2]>> {
    t.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (a, b) = p.split_once('-')?;
            Some([parse_user_freq(a)?, parse_user_freq(b)?])
        })
        .collect()
}

impl Tab {
    /// TX pane (shown beside the RX view): device TX setup, per-channel TX settings, beacon.
    pub fn tx_view(&mut self, ui: &mut egui::Ui) {
        let running = self.running();
        let st = self.status.clone();
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Transmit");
                let (t, c) = if !running {
                    ("device stopped", Color32::GRAY)
                } else if !st.can_tx {
                    ("this device cannot transmit", Color32::GRAY)
                } else if st.transmitting {
                    ("ON AIR", Color32::from_rgb(255, 80, 70))
                } else if st.tx_armed {
                    ("armed", Color32::from_rgb(230, 170, 60))
                } else {
                    ("disarmed", Color32::GRAY)
                };
                ui.colored_label(c, t);
                if running && st.can_tx {
                    let (label, tip) = if st.tx_armed {
                        ("Disarm", "Stop transmitting from this tab")
                    } else {
                        ("Arm transmit", "Allow this tab to transmit (enabled channels, allowed ranges only)")
                    };
                    if ui.button(label).on_hover_text(tip).clicked() {
                        self.send(EngineCmd::SetTxArmed(!st.tx_armed));
                    }
                }
            });
            ui.separator();

            // Device-level TX setup.
            ui.add_enabled_ui(!running, |ui| {
                egui::Grid::new("txdev").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
                    ui.label("Allowed ranges (MHz)");
                    let ok = parse_ranges(&self.ranges_text).is_some();
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.ranges_text)
                            .hint_text("e.g. 144-146, 430-440")
                            .desired_width(240.0)
                            .text_color_opt((!ok).then_some(Color32::LIGHT_RED)),
                    );
                    if r.changed() {
                        if let Some(v) = parse_ranges(&self.ranges_text) {
                            self.cfg.tx_ranges = v;
                        }
                    }
                    r.on_hover_text("Transmission outside these ranges is refused. Empty = transmit is refused everywhere");
                    ui.end_row();
                    ui.label("TX to file");
                    let mut p = self.cfg.tx_file.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                    if ui
                        .add(egui::TextEdit::singleline(&mut p).hint_text("optional: out.wav / out.cf32").desired_width(240.0))
                        .on_hover_text("Test without RF: .wav = modulating audio, .cf32 = IQ. Change while stopped")
                        .changed()
                    {
                        self.cfg.tx_file = (!p.is_empty()).then(|| p.into());
                    }
                    ui.end_row();
                });
            });
            ui.add_space(6.0);

            // Per-channel TX (the pane sits beside the RX spectrum, so it is a single column).
            ui.strong("TX channels");
            {
                for (i, ch) in self.cfg.channels.iter_mut().enumerate() {
                    let cst = st.channels.get(i).filter(|_| running).cloned();
                    let name = ch.name.clone().unwrap_or_else(|| format!("ch{i}"));
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let on_air = cst.as_ref().is_some_and(|s| s.tx_active);
                            dot(ui, if on_air { Color32::from_rgb(255, 60, 50) } else { Color32::from_gray(70) });
                            ui.strong(&name);
                            if let Some(s) = &cst {
                                ui.label(RichText::new(format!("{} sent · {} refused", s.tx_sent, s.tx_refused)).weak());
                            }
                        });
                        ui.add_enabled_ui(!running, |ui| {
                            let tx = ch.tx.get_or_insert_with(Default::default);
                            egui::Grid::new(format!("tx{i}")).num_columns(2).spacing([8.0, 3.0]).show(ui, |ui| {
                                ui.label("Enabled");
                                ui.checkbox(&mut tx.enabled, "").on_hover_text("Accept frames from KISS clients / beacon");
                                ui.end_row();
                                ui.label("Mode");
                                let cur = tx.mode.map(|m| m.label()).unwrap_or("same as RX");
                                egui::ComboBox::from_id_salt(format!("txm{i}")).selected_text(cur).show_ui(ui, |ui| {
                                    ui.selectable_value(&mut tx.mode, None, "same as RX");
                                    for m in Mode::ALL {
                                        ui.selectable_value(&mut tx.mode, Some(m), m.label());
                                    }
                                });
                                ui.end_row();
                                ui.label("Framing");
                                egui::ComboBox::from_id_salt(format!("txf{i}"))
                                    .selected_text(format!("{:?}", tx.framing).to_uppercase())
                                    .show_ui(ui, |ui| {
                                        for f in [config::TxFraming::Ax25, config::TxFraming::Fx25, config::TxFraming::Il2p] {
                                            ui.selectable_value(&mut tx.framing, f, format!("{f:?}").to_uppercase());
                                        }
                                    });
                                ui.end_row();
                                ui.label("TXDELAY / TXTAIL");
                                ui.horizontal(|ui| {
                                    ui.add(egui::DragValue::new(&mut tx.txdelay_ms).range(0..=2000).suffix(" ms"));
                                    ui.add(egui::DragValue::new(&mut tx.txtail_ms).range(0..=500).suffix(" ms"));
                                });
                                ui.end_row();
                                ui.label("PERSIST / SLOTTIME");
                                ui.horizontal(|ui| {
                                    ui.add(egui::DragValue::new(&mut tx.persist).range(0..=255));
                                    ui.add(egui::DragValue::new(&mut tx.slottime_ms).range(0..=1000).suffix(" ms"));
                                });
                                ui.end_row();
                                ui.label("Full duplex");
                                ui.checkbox(&mut tx.full_duplex, "").on_hover_text("Transmit without waiting for a clear channel (satellites)");
                                ui.end_row();
                                ui.label("Watchdog");
                                ui.add(egui::DragValue::new(&mut tx.max_tx_s).range(0.5..=120.0).suffix(" s max"));
                                ui.end_row();
                                ui.label("TX frequency");
                                let mut txf = ch.tx_freq.map(|f| format!("{:.6}", f / 1e6)).unwrap_or_default();
                                if ui
                                    .add(egui::TextEdit::singleline(&mut txf).hint_text("same as RX").desired_width(110.0))
                                    .changed()
                                {
                                    ch.tx_freq = parse_user_freq(&txf);
                                }
                                ui.end_row();
                            });
                        });
                    });
                }
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Send");
                ui.add(egui::TextEdit::singleline(&mut self.beacon).desired_width(320.0))
                    .on_hover_text("TNC2 text: SRC>DEST,DIGI:info");
                let names: Vec<String> =
                    self.cfg.channels.iter().enumerate().map(|(i, c)| c.name.clone().unwrap_or_else(|| format!("ch{i}"))).collect();
                egui::ComboBox::from_id_salt("beaconch")
                    .selected_text(names.get(self.beacon_channel).cloned().unwrap_or_default())
                    .show_ui(ui, |ui| {
                        for (i, n) in names.iter().enumerate() {
                            ui.selectable_value(&mut self.beacon_channel, i, n);
                        }
                    });
                let can = running && st.can_tx && st.tx_armed;
                if ui
                    .add_enabled(can, egui::Button::new("Transmit"))
                    .on_disabled_hover_text("Start the device, have a TX sink, and arm transmit first")
                    .clicked()
                {
                    match framing::ax25::parse_tnc2(&self.beacon) {
                        Ok(data) => self.send(EngineCmd::Transmit { channel: self.beacon_channel, data }),
                        Err(e) => self.error = Some(format!("beacon: {e}")),
                    }
                }
            });
        });
    }
}

/// RF-PSK channel settings.
fn psk_editor(ui: &mut egui::Ui, p: &mut config::PskConfig) {
    ui.label(RichText::new("PSK settings").weak());
    egui::Grid::new("psk").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.label("Bit rate");
        ui.add(egui::DragValue::new(&mut p.baud).range(100.0..=100_000.0).speed(100.0));
        ui.end_row();
        ui.label("G3RUH scrambler");
        ui.checkbox(&mut p.scrambler, "");
        ui.end_row();
        ui.label("Differential (BPSK)");
        ui.checkbox(&mut p.differential, "")
            .on_hover_text("Robust to phase noise / fast Doppler (default). Off = coherent, ≈1 dB better when clean");
        ui.end_row();
        ui.label("RRC roll-off");
        ui.add(egui::Slider::new(&mut p.rrc_beta, 0.2..=1.0));
        ui.end_row();
        ui.label("Freq. tolerance");
        ui.add(egui::DragValue::new(&mut p.freq_tolerance).range(0.0..=50_000.0).suffix(" Hz").speed(100.0));
        ui.end_row();
        ui.label("Audio carrier");
        ui.add(egui::DragValue::new(&mut p.audio_carrier).range(300.0..=20_000.0).suffix(" Hz").speed(10.0))
            .on_hover_text("Only for audio input (SSB recordings): where the PSK carrier sits in the audio");
        ui.end_row();
    });
}

/// GMSK / GFSK channel settings.
fn gmsk_editor(ui: &mut egui::Ui, g: &mut config::GmskConfig) {
    ui.label(RichText::new("GMSK settings").weak());
    egui::Grid::new("gmsk")
        .num_columns(2)
        .spacing([8.0, 4.0])
        .show(ui, |ui| {
            ui.label("Baud");
            ui.add(
                egui::DragValue::new(&mut g.baud)
                    .range(300.0..=100_000.0)
                    .speed(100.0),
            );
            ui.end_row();
            ui.label("Deviation");
            let mut auto = g.deviation.is_none();
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut auto, "baud/4")
                    .on_hover_text("MSK: modulation index 0.5")
                    .changed()
                {
                    g.deviation = if auto { None } else { Some(g.baud / 4.0) };
                }
                if let Some(d) = &mut g.deviation {
                    ui.add(
                        egui::DragValue::new(d)
                            .range(100.0..=50_000.0)
                            .suffix(" Hz")
                            .speed(50.0),
                    );
                }
            });
            ui.end_row();
            ui.label("Freq. tolerance");
            ui.add(
                egui::DragValue::new(&mut g.freq_tolerance)
                    .range(0.0..=50_000.0)
                    .suffix(" Hz")
                    .speed(100.0),
            )
            .on_hover_text("Residual Doppler / crystal error; widens the channel filter");
            ui.end_row();
            ui.label("G3RUH scrambler");
            ui.checkbox(&mut g.scrambler, "")
                .on_hover_text("Most amateur GMSK satellites use G3RUH scrambling");
            ui.end_row();
            ui.label("Invert");
            ui.checkbox(&mut g.invert, "");
            ui.end_row();
        });
}

/// SX127x packet settings (mirrors the chip registers).
fn sx127x_editor(ui: &mut egui::Ui, s: &mut config::Sx127xConfig) {
    ui.label(RichText::new("SX127x FSK packet settings").weak())
        .on_hover_text("Copy these from the transmitter's register setup / library config. Change while stopped.");
    egui::Grid::new("sx127x").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.label("Bit rate");
        ui.add(egui::DragValue::new(&mut s.bitrate).range(100.0..=300_000.0).suffix(" bps").speed(100.0))
            .on_hover_text("RegBitrate. Power-on default 4800");
        ui.end_row();
        ui.label("Deviation");
        ui.add(egui::DragValue::new(&mut s.deviation).range(100.0..=200_000.0).suffix(" Hz").speed(100.0))
            .on_hover_text("RegFdev. Power-on default 5000 Hz");
        ui.end_row();
        ui.label("Freq. tolerance");
        ui.add(egui::DragValue::new(&mut s.freq_tolerance).range(0.0..=100_000.0).suffix(" Hz").speed(100.0))
            .on_hover_text("Expected carrier error (crystals). Widens the channel filter; ~20 ppm ≈ 9 kHz at 433 MHz");
        ui.end_row();
        ui.label("Sync word");
        let ok = s.sync_bytes().is_ok();
        ui.add(egui::TextEdit::singleline(&mut s.sync_word).desired_width(140.0).text_color_opt((!ok).then_some(Color32::LIGHT_RED)))
            .on_hover_text("Hex, 1-8 bytes (RegSyncValue1..). Power-on default 01010101");
        ui.end_row();
        ui.label("Sync errors");
        ui.add(egui::DragValue::new(&mut s.sync_errors).range(0..=8)).on_hover_text("Bit errors tolerated in the sync word");
        ui.end_row();
        ui.label("Length");
        let mut fixed = matches!(s.length, config::Sx127xLength::Fixed(_));
        ui.horizontal(|ui| {
            if ui.checkbox(&mut fixed, "fixed").on_hover_text("Off = variable length (length byte after the sync word)").changed() {
                s.length = if fixed { config::Sx127xLength::Fixed(16) } else { config::Sx127xLength::Variable("variable".into()) };
            }
            if let config::Sx127xLength::Fixed(n) = &mut s.length {
                ui.add(egui::DragValue::new(n).range(1..=2047).suffix(" B"));
            }
        });
        ui.end_row();
        ui.label("Address byte");
        ui.checkbox(&mut s.address, "").on_hover_text("Node address byte after the length byte (kept in the output)");
        ui.end_row();
        ui.label("CRC");
        egui::ComboBox::from_id_salt("sxcrc").selected_text(s.crc.clone()).show_ui(ui, |ui| {
            for c in ["ccitt", "ibm", "none"] {
                ui.selectable_value(&mut s.crc, c.to_string(), c);
            }
        });
        ui.end_row();
        ui.label("Whitening");
        ui.checkbox(&mut s.whitening, "").on_hover_text("PN9 data whitening (DcFree = 10)");
        ui.end_row();
        ui.label("Invert");
        ui.checkbox(&mut s.invert, "").on_hover_text("Swap mark/space if nothing decodes");
        ui.end_row();
        ui.label("Preamble check");
        ui.add(egui::DragValue::new(&mut s.preamble_detect).range(0..=64).suffix(" bits"))
            .on_hover_text("Alternating preamble bits required before the sync word (like RegPreambleDetect); filters false syncs on short sync words. 0 = off");
        ui.end_row();
    });
}

fn lora_editor(ui: &mut egui::Ui, l: &mut config::LoraConfig) {
    ui.label(RichText::new("LoRa settings").weak())
        .on_hover_text("Match the transmitter (RegModemConfig1/2/3, RegSyncWord, RegPreamble). Change while stopped.");
    egui::Grid::new("lora").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.label("Spreading factor");
        egui::ComboBox::from_id_salt("lorasf").selected_text(format!("SF{}", l.sf)).show_ui(ui, |ui| {
            for sf in 6..=12u8 {
                ui.selectable_value(&mut l.sf, sf, format!("SF{sf}"));
            }
        });
        ui.end_row();
        ui.label("Bandwidth");
        egui::ComboBox::from_id_salt("lorabw")
            .selected_text(format!("{} kHz", l.bandwidth / 1000.0))
            .show_ui(ui, |ui| {
                for bw in config::LoraConfig::BANDWIDTHS {
                    ui.selectable_value(&mut l.bandwidth, bw, format!("{} kHz", bw / 1000.0));
                }
            });
        ui.end_row();
        ui.label("Coding rate");
        egui::ComboBox::from_id_salt("loracr").selected_text(format!("4/{}", l.coding_rate)).show_ui(ui, |ui| {
            for cr in 5..=8u8 {
                ui.selectable_value(&mut l.coding_rate, cr, format!("4/{cr}"));
            }
        })
        .response
        .on_hover_text("Used for transmit; the receiver reads it from the header (explicit header)");
        ui.end_row();
        ui.label("Sync word");
        let ok = l.sync_byte().is_ok();
        ui.add(egui::TextEdit::singleline(&mut l.sync_word).desired_width(40.0).text_color_opt((!ok).then_some(Color32::LIGHT_RED)))
            .on_hover_text("One hex byte: 12 = private networks (default), 34 = LoRaWAN");
        ui.end_row();
        ui.label("Preamble");
        ui.add(egui::DragValue::new(&mut l.preamble).range(5..=1000).suffix(" sym"))
            .on_hover_text("Transmit preamble length. The receiver accepts any length from 5");
        ui.end_row();
        ui.label("Implicit header");
        ui.horizontal(|ui| {
            ui.checkbox(&mut l.implicit_header, "").on_hover_text("No header on air: length, coding rate and CRC must match the transmitter. Required for SF6");
            if l.implicit_header {
                ui.add(egui::DragValue::new(&mut l.length).range(1..=255).suffix(" B"));
            }
        });
        ui.end_row();
        ui.label("CRC");
        ui.checkbox(&mut l.crc, "").on_hover_text("Payload CRC (transmit; receive with the implicit header)");
        ui.end_row();
        ui.label("Low data rate opt.");
        egui::ComboBox::from_id_salt("loraldro").selected_text(l.ldro.clone()).show_ui(ui, |ui| {
            for v in ["auto", "on", "off"] {
                ui.selectable_value(&mut l.ldro, v.to_string(), v);
            }
        })
        .response
        .on_hover_text("auto = on when a symbol lasts more than 16 ms (SF11/12 at 125 kHz), like the chip");
        ui.end_row();
        ui.label("Invert IQ");
        ui.checkbox(&mut l.invert_iq, "").on_hover_text("LoRaWAN downlink convention");
        ui.end_row();
    });
    if l.sf == 6 && !l.implicit_header {
        ui.colored_label(Color32::LIGHT_RED, "SF6 needs the implicit header");
    }
}

/// Widget for one parameter; returns a new value when changed.
fn param_widget(ui: &mut egui::Ui, d: &ParamDesc, v: &ParamValue) -> Option<ParamValue> {
    let resp_val = match &d.kind {
        ParamKind::Bool => {
            let mut b = v.as_bool().unwrap_or(false);
            ui.checkbox(&mut b, "")
                .on_hover_text(d.tooltip)
                .changed()
                .then_some(ParamValue::Bool(b))
        }
        ParamKind::Int { min, max } => {
            let mut x = v.as_i64().unwrap_or(*min);
            ui.add(egui::Slider::new(&mut x, *min..=*max).suffix(d.unit))
                .on_hover_text(d.tooltip)
                .changed()
                .then_some(ParamValue::Int(x))
        }
        ParamKind::Float { min, max, values } => match values {
            Some(vals) if !vals.is_empty() => {
                // Slider over the index of allowed values.
                let cur = v.as_f64().unwrap_or(vals[0]);
                let mut idx = vals
                    .iter()
                    .position(|x| (x - cur).abs() < 1e-6)
                    .unwrap_or(0);
                let resp = ui
                    .add(
                        egui::Slider::new(&mut idx, 0..=vals.len() - 1)
                            .custom_formatter(|n, _| {
                                format!("{:.1} {}", vals[(n as usize).min(vals.len() - 1)], d.unit)
                            })
                            .custom_parser(|s| {
                                let f: f64 =
                                    s.trim().trim_end_matches(d.unit).trim().parse().ok()?;
                                vals.iter()
                                    .enumerate()
                                    .min_by(|a, b| (a.1 - f).abs().total_cmp(&(b.1 - f).abs()))
                                    .map(|(i, _)| i as f64)
                            }),
                    )
                    .on_hover_text(d.tooltip);
                resp.changed().then(|| ParamValue::Float(vals[idx]))
            }
            _ => {
                let mut x = v.as_f64().unwrap_or(*min);
                ui.add(egui::Slider::new(&mut x, *min..=*max).suffix(d.unit))
                    .on_hover_text(d.tooltip)
                    .changed()
                    .then_some(ParamValue::Float(x))
            }
        },
        ParamKind::Choice(opts) => {
            let cur = v.to_string();
            let mut out = None;
            egui::ComboBox::from_id_salt(d.id)
                .selected_text(&cur)
                .show_ui(ui, |ui| {
                    for o in opts {
                        if ui.selectable_label(&cur == o, o).clicked() && &cur != o {
                            out = Some(ParamValue::Text(o.clone()));
                        }
                    }
                });
            out
        }
    };
    resp_val
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_freq() {
        assert_eq!(parse_user_freq("144.39"), Some(144_390_000.0));
        assert_eq!(parse_user_freq("144.39M"), Some(144_390_000.0));
        assert_eq!(parse_user_freq("437500k"), Some(437_500_000.0));
        assert_eq!(parse_user_freq("2400000000"), Some(2.4e9));
        assert_eq!(parse_user_freq("x"), None);
    }

    #[test]
    fn channels_get_stable_unique_names() {
        let mut cfg = DeviceConfig::new(DeviceKind::SpyServer);
        let mut named = ChannelConfig::new(Mode::Afsk1200);
        named.name = Some("ch1".into());
        cfg.channels = vec![
            ChannelConfig::new(Mode::Afsk1200),
            ChannelConfig::new(Mode::Afsk1200),
            named,
        ];
        let mut t = Tab::new(cfg);
        let names: Vec<_> = t
            .cfg
            .channels
            .iter()
            .map(|c| c.name.clone().unwrap())
            .collect();
        // ch1 is taken by the named channel, so the unnamed second one gets ch2.
        assert_eq!(names, ["ch0", "ch2", "ch1"]);
        assert_eq!(
            free_channel_name(&t.cfg.channels, t.cfg.channels.len()),
            "ch3"
        );

        assert!(t.rename_channel(0, "  APRS 144.39 ").is_ok());
        assert_eq!(t.cfg.channels[0].name.as_deref(), Some("APRS 144.39"));
        assert!(t.rename_channel(1, "APRS 144.39").is_err()); // duplicate
        assert!(t.rename_channel(1, "   ").is_err()); // empty
        assert_eq!(t.cfg.channels[1].name.as_deref(), Some("ch2"));
    }
}
