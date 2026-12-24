//! Spectrum + waterfall widget with channel markers and click-to-tune.
//!
//! The waterfall is a GPU texture used as a ring buffer: each new FFT frame uploads a single
//! row (`set_partial`), and drawing unrolls the ring with two textured quads.

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Vec2,
};
use engine::{ChannelStatus, SpectrumFrame};

const WF_ROWS: usize = 400;
const WF_MAX_WIDTH: usize = 2048;

pub struct SpectrumView {
    texture: Option<TextureHandle>,
    width: usize,
    /// Next row to write in the ring.
    row: usize,
    last_seq: u64,
    /// Latest frame (downsampled to `width`).
    line: Vec<f32>,
    pub min_db: f32,
    pub max_db: f32,
    pub auto_range: bool,
    /// Channel being dragged.
    drag: Option<usize>,
    center: f64,
    rate: f64,
}

/// What the user did in the widget.
pub enum SpecAction {
    SelectChannel(usize),
    TuneChannel(usize, f64),
    SetCenter(f64),
    /// Right-click on a channel: rename it.
    RenameChannel(usize),
}

impl Default for SpectrumView {
    fn default() -> Self {
        Self {
            texture: None,
            width: 0,
            row: 0,
            last_seq: 0,
            line: Vec::new(),
            min_db: -110.0,
            max_db: -30.0,
            auto_range: true,
            drag: None,
            center: 0.0,
            rate: 0.0,
        }
    }
}

/// Classic SDR palette: black → blue → cyan → yellow → red → white.
fn palette(t: f32) -> Color32 {
    const STOPS: [(f32, [u8; 3]); 6] = [
        (0.0, [0, 0, 0]),
        (0.2, [0, 0, 140]),
        (0.45, [0, 160, 220]),
        (0.65, [240, 230, 40]),
        (0.85, [230, 40, 20]),
        (1.0, [255, 255, 255]),
    ];
    let t = t.clamp(0.0, 1.0);
    for w in STOPS.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t <= t1 {
            let f = (t - t0) / (t1 - t0);
            let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f) as u8;
            return Color32::from_rgb(mix(c0[0], c1[0]), mix(c0[1], c1[1]), mix(c0[2], c1[2]));
        }
    }
    Color32::WHITE
}

/// Max-pool `src` down to `width` bins (keeps narrow signals visible).
fn downsample(src: &[f32], width: usize, out: &mut Vec<f32>) {
    out.clear();
    if src.len() <= width {
        out.extend_from_slice(src);
        return;
    }
    let step = src.len() as f64 / width as f64;
    for i in 0..width {
        let a = (i as f64 * step) as usize;
        let b = (((i + 1) as f64 * step) as usize).clamp(a + 1, src.len());
        out.push(src[a..b].iter().copied().fold(f32::MIN, f32::max));
    }
}

pub fn format_freq(hz: f64) -> String {
    if hz.abs() >= 1e9 {
        format!("{:.6} GHz", hz / 1e9)
    } else if hz.abs() >= 1e6 {
        format!("{:.4} MHz", hz / 1e6)
    } else if hz.abs() >= 1e3 {
        format!("{:.2} kHz", hz / 1e3)
    } else {
        format!("{hz:.0} Hz")
    }
}

fn nice_step(span: f64, target_ticks: f64) -> f64 {
    let raw = span / target_ticks;
    let mag = 10f64.powf(raw.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * mag >= raw {
            return m * mag;
        }
    }
    10.0 * mag
}

impl SpectrumView {
    /// Feed the latest frame (no-op when nothing new).
    pub fn update(&mut self, ctx: &egui::Context, frame: &SpectrumFrame) {
        if frame.seq == self.last_seq || frame.db.is_empty() {
            return;
        }
        self.last_seq = frame.seq;
        self.center = frame.center;
        self.rate = frame.rate;
        let width = frame.db.len().min(WF_MAX_WIDTH);
        let mut line = std::mem::take(&mut self.line);
        downsample(&frame.db, width, &mut line);
        self.line = line;

        if self.auto_range {
            // Noise floor ≈ 20th percentile; keep ~70 dB of range above it.
            let mut sorted = self.line.clone();
            sorted.sort_by(f32::total_cmp);
            let floor = sorted[sorted.len() / 5];
            let target_min = floor - 10.0;
            self.min_db += 0.1 * (target_min - self.min_db);
            self.max_db = self.min_db + 70.0;
        }

        if self.texture.is_none() || self.width != width {
            self.width = width;
            self.row = 0;
            let img = ColorImage::filled([width, WF_ROWS], Color32::BLACK);
            self.texture = Some(ctx.load_texture("waterfall", img, TextureOptions::LINEAR));
        }
        let span = (self.max_db - self.min_db).max(1.0);
        let pixels: Vec<Color32> = self
            .line
            .iter()
            .map(|&d| palette((d - self.min_db) / span))
            .collect();
        if let Some(tex) = &mut self.texture {
            tex.set_partial(
                [0, self.row],
                ColorImage::new([width, 1], pixels),
                TextureOptions::LINEAR,
            );
        }
        self.row = (self.row + 1) % WF_ROWS;
    }

    fn x_to_freq(&self, rect: Rect, x: f32) -> f64 {
        self.center + ((x - rect.left()) / rect.width() - 0.5) as f64 * self.rate
    }

    fn freq_to_x(&self, rect: Rect, f: f64) -> f32 {
        rect.left() + (((f - self.center) / self.rate) as f32 + 0.5) * rect.width()
    }

    /// Draw and handle input. `selected` is the highlighted channel.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        channels: &[ChannelStatus],
        selected: Option<usize>,
        iq: bool,
    ) -> Option<SpecAction> {
        let size = ui.available_size().max(Vec2::new(100.0, 100.0));
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, Color32::from_gray(12));
        if self.rate <= 0.0 {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "No spectrum yet — start the device",
                egui::FontId::proportional(16.0),
                Color32::GRAY,
            );
            return None;
        }

        let axis_h = 18.0;
        let spec_rect = Rect::from_min_max(
            rect.min,
            Pos2::new(rect.right(), rect.top() + rect.height() * 0.38),
        );
        let axis_rect = Rect::from_min_max(
            spec_rect.left_bottom(),
            Pos2::new(rect.right(), spec_rect.bottom() + axis_h),
        );
        let wf_rect = Rect::from_min_max(axis_rect.left_bottom(), rect.max);

        // dB grid.
        let span_db = (self.max_db - self.min_db).max(1.0);
        let db_to_y =
            |d: f32| spec_rect.bottom() - (d - self.min_db) / span_db * spec_rect.height();
        let grid = Stroke::new(1.0, Color32::from_gray(40));
        let mut d = (self.min_db / 10.0).ceil() * 10.0;
        while d <= self.max_db {
            let y = db_to_y(d);
            painter.line_segment(
                [
                    Pos2::new(spec_rect.left(), y),
                    Pos2::new(spec_rect.right(), y),
                ],
                grid,
            );
            painter.text(
                Pos2::new(spec_rect.left() + 3.0, y - 1.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{d:.0}"),
                egui::FontId::monospace(10.0),
                Color32::from_gray(110),
            );
            d += 10.0;
        }

        // Frequency axis.
        let (f_lo, f_hi) = (self.center - self.rate / 2.0, self.center + self.rate / 2.0);
        let step = nice_step(f_hi - f_lo, (rect.width() / 110.0).max(2.0) as f64);
        let mut f = (f_lo / step).ceil() * step;
        while f <= f_hi {
            let x = self.freq_to_x(rect, f);
            painter.line_segment(
                [
                    Pos2::new(x, spec_rect.top()),
                    Pos2::new(x, spec_rect.bottom()),
                ],
                grid,
            );
            let label = if self.center.abs() >= 1e6 {
                format!("{:.3}", f / 1e6)
            } else {
                format!("{:.1}k", f / 1e3)
            };
            painter.text(
                Pos2::new(x, axis_rect.center().y),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::monospace(11.0),
                Color32::from_gray(170),
            );
            f += step;
        }

        // Waterfall (ring unrolled: newest row at the top).
        if let Some(tex) = &self.texture {
            let r = self.row as f32 / WF_ROWS as f32; // next row to write = oldest
                                                      // Rows [row-1 .. 0] newest first, then [WF_ROWS-1 .. row].
            let h_new = wf_rect.height() * r;
            let top = Rect::from_min_max(
                wf_rect.min,
                Pos2::new(wf_rect.right(), wf_rect.top() + h_new),
            );
            let bottom = Rect::from_min_max(
                Pos2::new(wf_rect.left(), wf_rect.top() + h_new),
                wf_rect.max,
            );
            // Flip vertically so the newest row is on top.
            painter.image(
                tex.id(),
                top,
                Rect::from_min_max(Pos2::new(0.0, r), Pos2::new(1.0, 0.0)),
                Color32::WHITE,
            );
            painter.image(
                tex.id(),
                bottom,
                Rect::from_min_max(Pos2::new(0.0, 1.0), Pos2::new(1.0, r)),
                Color32::WHITE,
            );
        }

        // Spectrum trace.
        if self.line.len() > 1 {
            let n = self.line.len();
            let pts: Vec<Pos2> = self
                .line
                .iter()
                .enumerate()
                .map(|(i, &d)| {
                    Pos2::new(
                        spec_rect.left() + (i as f32 + 0.5) / n as f32 * spec_rect.width(),
                        db_to_y(d).clamp(spec_rect.top(), spec_rect.bottom()),
                    )
                })
                .collect();
            painter.line(pts, Stroke::new(1.2, Color32::from_rgb(120, 220, 255)));
        }

        // Channel markers.
        for (i, ch) in channels.iter().enumerate() {
            let x0 = self.freq_to_x(rect, ch.freq - ch.halfwidth);
            let x1 = self.freq_to_x(rect, ch.freq + ch.halfwidth);
            let xc = self.freq_to_x(rect, ch.freq);
            let sel = selected == Some(i);
            let fill = if sel {
                Color32::from_rgba_unmultiplied(255, 200, 60, 45)
            } else {
                Color32::from_rgba_unmultiplied(120, 200, 255, 30)
            };
            let band = Rect::from_min_max(
                Pos2::new(x0, rect.top()),
                Pos2::new(x1.max(x0 + 2.0), rect.bottom()),
            );
            painter.rect_filled(band, CornerRadius::ZERO, fill);
            let line_col = if sel {
                Color32::from_rgb(255, 200, 60)
            } else {
                Color32::from_rgb(120, 200, 255)
            };
            painter.line_segment(
                [Pos2::new(xc, rect.top()), Pos2::new(xc, rect.bottom())],
                Stroke::new(1.0, line_col),
            );
            let dcd = if ch.dcd { " [DCD]" } else { "" };
            painter.text(
                Pos2::new(xc + 3.0, rect.top() + 2.0),
                egui::Align2::LEFT_TOP,
                format!("{}{dcd}", ch.name),
                egui::FontId::proportional(12.0),
                line_col,
            );
        }
        painter.rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, Color32::from_gray(50)),
            StrokeKind::Inside,
        );

        // Hover readout.
        if let Some(p) = resp.hover_pos() {
            let f = self.x_to_freq(rect, p.x);
            painter.line_segment(
                [Pos2::new(p.x, rect.top()), Pos2::new(p.x, rect.bottom())],
                Stroke::new(1.0, Color32::from_white_alpha(60)),
            );
            painter.text(
                Pos2::new(p.x + 6.0, spec_rect.top() + 16.0),
                egui::Align2::LEFT_TOP,
                format_freq(f),
                egui::FontId::monospace(12.0),
                Color32::WHITE,
            );
        }

        if !iq {
            return None; // audio input: nothing to tune
        }

        // Input: drag a channel band, click to move the selected channel, Ctrl+click recentre.
        let (center, rate) = (self.center, self.rate);
        let to_x = move |f: f64| rect.left() + (((f - center) / rate) as f32 + 0.5) * rect.width();
        let hit = |x: f32| {
            channels.iter().position(|ch| {
                let x0 = to_x(ch.freq - ch.halfwidth);
                let x1 = to_x(ch.freq + ch.halfwidth);
                x >= x0.min(x1 - 4.0) && x <= x1.max(x0 + 4.0)
            })
        };
        let mut action = None;
        if resp.drag_started() {
            if let Some(p) = resp.interact_pointer_pos() {
                self.drag = hit(p.x);
                if let Some(i) = self.drag {
                    action = Some(SpecAction::SelectChannel(i));
                }
            }
        }
        if resp.dragged() {
            if let (Some(i), Some(p)) = (self.drag, resp.interact_pointer_pos()) {
                action = Some(SpecAction::TuneChannel(i, self.x_to_freq(rect, p.x)));
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
        }
        if resp.secondary_clicked() {
            if let Some(i) = resp.interact_pointer_pos().and_then(|p| hit(p.x)) {
                action = Some(SpecAction::RenameChannel(i));
            }
        }
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let f = self.x_to_freq(rect, p.x);
                let ctrl = ui.input(|i| i.modifiers.command);
                action = if ctrl {
                    Some(SpecAction::SetCenter(f))
                } else if let Some(i) = hit(p.x) {
                    Some(SpecAction::SelectChannel(i))
                } else {
                    selected.map(|i| SpecAction::TuneChannel(i, f))
                };
            }
        }
        resp.on_hover_text_at_pointer(
            "Click: move the selected channel here · Drag a channel band to move it · Right-click a channel: rename · Ctrl+click: recentre the SDR",
        );
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsample_keeps_peaks() {
        let mut src = vec![-100.0; 4096];
        src[1234] = -20.0;
        let mut out = Vec::new();
        downsample(&src, 1024, &mut out);
        assert_eq!(out.len(), 1024);
        assert_eq!(out[1234 / 4], -20.0);
    }

    #[test]
    fn ticks() {
        assert_eq!(nice_step(2_400_000.0, 10.0), 250_000.0);
        assert_eq!(nice_step(48_000.0, 5.0), 10_000.0);
    }

    #[test]
    fn freq_format() {
        assert_eq!(format_freq(144_390_000.0), "144.3900 MHz");
        assert_eq!(format_freq(2_400.0), "2.40 kHz");
    }
}
