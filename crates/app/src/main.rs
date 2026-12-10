//! sdrmodem — SDR packet modem / TNC.
//!
//! `sdrmodem` starts the GUI (P1); `sdrmodem --headless -c <profile>` runs without one.
//! Decoded frames go out over KISS TCP (one port per channel); logs go to stderr.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use clap::Parser;
use config::{ChannelConfig, DeviceConfig, DeviceKind, Mode, Profile};

#[derive(Parser, Debug)]
#[command(
    name = "sdrmodem",
    version,
    about = "SDR packet modem / TNC with KISS TCP output"
)]
struct Cli {
    /// Run without the GUI.
    #[arg(long)]
    headless: bool,

    /// Profile: a bare name (resolved to <config_dir>/profiles/<name>.toml) or a path.
    #[arg(short = 'c', long = "config", value_name = "PROFILE")]
    config: Option<String>,

    /// Device kind: file (P0); airspy, rtlsdr (P1); pluto (P3).
    #[arg(long, value_name = "KIND")]
    device: Option<DeviceKind>,

    /// Input file for the file device (WAV, FLAC, cu8, cs8, cs16, cf32, SigMF).
    #[arg(long, value_name = "PATH")]
    input: Option<PathBuf>,

    /// Input format override (wav, flac, cu8, cs8, cs16, cf32, sigmf).
    #[arg(long, value_name = "FMT")]
    format: Option<String>,

    /// Audio channel of a stereo file: left, right, mix, or iq (stereo = I/Q).
    #[arg(long, value_name = "CH")]
    audio_channel: Option<String>,

    /// Sample rate (needed for raw IQ files). Accepts suffixes: 2.4M, 48k.
    #[arg(long, value_name = "RATE", value_parser = parse_freq_arg)]
    sample_rate: Option<f64>,

    /// Device centre frequency, e.g. 144.8M.
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg)]
    center_freq: Option<f64>,

    /// Channel frequency, e.g. 144.39M (first channel).
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg)]
    freq: Option<f64>,

    /// Channel offset from the centre frequency in Hz (first channel).
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg, allow_negative_numbers = true)]
    offset: Option<f64>,

    /// Modem mode (first channel): afsk1200.
    #[arg(long, value_name = "MODE")]
    mode: Option<Mode>,

    /// KISS TCP port (first channel). Default 8001, then sequential.
    #[arg(long, value_name = "PORT")]
    kiss_port: Option<u16>,

    /// KISS bind address (first channel). Default 127.0.0.1; use 0.0.0.0 for network access.
    #[arg(long, value_name = "ADDR")]
    kiss_bind: Option<IpAddr>,

    /// Play files at their real sample rate instead of as fast as possible.
    #[arg(long)]
    realtime: bool,

    /// Wait for a KISS client to connect before processing (useful with file input).
    #[arg(long)]
    wait_client: bool,

    /// Print the effective profile as TOML and exit.
    #[arg(long)]
    print_profile: bool,

    /// Log filter, e.g. info, debug, "info,frames=off".
    #[arg(long, value_name = "FILTER", default_value = "info")]
    log: String,
}

fn parse_freq_arg(s: &str) -> std::result::Result<f64, String> {
    config::parse_freq(s)
        .ok_or_else(|| format!("invalid number '{s}' (examples: 144.39M, 2400k, 48000)"))
}

fn build_profile(cli: &Cli) -> Result<Profile> {
    let mut profile = match &cli.config {
        Some(arg) => {
            let path = config::resolve_profile(arg)?;
            Profile::load(&path)?
        }
        None => {
            let kind = cli.device.or(cli.input.as_ref().map(|_| DeviceKind::File)).context(
                "nothing to run: pass -c <profile>, or --device/--input for a one-off run (see --help)",
            )?;
            let mut d = DeviceConfig::new(kind);
            d.channels
                .push(ChannelConfig::new(cli.mode.unwrap_or(Mode::Afsk1200)));
            Profile { devices: vec![d] }
        }
    };

    // CLI overrides: device flags → first device, channel flags → its first channel.
    let Some(dev) = profile.devices.first_mut() else {
        bail!("profile has no [[device]]")
    };
    if let Some(k) = cli.device {
        dev.kind = k;
    }
    if let Some(i) = &cli.input {
        dev.input = Some(i.clone());
    }
    if let Some(f) = &cli.format {
        dev.format = Some(f.clone());
    }
    if let Some(c) = &cli.audio_channel {
        dev.audio_channel = Some(c.clone());
    }
    if let Some(r) = cli.sample_rate {
        dev.sample_rate = Some(r);
    }
    if let Some(f) = cli.center_freq {
        dev.center_freq = Some(f);
    }
    if cli.realtime {
        dev.realtime = true;
    }
    if let Some(ch) = dev.channels.first_mut() {
        if let Some(m) = cli.mode {
            ch.mode = m;
        }
        if let Some(f) = cli.freq {
            ch.freq = Some(f);
        }
        if let Some(o) = cli.offset {
            ch.offset = Some(o);
            ch.freq = None;
        }
        if let Some(p) = cli.kiss_port {
            ch.kiss_port = Some(p);
        }
        if let Some(b) = cli.kiss_bind {
            ch.kiss_bind = Some(b);
        }
    }
    profile.finalize()?;
    Ok(profile)
}

fn install_signal_handlers(shutdown: &Arc<AtomicBool>) -> Result<()> {
    #[cfg(unix)]
    {
        use signal_hook::consts::{SIGINT, SIGTERM};
        for sig in [SIGINT, SIGTERM] {
            // Second signal while shutting down terminates immediately.
            signal_hook::flag::register_conditional_shutdown(sig, 1, shutdown.clone())?;
            signal_hook::flag::register(sig, shutdown.clone())?;
        }
    }
    #[cfg(windows)]
    {
        let sd = shutdown.clone();
        ctrlc::set_handler(move || sd.store(true, Ordering::Relaxed))?;
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_new(&cli.log).unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    if let Err(e) = run(cli) {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let profile = build_profile(&cli)?;
    if cli.print_profile {
        print!("{}", profile.to_toml());
        return Ok(());
    }
    if !cli.headless {
        bail!("the GUI is not implemented yet (phase P1); run with --headless");
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    install_signal_handlers(&shutdown)?;

    let mut engine = engine::Engine::new(&profile)?;
    engine.set_wait_for_client(cli.wait_client);
    let running = engine.start(shutdown.clone(), None)?;
    let stats = running.join()?;
    let total: u64 = stats
        .iter()
        .flat_map(|s| s.channels.iter().map(|c| c.1))
        .sum();
    if shutdown.load(Ordering::Relaxed) {
        tracing::info!(frames = total, "stopped by signal");
    } else {
        tracing::info!(frames = total, "all sources finished");
    }
    Ok(())
}
