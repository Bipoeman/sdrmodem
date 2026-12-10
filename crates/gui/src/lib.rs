//! egui front-end: Chrome-style device tabs, SDR++-style sidebar, spectrum/waterfall,
//! packet log. Talks to the engine only through `EngineCmd`/`EngineEvent` and its taps.

mod app;
mod audio;
mod packets;
mod spectrum;
mod tab;

pub use app::InitialProfile;

/// Run the GUI until the window closes.
pub fn run(initial: Option<InitialProfile>) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("sdrmodem")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "sdrmodem",
        options,
        Box::new(move |cc| Ok(Box::new(app::SdrApp::new(cc, initial)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI failed: {e}"))
}
