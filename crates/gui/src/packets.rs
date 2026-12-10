//! Packet log panel: decoded frames from all tabs, TNC2 or hex, filter by channel, optional
//! log file.

use std::collections::VecDeque;
use std::io::Write;
use std::time::SystemTime;

use eframe::egui::{self, Color32, RichText};

const MAX_ROWS: usize = 5000;

pub struct Packet {
    pub time: SystemTime,
    pub device: String,
    pub channel: String,
    pub freq: f64,
    pub data: Vec<u8>,
    pub tnc2: Option<String>,
}

pub struct PacketLog {
    rows: VecDeque<Packet>,
    pub total: u64,
    show_hex: bool,
    filter: Option<String>,
    log_enabled: bool,
    log_path: String,
    log_file: Option<std::fs::File>,
    log_error: Option<String>,
}

impl Default for PacketLog {
    fn default() -> Self {
        Self {
            rows: VecDeque::new(),
            total: 0,
            show_hex: false,
            filter: None,
            log_enabled: false,
            log_path: "sdrmodem-packets.log".into(),
            log_file: None,
            log_error: None,
        }
    }
}

fn hhmmss(t: SystemTime) -> String {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let d = secs % 86_400;
    format!("{:02}:{:02}:{:02}Z", d / 3600, (d / 60) % 60, d % 60)
}

fn hex(data: &[u8]) -> String {
    data.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

impl PacketLog {
    pub fn push(&mut self, p: Packet) {
        self.total += 1;
        if self.log_enabled {
            if self.log_file.is_none() {
                match std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.log_path)
                {
                    Ok(f) => {
                        self.log_file = Some(f);
                        self.log_error = None;
                    }
                    Err(e) => {
                        self.log_error = Some(e.to_string());
                        self.log_enabled = false;
                    }
                }
            }
            if let Some(f) = &mut self.log_file {
                let text = p.tnc2.clone().unwrap_or_else(|| hex(&p.data));
                let _ = writeln!(f, "{} [{}] {}", hhmmss(p.time), p.channel, text);
            }
        }
        self.rows.push_back(p);
        while self.rows.len() > MAX_ROWS {
            self.rows.pop_front();
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, channel_names: &[String]) {
        ui.horizontal(|ui| {
            ui.strong("Packets");
            ui.label(RichText::new(format!("{} total", self.total)).weak());
            ui.separator();
            egui::ComboBox::from_id_salt("pkt-filter")
                .selected_text(self.filter.clone().unwrap_or_else(|| "All channels".into()))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.filter, None, "All channels");
                    for n in channel_names {
                        ui.selectable_value(&mut self.filter, Some(n.clone()), n);
                    }
                });
            ui.checkbox(&mut self.show_hex, "Hex")
                .on_hover_text("Show raw frame bytes instead of TNC2 text");
            if ui.button("Clear").clicked() {
                self.rows.clear();
            }
            ui.separator();
            let was = self.log_enabled;
            ui.checkbox(&mut self.log_enabled, "Log to file")
                .on_hover_text("Append every decoded frame (TNC2) to the file on the right");
            ui.add_enabled(
                !self.log_enabled,
                egui::TextEdit::singleline(&mut self.log_path).desired_width(220.0),
            );
            if was && !self.log_enabled {
                self.log_file = None;
            }
            if let Some(e) = &self.log_error {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
        });
        ui.separator();
        let rows: Vec<&Packet> = self
            .rows
            .iter()
            .filter(|p| self.filter.as_ref().is_none_or(|f| &p.channel == f))
            .collect();
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show_rows(ui, row_h, rows.len(), |ui, range| {
                for p in &rows[range] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(hhmmss(p.time)).monospace().weak());
                        ui.label(
                            RichText::new(format!("{:<10}", p.channel))
                                .monospace()
                                .color(Color32::from_rgb(255, 200, 60)),
                        );
                        let text = if self.show_hex || p.tnc2.is_none() {
                            hex(&p.data)
                        } else {
                            p.tnc2.clone().unwrap_or_default()
                        };
                        ui.label(RichText::new(text).monospace())
                            .on_hover_text(format!(
                                "{} · {:.4} MHz · {} bytes",
                                p.device,
                                p.freq / 1e6,
                                p.data.len()
                            ));
                    });
                }
            });
    }
}
