//! Application shell: Chrome-style device tabs, SDR++-style sidebar, spectrum/waterfall,
//! packet log, status bar.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use config::{DeviceConfig, DeviceKind, Profile};
use device::DeviceListing;
use eframe::egui::{self, Color32, RichText};
use engine::{EngineCmd, EngineEvent};

use crate::audio::AudioOut;
use crate::packets::{Packet, PacketLog};
use crate::tab::{kind_label, kind_str, Tab, KINDS};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Rx,
    Tx,
}

pub struct SdrApp {
    tabs: Vec<Tab>,
    active: usize,
    events_tx: Sender<EngineEvent>,
    events_rx: Receiver<EngineEvent>,
    packets: PacketLog,
    devices: Vec<DeviceListing>,
    device_notes: Vec<String>,
    profile_name: String,
    toast: Option<(String, Instant, bool)>,
    // Display settings.
    fft_size: usize,
    averaging: f32,
    // Audio.
    audio: Option<(AudioOut, usize, usize)>,
    volume: f32,
    // RX/TX selector.
    direction: Direction,
    tab_rects: Vec<egui::Rect>,
}

pub struct InitialProfile {
    pub name: String,
    pub profile: Profile,
}

impl SdrApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<InitialProfile>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let (events_tx, events_rx) = mpsc::channel();
        let (devices, device_notes) = device::list_devices();
        let mut app = Self {
            tabs: Vec::new(),
            active: 0,
            events_tx,
            events_rx,
            packets: PacketLog::default(),
            devices,
            device_notes,
            profile_name: "default".into(),
            toast: None,
            fft_size: 4096,
            averaging: 0.6,
            audio: None,
            volume: 0.5,
            direction: Direction::Rx,
            tab_rects: Vec::new(),
        };
        match initial {
            Some(p) => {
                app.profile_name = p.name;
                app.load_profile(p.profile, true);
            }
            None => {
                // Open a tab for the first attached SDR, or an RTL-SDR placeholder.
                let kind = app
                    .devices
                    .first()
                    .and_then(|d| KINDS.into_iter().find(|&k| kind_str(k) == d.kind))
                    .unwrap_or(DeviceKind::Rtlsdr);
                let mut cfg = DeviceConfig::new(kind);
                cfg.serial = app.devices.first().map(|d| d.serial.clone());
                app.tabs.push(Tab::new(cfg));
            }
        }
        app
    }

    fn spectrum_cfg(&self) -> (usize, f64, f32) {
        (self.fft_size, 25.0, self.averaging)
    }

    fn load_profile(&mut self, profile: Profile, autostart: bool) {
        self.stop_audio();
        for t in &mut self.tabs {
            t.stop();
        }
        self.tabs = profile.devices.into_iter().map(Tab::new).collect();
        self.active = 0;
        if autostart {
            let sc = self.spectrum_cfg();
            for t in &mut self.tabs {
                t.start(&self.events_tx, sc);
            }
        }
    }

    fn current_profile(&self) -> Profile {
        Profile {
            devices: self.tabs.iter().map(|t| t.cfg.clone()).collect(),
        }
    }

    fn save_profile(&mut self) {
        let result = (|| -> anyhow::Result<PathBuf> {
            let path = config::resolve_profile(&self.profile_name)?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut p = self.current_profile();
            p.finalize()?;
            std::fs::write(&path, format!("# Saved by sdrmodem\n{}", p.to_toml()))?;
            Ok(path)
        })();
        match result {
            Ok(path) => self.notify(format!("Saved {}", path.display()), false),
            Err(e) => self.notify(format!("Save failed: {e:#}"), true),
        }
    }

    fn notify(&mut self, msg: String, error: bool) {
        if error {
            tracing::warn!("{msg}");
        } else {
            tracing::info!("{msg}");
        }
        self.toast = Some((msg, Instant::now(), error));
    }

    fn stop_audio(&mut self) {
        if let Some((_, t, _)) = self.audio.take() {
            if let Some(tab) = self.tabs.get(t) {
                tab.send(EngineCmd::SetAudioTap(None));
            }
        }
    }

    fn start_audio(&mut self) {
        self.stop_audio();
        let t = self.active;
        let Some(tab) = self.tabs.get(t) else { return };
        let Some(ch) = tab.selected else { return };
        let Some(st) = tab.status.channels.get(ch) else {
            self.notify("Start the device first".into(), true);
            return;
        };
        match AudioOut::start(st.audio_rate, self.volume) {
            Ok((out, prod)) => {
                tab.send(EngineCmd::SetAudioTap(Some((ch, prod))));
                self.audio = Some((out, t, ch));
            }
            Err(e) => self.notify(format!("Audio: {e:#}"), true),
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                EngineEvent::Frame {
                    device,
                    channel,
                    freq,
                    time,
                    data,
                    tnc2,
                } => {
                    self.packets.push(Packet {
                        time,
                        device,
                        channel,
                        freq,
                        data,
                        tnc2,
                    });
                }
                EngineEvent::Error { device, message } => {
                    self.notify(format!("{device}: {message}"), true)
                }
                EngineEvent::Info { device, message } => {
                    self.notify(format!("{device}: {message}"), false)
                }
                EngineEvent::SourceFinished { device } => {
                    self.notify(format!("{device}: source finished"), false)
                }
            }
        }
    }

    // ── Top bar: menu + tabs + RX/TX ───────────────────────────────────
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("sdrmodem")
                    .strong()
                    .color(Color32::from_rgb(120, 200, 255)),
            );
            ui.menu_button("Profile", |ui| self.profile_menu(ui));
            ui.separator();

            // Tabs.
            let mut close: Option<usize> = None;
            let mut swap: Option<(usize, usize)> = None;
            let mut rects = Vec::with_capacity(self.tabs.len());
            for i in 0..self.tabs.len() {
                let active = i == self.active;
                let running = self.tabs[i].running();
                let fill = if active {
                    Color32::from_gray(55)
                } else {
                    Color32::from_gray(32)
                };
                let frame = egui::Frame::new()
                    .fill(fill)
                    .corner_radius(egui::CornerRadius {
                        nw: 6,
                        ne: 6,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(8, 3));
                let inner = frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let col = if running {
                            Color32::from_rgb(80, 200, 100)
                        } else {
                            Color32::from_gray(80)
                        };
                        crate::tab::dot(ui, col).on_hover_text(if running {
                            "running"
                        } else {
                            "stopped"
                        });
                        let title = ui.add(
                            egui::Label::new(RichText::new(self.tabs[i].title()).color(
                                if active {
                                    Color32::WHITE
                                } else {
                                    Color32::LIGHT_GRAY
                                },
                            ))
                            .sense(egui::Sense::click_and_drag()),
                        );
                        let x = ui.add(
                            egui::Label::new(RichText::new("×").color(Color32::GRAY))
                                .sense(egui::Sense::click()),
                        );
                        if x.on_hover_text("Close tab (stops the device)").clicked() {
                            close = Some(i);
                        }
                        title
                    })
                    .inner
                });
                let title = inner.inner;
                rects.push(inner.response.rect);
                if title.clicked() {
                    self.active = i;
                }
                if title.dragged() {
                    if let Some(p) = ui.ctx().pointer_interact_pos() {
                        if let Some(j) = self.tab_rects.iter().position(|r| r.contains(p)) {
                            if j != i {
                                swap = Some((i, j));
                            }
                        }
                    }
                }
            }
            self.tab_rects = rects;
            ui.menu_button(RichText::new("+").strong(), |ui| {
                ui.label(RichText::new("New tab").weak());
                for k in KINDS {
                    if ui.button(kind_label(k)).clicked() {
                        let mut cfg = DeviceConfig::new(k);
                        let kind_str = kind_str(k);
                        // Pick an attached device not used by another tab.
                        if k != DeviceKind::File {
                            let used: Vec<Option<String>> =
                                self.tabs.iter().map(|t| t.cfg.serial.clone()).collect();
                            cfg.serial = self
                                .devices
                                .iter()
                                .find(|d| {
                                    d.kind == kind_str && !used.contains(&Some(d.serial.clone()))
                                })
                                .map(|d| d.serial.clone());
                        }
                        self.tabs.push(Tab::new(cfg));
                        self.active = self.tabs.len() - 1;
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Open another SDR or file in a new tab");

            if let Some((a, b)) = swap {
                self.tabs.swap(a, b);
                if self.active == a {
                    self.active = b;
                } else if self.active == b {
                    self.active = a;
                }
                if let Some((_, t, _)) = &mut self.audio {
                    if *t == a {
                        *t = b;
                    } else if *t == b {
                        *t = a;
                    }
                }
            }
            if let Some(i) = close {
                if self.audio.as_ref().is_some_and(|(_, t, _)| *t == i) {
                    self.stop_audio();
                }
                self.tabs[i].stop();
                self.tabs.remove(i);
                if let Some((_, t, _)) = &mut self.audio {
                    if *t > i {
                        *t -= 1;
                    }
                }
                self.active = self.active.min(self.tabs.len().saturating_sub(1));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.rxtx_selector(ui);
                self.tx_indicator(ui);
            });
        });
    }

    /// RX/TX view selector (arming is on the TX indicator / in the TX view: a click on a menu
    /// item closes the menu, so a double-click there can never arrive).
    fn rxtx_selector(&mut self, ui: &mut egui::Ui) {
        let label = match self.direction {
            Direction::Rx => "RX v",
            Direction::Tx => "TX v",
        };
        let tab = self.tabs.get(self.active);
        let can_tx = tab.is_some_and(|t| t.running() && t.status.can_tx);
        let armed = tab.is_some_and(|t| t.status.tx_armed);
        ui.menu_button(label, |ui| {
            let rx = ui
                .selectable_label(self.direction == Direction::Rx, "RX  receive")
                .on_hover_text("Receive view: spectrum, waterfall, channels");
            if rx.clicked() {
                self.direction = Direction::Rx;
            }
            let state = if !can_tx {
                "(no TX device)"
            } else if armed {
                "(ARMED)"
            } else {
                "(disarmed)"
            };
            let text = RichText::new(format!("TX  transmit {state}")).color(if armed {
                Color32::from_rgb(255, 90, 80)
            } else {
                ui.visuals().text_color()
            });
            let tx = ui.add(egui::Button::selectable(self.direction == Direction::Tx, text));
            let tip = if can_tx {
                "Show the TX view. Arm transmit by double-clicking the TX indicator next to this menu"
            } else {
                "Show the TX view. This device cannot transmit (needs a Pluto, or tx_file for testing)."
            };
            if tx.on_hover_text(tip).clicked() {
                self.direction = Direction::Tx;
            }
        })
        .response
        .on_hover_text("Select receive or transmit view");
    }

    /// Always-visible TX state of the active tab.
    /// Double-click toggles arming (a deliberate action; a single click does nothing).
    fn tx_indicator(&mut self, ui: &mut egui::Ui) {
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        if !t.running() || !t.status.can_tx {
            return;
        }
        let (text, fill) = if t.status.transmitting {
            ("ON AIR", Color32::from_rgb(220, 40, 30))
        } else if t.status.tx_armed {
            ("TX ARMED", Color32::from_rgb(170, 110, 20))
        } else {
            ("TX off", Color32::from_gray(60))
        };
        let armed = t.status.tx_armed;
        let r = egui::Frame::new()
            .fill(fill)
            .corner_radius(4)
            .inner_margin(egui::Margin::symmetric(8, 2))
            .show(ui, |ui| {
                ui.label(RichText::new(text).strong().color(Color32::WHITE))
            })
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if armed {
                "Transmit is ARMED for this tab. Double-click to disarm."
            } else {
                "Transmit is off for this tab. Double-click to arm."
            });
        if r.double_clicked() {
            if let Some(t) = self.tabs.get_mut(self.active) {
                t.send(EngineCmd::SetTxArmed(!armed));
            }
        }
    }

    fn profile_menu(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Name");
            ui.add(egui::TextEdit::singleline(&mut self.profile_name).desired_width(140.0))
                .on_hover_text("Saved as <config dir>/profiles/<name>.toml; run headless with: sdrmodem --headless -c <name>");
        });
        if ui.button("Save").clicked() {
            self.save_profile();
            ui.close();
        }
        ui.separator();
        ui.label(RichText::new("Open").weak());
        let dir = config::config_dir().map(|d| d.join("profiles"));
        let mut names: Vec<String> = dir
            .ok()
            .and_then(|d| std::fs::read_dir(d).ok())
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| {
                        let p = e.path();
                        if p.extension()? != "toml" {
                            return None;
                        }
                        Some(p.file_stem()?.to_string_lossy().to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            ui.label(RichText::new("no saved profiles").weak());
        }
        for n in names {
            if ui.button(&n).clicked() {
                match config::resolve_profile(&n)
                    .map_err(anyhow::Error::from)
                    .and_then(|p| Ok(Profile::load(&p)?))
                {
                    Ok(p) => {
                        self.profile_name = n.clone();
                        self.load_profile(p, true);
                        self.notify(format!("Opened profile '{n}'"), false);
                    }
                    Err(e) => self.notify(format!("Cannot open '{n}': {e:#}"), true),
                }
                ui.close();
            }
        }
        ui.separator();
        if ui.button("Rescan SDRs").clicked() {
            let (d, notes) = device::list_devices();
            self.devices = d;
            self.device_notes = notes;
            ui.close();
        }
    }

    fn display_settings(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(RichText::new("Display").strong())
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("disp")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("FFT size");
                        let before = (self.fft_size, self.averaging);
                        egui::ComboBox::from_id_salt("fft")
                            .selected_text(self.fft_size.to_string())
                            .show_ui(ui, |ui| {
                                for n in [1024, 2048, 4096, 8192, 16384] {
                                    ui.selectable_value(&mut self.fft_size, n, n.to_string());
                                }
                            });
                        ui.end_row();
                        ui.label("Averaging");
                        ui.add(egui::Slider::new(&mut self.averaging, 0.0..=0.95));
                        ui.end_row();
                        if before != (self.fft_size, self.averaging) {
                            let (size, fps, avg) = self.spectrum_cfg();
                            for t in &self.tabs {
                                t.send(EngineCmd::SetSpectrum {
                                    fft_size: size,
                                    fps,
                                    averaging: avg,
                                });
                            }
                        }
                        if let Some(tab) = self.tabs.get_mut(self.active) {
                            ui.label("Auto range");
                            ui.checkbox(&mut tab.spectrum.auto_range, "");
                            ui.end_row();
                            ui.label("Floor (dB)");
                            ui.add_enabled(
                                !tab.spectrum.auto_range,
                                egui::Slider::new(&mut tab.spectrum.min_db, -160.0..=0.0),
                            );
                            ui.end_row();
                            ui.label("Top (dB)");
                            ui.add_enabled(
                                !tab.spectrum.auto_range,
                                egui::Slider::new(&mut tab.spectrum.max_db, -120.0..=20.0),
                            );
                            ui.end_row();
                        }
                    });
            });
    }

    fn audio_settings(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(RichText::new("Audio").strong())
            .default_open(false)
            .show(ui, |ui| {
                let listening_here = self.audio.as_ref().map(|(_, t, c)| (*t, *c));
                let sel = self
                    .tabs
                    .get(self.active)
                    .and_then(|t| t.selected)
                    .map(|c| (self.active, c));
                let mut on = listening_here.is_some() && listening_here == sel;
                if ui
                    .checkbox(&mut on, "Listen to selected channel")
                    .on_hover_text("Play the demodulated audio of the selected channel")
                    .changed()
                {
                    if on {
                        self.start_audio();
                    } else {
                        self.stop_audio();
                    }
                }
                if ui
                    .add(egui::Slider::new(&mut self.volume, 0.0..=1.0).text("Volume"))
                    .changed()
                    && self.audio.is_some()
                {
                    self.start_audio(); // volume is fixed per stream; restart is instant
                }
            });
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(tab) = self.tabs.get(self.active) {
                let st = &tab.status;
                if tab.running() {
                    ui.label(format!(
                        "{} · {:.3} MSPS",
                        kind_label(tab.cfg.kind),
                        st.sample_rate / 1e6
                    ));
                    if st.iq {
                        ui.label(format!("centre {:.4} MHz", st.center / 1e6));
                    }
                    if let Some(p) = st.progress {
                        ui.label(format!("{:.0}% · {:.0} s", p * 100.0, st.seconds));
                    }
                    let dropped_col = if st.dropped > 0 {
                        Color32::from_rgb(230, 170, 60)
                    } else {
                        Color32::GRAY
                    };
                    ui.colored_label(dropped_col, format!("dropped {}", st.dropped));
                    let ports: Vec<String> = st
                        .channels
                        .iter()
                        .map(|c| format!(":{}({})", c.kiss.port(), c.clients))
                        .collect();
                    ui.label(format!("KISS {}", ports.join(" ")))
                        .on_hover_text("KISS TCP port (connected clients) per channel");
                } else {
                    ui.label(RichText::new("stopped").weak());
                }
            }
            if !self.device_notes.is_empty() {
                ui.separator();
                ui.colored_label(Color32::from_rgb(230, 170, 60), "driver note")
                    .on_hover_text(self.device_notes.join("\n"));
            }
            if let Some((msg, t, err)) = &self.toast {
                if t.elapsed() < Duration::from_secs(8) {
                    ui.separator();
                    ui.colored_label(
                        if *err {
                            Color32::LIGHT_RED
                        } else {
                            Color32::LIGHT_GREEN
                        },
                        msg,
                    );
                }
            }
        });
    }
}

impl eframe::App for SdrApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        let active = self.active;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            t.poll(&ctx, i == active);
        }
        // Audio stream follows its tab; drop it when that tab stops.
        if let Some((_, t, _)) = &self.audio {
            if !self.tabs.get(*t).is_some_and(|t| t.running()) {
                self.audio = None;
            }
        }

        egui::Panel::top("tabs").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));

        let names: Vec<String> = self
            .tabs
            .iter()
            .flat_map(|t| t.cfg.channels.iter().filter_map(|c| c.name.clone()))
            .collect();
        egui::Panel::bottom("packets")
            .resizable(true)
            .default_size(220.0)
            .min_size(80.0)
            .show(ui, |ui| {
                self.packets.show(ui, &names);
            });

        let sc = self.spectrum_cfg();
        egui::Panel::left("sidebar")
            .resizable(true)
            .default_size(300.0)
            .min_size(240.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.sidebar(ui, &self.devices, &self.events_tx, sc);
                    } else {
                        ui.label("No tabs. Use + to open an SDR or a file.");
                    }
                    self.display_settings(ui);
                    self.audio_settings(ui);
                });
            });

        egui::CentralPanel::default().show(ui, |ui| {
            if self.direction == Direction::Tx {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.tx_view(ui);
                }
                return;
            }
            if let Some(tab) = self.tabs.get_mut(self.active) {
                let iq = tab.status.iq;
                let channels = tab.status.channels.clone();
                if let Some(a) = tab.spectrum.show(ui, &channels, tab.selected, iq) {
                    tab.apply_spectrum_action(a);
                }
            }
        });

        if self.tabs.iter().any(|t| t.running()) {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn on_exit(&mut self) {
        self.stop_audio();
        for t in &mut self.tabs {
            t.stop();
        }
    }
}
