//! Update notice in the top bar, the Help menu and the update window.
//! Network work runs on helper threads; the window event loop only polls their answers.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use eframe::egui::{self, Color32, RichText};
use update::{Installation, Progress, Release, Restart, Settings, Status};

enum State {
    Idle,
    Checking {
        rx: Receiver<anyhow::Result<Status>>,
        manual: bool,
    },
    Available(Release),
    UpToDate(String),
    Failed(String),
    Installing {
        release: Release,
        progress: Arc<Progress>,
        rx: Receiver<anyhow::Result<Restart>>,
    },
    Installed {
        release: Release,
        restart: Restart,
    },
}

pub struct Updater {
    settings: Settings,
    inst: Installation,
    state: State,
    window: bool,
    /// Result of the last desktop-integration action (AppImage).
    desktop_note: Option<String>,
}

impl Updater {
    pub fn new(ctx: &egui::Context) -> Self {
        let mut u = Self {
            settings: Settings::load(),
            inst: Installation::detect(),
            state: State::Idle,
            window: false,
            desktop_note: None,
        };
        if u.settings.startup_check() {
            u.check(ctx, false);
        }
        u
    }

    fn check(&mut self, ctx: &egui::Context, manual: bool) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(update::check());
            ctx.request_repaint();
        });
        self.state = State::Checking { rx, manual };
        if manual {
            self.window = true;
        }
    }

    fn install(&mut self, ctx: &egui::Context, release: Release) {
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let (p, r, inst, c) = (
            progress.clone(),
            release.clone(),
            self.inst.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(update::install(&r, &inst, &p));
            c.request_repaint();
        });
        // Keep the progress bar moving.
        let c = ctx.clone();
        let p = progress.clone();
        std::thread::spawn(move || {
            while Arc::strong_count(&p) > 1 {
                c.request_repaint();
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        });
        self.state = State::Installing {
            release,
            progress,
            rx,
        };
    }

    /// Collect answers from the helper threads.
    pub fn poll(&mut self) {
        let next = match &mut self.state {
            State::Checking { rx, manual } => match rx.try_recv() {
                Ok(Ok(Status::Available(r))) => {
                    let skipped = self.settings.skip_version.as_deref() == Some(r.tag.as_str());
                    if !*manual && skipped {
                        tracing::info!("update {} available (skipped by the user)", r.tag);
                        Some(State::Idle)
                    } else {
                        tracing::info!("update available: {}", r.tag);
                        Some(State::Available(r))
                    }
                }
                Ok(Ok(Status::UpToDate(r))) => Some(State::UpToDate(r.tag)),
                Ok(Err(e)) => {
                    tracing::warn!("update check: {e:#}");
                    Some(if *manual {
                        State::Failed(format!("{e:#}"))
                    } else {
                        State::Idle
                    })
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(State::Idle),
            },
            State::Installing { rx, release, .. } => match rx.try_recv() {
                Ok(Ok(restart)) => Some(State::Installed {
                    release: release.clone(),
                    restart,
                }),
                Ok(Err(e)) => {
                    tracing::warn!("update: {e:#}");
                    Some(State::Failed(format!("Update failed: {e:#}")))
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(State::Idle),
            },
            _ => None,
        };
        if let Some(s) = next {
            if matches!(s, State::Failed(_) | State::Installed { .. }) {
                self.window = true;
            }
            self.state = s;
        }
    }

    /// Notice in the top bar while there is something to act on.
    pub fn top_bar(&mut self, ui: &mut egui::Ui) {
        let (text, hover) = match &self.state {
            State::Available(r) => (
                format!("⬆ Update {}", r.tag),
                "A new version is available: click for release notes and to install",
            ),
            State::Installing { progress, .. } => {
                let (d, t) = (
                    progress.done.load(Ordering::Relaxed),
                    progress.total.load(Ordering::Relaxed),
                );
                let pct = (d * 100).checked_div(t).unwrap_or(0);
                (format!("⬇ Updating {pct}%"), "Downloading the update")
            }
            State::Installed { .. } => ("⟳ Restart to update".into(), "The update is ready"),
            _ => return,
        };
        let b = egui::Button::new(RichText::new(text).color(Color32::BLACK))
            .fill(Color32::from_rgb(120, 200, 255));
        if ui.add(b).on_hover_text(hover).clicked() {
            self.window = true;
        }
    }

    /// Items for the Help menu.
    pub fn menu(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new(format!("sdrmodem {}", update::CURRENT)).weak());
        if ui.button("Check for updates…").clicked() {
            self.check(ui.ctx(), true);
            ui.close();
        }
        let mut on = self.settings.check_at_startup;
        if ui
            .checkbox(&mut on, "Check for updates at startup")
            .on_hover_text(
                "Asks GitHub for the latest release when sdrmodem starts (no other data is sent)",
            )
            .changed()
        {
            self.settings.check_at_startup = on;
            self.save();
        }
        if update::desktop::appimage().is_some() && !update::desktop::integrated_by_launcher() {
            ui.separator();
            let installed = update::desktop::installed();
            let label = if installed {
                "Remove from applications menu"
            } else {
                "Add to applications menu"
            };
            if ui
                .button(label)
                .on_hover_text(
                    "Menu entry, icon and the sdrmodem command (~/.local/bin) for this AppImage",
                )
                .clicked()
            {
                let r = if installed {
                    update::desktop::uninstall()
                } else {
                    update::desktop::install()
                };
                self.desktop_note = Some(match r {
                    Ok(done) => done.join("\n"),
                    Err(e) => format!("Failed: {e:#}"),
                });
                ui.close();
            }
            if let Some(n) = &self.desktop_note {
                ui.label(RichText::new(n).weak().small());
            }
        }
        ui.separator();
        ui.hyperlink_to("Release page", update::releases_page());
    }

    fn save(&self) {
        if let Err(e) = self.settings.save() {
            tracing::warn!("saving update settings: {e:#}");
        }
    }

    /// The update window, when open.
    pub fn window(&mut self, ctx: &egui::Context) {
        if !self.window {
            return;
        }
        let mut open = true;
        let mut action: Option<Action> = None;
        egui::Window::new("Update")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .show(ctx, |ui| match &self.state {
                State::Idle => {
                    ui.label(format!("sdrmodem {}", update::CURRENT));
                    if ui.button("Check for updates").clicked() {
                        action = Some(Action::Check);
                    }
                }
                State::Checking { .. } => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking GitHub for the latest release…");
                    });
                }
                State::UpToDate(tag) => {
                    ui.label(format!(
                        "sdrmodem {} is up to date (latest release: {tag}).",
                        update::CURRENT
                    ));
                }
                State::Failed(e) => {
                    ui.colored_label(Color32::from_rgb(255, 120, 100), e);
                    ui.horizontal(|ui| {
                        if ui.button("Try again").clicked() {
                            action = Some(Action::Check);
                        }
                        ui.hyperlink_to("Release page", update::releases_page());
                    });
                }
                State::Available(r) => {
                    ui.heading(format!("sdrmodem {} is available", r.tag));
                    ui.label(format!("You have {}.", update::CURRENT));
                    ui.separator();
                    notes(ui, &r.notes);
                    ui.separator();
                    ui.horizontal(|ui| {
                        if self.inst.can_self_update()
                            && ui
                                .button(RichText::new("Install and restart").strong())
                                .on_hover_text(install_hint(&self.inst))
                                .clicked()
                        {
                            action = Some(Action::Install(r.clone()));
                        }
                        if ui.button("Open download page").clicked() {
                            ctx.open_url(egui::OpenUrl::new_tab(&r.page));
                        }
                        if ui
                            .button("Skip this version")
                            .on_hover_text("No startup notice for this version")
                            .clicked()
                        {
                            action = Some(Action::Skip(r.tag.clone()));
                        }
                        if ui.button("Later").clicked() {
                            action = Some(Action::Close);
                        }
                    });
                    if !self.inst.can_self_update() {
                        ui.label(
                            RichText::new(format!(
                                "This copy can't update itself ({}). Download the new version from the release page.",
                                self.inst.describe()
                            ))
                            .weak(),
                        );
                    }
                }
                State::Installing { release, progress, .. } => {
                    let (d, t) = (
                        progress.done.load(Ordering::Relaxed),
                        progress.total.load(Ordering::Relaxed),
                    );
                    ui.label(format!("Downloading {}…", release.tag));
                    let frac = if t > 0 { d as f32 / t as f32 } else { 0.0 };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .text(format!("{:.1} / {:.1} MB", d as f64 / 1e6, t as f64 / 1e6)),
                    );
                    if ui.button("Cancel").clicked() {
                        progress.cancel.store(true, Ordering::Relaxed);
                    }
                }
                State::Installed { release, restart } => {
                    match restart {
                        Restart::Relaunch { .. } => ui.label(format!(
                            "{} is installed. Restart sdrmodem to use it (running devices stop).",
                            release.tag
                        )),
                        Restart::RunInstaller { .. } => ui.label(format!(
                            "The installer for {} is ready. sdrmodem closes while it runs and starts again afterwards.",
                            release.tag
                        )),
                    };
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Restart now").strong()).clicked() {
                            action = Some(Action::Restart(restart.clone()));
                        }
                        if matches!(restart, Restart::Relaunch { .. }) && ui.button("Later").clicked() {
                            action = Some(Action::Close);
                        }
                    });
                }
            });
        if !open {
            action = Some(Action::Close);
        }
        match action {
            None => {}
            Some(Action::Check) => self.check(ctx, true),
            Some(Action::Install(r)) => self.install(ctx, r),
            Some(Action::Skip(tag)) => {
                self.settings.skip_version = Some(tag);
                self.save();
                self.state = State::Idle;
                self.window = false;
            }
            Some(Action::Close) => {
                self.window = false;
                if matches!(self.state, State::UpToDate(_) | State::Failed(_)) {
                    self.state = State::Idle;
                }
            }
            Some(Action::Restart(r)) => match r.spawn() {
                Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.state = State::Failed(format!("{e:#}")),
            },
        }
    }
}

enum Action {
    Check,
    Install(Release),
    Skip(String),
    Close,
    Restart(Restart),
}

fn install_hint(inst: &Installation) -> &'static str {
    match inst {
        Installation::AppImage(_) => "Downloads the new AppImage, checks it, and replaces this one",
        Installation::MacApp(_) => {
            "Downloads the new disk image, checks it, and replaces sdrmodem.app"
        }
        Installation::WindowsInstaller { .. } => {
            "Downloads the new installer, checks it, and runs it (sdrmodem closes meanwhile)"
        }
        Installation::Manual(_) => "",
    }
}

/// Release notes: Markdown shown as plain text, headings in bold.
fn notes(ui: &mut egui::Ui, text: &str) {
    egui::ScrollArea::vertical()
        .max_height(320.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if text.is_empty() {
                ui.label(RichText::new("No release notes.").weak());
            }
            for line in text.lines() {
                let t = line.trim_end();
                if let Some(h) = t.strip_prefix('#') {
                    ui.add_space(4.0);
                    ui.label(RichText::new(h.trim_start_matches('#').trim()).strong());
                } else if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                    ui.label(format!("  • {}", item.replace("**", "").replace('`', "")));
                } else if !t.is_empty() {
                    ui.label(t.replace("**", "").replace('`', ""));
                }
            }
        });
}
