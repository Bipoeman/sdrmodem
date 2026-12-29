//! egui front-end: Chrome-style device tabs, SDR++-style sidebar, spectrum/waterfall,
//! packet log. Talks to the engine only through `EngineCmd`/`EngineEvent` and its taps.

mod app;
mod audio;
mod packets;
mod spectrum;
mod tab;
mod updater;

pub use app::InitialProfile;

/// Run the GUI until the window closes.
pub fn run(initial: Option<InitialProfile>) -> anyhow::Result<()> {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("sdrmodem")
        // Matches sdrmodem.desktop, so Linux desktops show the installed icon (Wayland).
        .with_app_id("sdrmodem")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([800.0, 500.0]);
    match eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon/sdrmodem-256.png"))
    {
        Ok(icon) => viewport = viewport.with_icon(std::sync::Arc::new(icon)),
        Err(e) => tracing::warn!("window icon: {e}"),
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "sdrmodem",
        options,
        Box::new(move |cc| Ok(Box::new(app::SdrApp::new(cc, initial)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI failed: {e}"))
}
