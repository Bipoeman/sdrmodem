//! Application shell: Chrome-style device tabs, SDR++-style sidebar, spectrum/waterfall,
//! packet log, status bar.

use std::path::PathBuf;

/// A file dialog in progress: what it is for, and where its answer arrives.
enum FileDialog {
    SaveProfileAs,
    OpenProfile,
}
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use config::{DeviceConfig, DeviceKind, Profile};
use device::DeviceListing;
use eframe::egui::{self, Color32, RichText};
use engine::{EngineCmd, EngineEvent};

use crate::audio::AudioOut;
use crate::packets::{Packet, PacketLog};
use crate::tab::{kind_label, kind_str, Tab, KINDS};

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
    // TX pane (split view).
    /// TX pane open beside the RX view (like a split editor).
    tx_pane: bool,
    tab_rects: Vec<egui::Rect>,
    /// Open file dialog, answered on a helper thread (never blocks the window's event loop).
    dialog: Option<(FileDialog, Receiver<Option<PathBuf>>)>,
    updater: crate::updater::Updater,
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
            dialog: None,
            fft_size: 4096,
            averaging: 0.6,
            audio: None,
            volume: 0.5,
            tx_pane: false,
            tab_rects: Vec::new(),
            updater: crate::updater::Updater::new(&cc.egui_ctx),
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
        match config::resolve_profile(&self.profile_name) {
            Ok(path) => self.save_profile_to(&path),
            Err(e) => self.notify(format!("Save failed: {e:#}"), true),
        }
    }

    fn save_profile_to(&mut self, path: &std::path::Path) {
        let result = (|| -> anyhow::Result<()> {
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)?;
            }
            let mut p = self.current_profile();
            p.finalize()?;
            std::fs::write(path, format!("# Saved by sdrmodem\n{}", p.to_toml()))?;
            Ok(())
        })();
        match result {
            Ok(()) => self.notify(format!("Saved {}", path.display()), false),
            Err(e) => self.notify(format!("Save failed: {e:#}"), true),
        }
    }

    /// Run a file dialog without blocking the window: the dialog is created here (main
    /// thread, as macOS requires) and awaited on a helper thread. A blocking dialog would run
    /// a nested event loop inside the window callback, which aborts the app on macOS.
    fn spawn_dialog(
        &mut self,
        kind: FileDialog,
        fut: impl std::future::Future<Output = Option<rfd::FileHandle>> + Send + 'static,
    ) {
        if self.dialog.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = pollster::block_on(fut).map(|h| h.path().to_path_buf());
            let _ = tx.send(r);
        });
        self.dialog = Some((kind, rx));
    }

    /// Save the profile to a file of the user's choice (to copy it to another machine).
    fn save_profile_as(&mut self) {
        let name = if self.profile_name.trim().is_empty() {
            "sdrmodem".to_string()
        } else {
            self.profile_name.trim().to_string()
        };
        let fut = rfd::AsyncFileDialog::new()
            .set_title("Save profile as")
            .add_filter("sdrmodem profile", &["toml"])
            .set_file_name(format!("{name}.toml"))
            .save_file();
        self.spawn_dialog(FileDialog::SaveProfileAs, fut);
    }

    fn open_profile_file(&mut self) {
        let mut dlg = rfd::AsyncFileDialog::new()
            .set_title("Open profile")
            .add_filter("sdrmodem profile", &["toml"]);
        if let Ok(dir) = config::config_dir() {
            dlg = dlg.set_directory(dir.join("profiles"));
        }
        let fut = dlg.pick_file();
        self.spawn_dialog(FileDialog::OpenProfile, fut);
    }

    /// Act on a finished file dialog.
    fn poll_dialog(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.dialog else { return };
        let answer = match rx.try_recv() {
            Ok(a) => a,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        let (kind, _) = self.dialog.take().unwrap();
        let Some(mut path) = answer else { return };
        match kind {
            FileDialog::SaveProfileAs => {
                if path.extension().is_none() {
                    path.set_extension("toml");
                }
                self.save_profile_to(&path);
            }
            FileDialog::OpenProfile => self.open_profile_path(&path),
        }
    }

    /// Open a profile file from anywhere (e.g. one copied from another machine).
    fn open_profile_path(&mut self, path: &std::path::Path) {
        match Profile::load(path) {
            Ok(p) => {
                if let Some(stem) = path.file_stem() {
                    self.profile_name = stem.to_string_lossy().to_string();
                }
                self.load_profile(p, true);
                self.notify(format!("Opened {}", path.display()), false);
            }
            Err(e) => self.notify(format!("Cannot open {}: {e:#}", path.display()), true),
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
            // Closes only on a click outside (or a menu action), so the Name field can be edited.
            egui::containers::menu::MenuButton::new("Profile")
                .config(
                    egui::containers::menu::MenuConfig::new()
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
                )
                .ui(ui, |ui| self.profile_menu(ui));
            ui.menu_button("Help", |ui| self.updater.menu(ui));
            self.updater.top_bar(ui);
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
                self.tx_pane_toggle(ui);
                self.tx_indicator(ui);
            });
        });
    }

    /// Opens / closes the TX pane beside the RX view.
    fn tx_pane_toggle(&mut self, ui: &mut egui::Ui) {
        let tab = self.tabs.get(self.active);
        let can_tx = tab.is_some_and(|t| {
            t.status.can_tx
                || matches!(t.cfg.kind, DeviceKind::Pluto | DeviceKind::Soapy)
                || t.cfg.tx_file.is_some()
        });
        let r = ui.selectable_label(self.tx_pane, "TX pane").on_hover_text(if self.tx_pane {
            "Close the transmit pane"
        } else if can_tx {
            "Open the transmit pane beside the spectrum (drag its edge to resize)"
        } else {
            "Open the transmit pane. This device cannot transmit (needs a Pluto, or TX to file for testing)"
        });
        if r.clicked() {
            self.tx_pane = !self.tx_pane;
        }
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
        ui.horizontal(|ui| {
            if ui
                .button("Save")
                .on_hover_text("Save under the name above in sdrmodem's profile folder")
                .clicked()
            {
                self.save_profile();
                ui.close();
            }
            if ui
                .button("Save as…")
                .on_hover_text("Save to a file of your choice, e.g. to copy to another computer")
                .clicked()
            {
                ui.close();
                self.save_profile_as();
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Open").weak());
            if ui
                .small_button("From file…")
                .on_hover_text(
                    "Open a profile file from anywhere (e.g. copied from another computer)",
                )
                .clicked()
            {
                ui.close();
                self.open_profile_file();
            }
        });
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
        self.poll_dialog(&ctx);
        self.updater.poll();
        self.updater.window(&ctx);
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
                        tab.rename_window(ui.ctx());
                    } else {
                        ui.label("No tabs. Use + to open an SDR or a file.");
                    }
                    self.display_settings(ui);
                    self.audio_settings(ui);
                });
            });

        if self.tx_pane {
            let width = ui.available_width();
            egui::Panel::right("tx_pane")
                .resizable(true)
                .default_size((width * 0.4).max(360.0))
                .min_size(300.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("✕")
                                .on_hover_text("Close the TX pane")
                                .clicked()
                            {
                                self.tx_pane = false;
                            }
                        });
                    });
                    match self.tabs.get_mut(self.active) {
                        Some(tab) => tab.tx_view(ui),
                        None => {
                            ui.label("No tabs.");
                        }
                    }
                });
        }

        egui::CentralPanel::default().show(ui, |ui| {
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
