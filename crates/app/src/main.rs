//! sdrmodem — SDR packet modem / TNC.
//!
//! `sdrmodem` starts the GUI; `sdrmodem --headless -c <profile>` runs without one.
//! Decoded frames go out over KISS TCP (one port per channel); logs go to stderr (or a file).

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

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

    /// List attached SDRs and their parameters, then exit.
    #[arg(long)]
    list_devices: bool,

    /// Check GitHub Releases for a newer version, then exit.
    #[arg(long)]
    check_update: bool,

    /// Download and install the latest release (AppImage, macOS app, Windows installer), then exit.
    #[arg(long)]
    update: bool,

    /// AppImage: add a menu entry, icons and ~/.local/bin/sdrmodem for this AppImage, then exit.
    #[arg(long)]
    install_desktop: bool,

    /// AppImage: remove what --install-desktop added, then exit.
    #[arg(long)]
    uninstall_desktop: bool,

    /// Print the udev rule for USB access without root, then exit:
    /// sdrmodem --udev-rules | sudo tee /etc/udev/rules.d/60-sdrmodem.rules
    #[arg(long)]
    udev_rules: bool,

    /// Device kind: file, rtlsdr, airspy, pluto, or a network SDR: rtl_tcp, spyserver, soapy
    /// (give its address with --serial, e.g. --device rtl_tcp --serial pi.local:1234).
    #[arg(long, value_name = "KIND")]
    device: Option<DeviceKind>,

    /// Select a live device by serial number (suffix match is enough). For Pluto and network SDRs
    /// this is the address: ip:192.168.2.1, host:port, or Soapy arguments.
    #[arg(long, value_name = "SERIAL")]
    serial: Option<String>,

    /// Select a live device by index (see --list-devices).
    #[arg(long, value_name = "N")]
    index: Option<u32>,

    /// Device parameter, repeatable: --set gain_mode=manual --set tuner_gain=33.8
    #[arg(long = "set", value_name = "KEY=VALUE")]
    set: Vec<String>,

    /// Input file for the file device (WAV, FLAC, cu8, cs8, cs16, cf32, SigMF).
    #[arg(long, value_name = "PATH")]
    input: Option<PathBuf>,

    /// Input format override (wav, flac, cu8, cs8, cs16, cf32, sigmf).
    #[arg(long, value_name = "FMT")]
    format: Option<String>,

    /// Audio channel of a stereo file: left, right, mix, or iq (stereo = I/Q).
    #[arg(long, value_name = "CH")]
    audio_channel: Option<String>,

    /// Sample rate (raw IQ files, live devices). Accepts suffixes: 2.4M, 48k.
    #[arg(long, value_name = "RATE", value_parser = parse_freq_arg)]
    sample_rate: Option<f64>,

    /// Device centre frequency, e.g. 144.8M. Defaults to the first channel frequency.
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg)]
    center_freq: Option<f64>,

    /// Channel frequency, e.g. 144.39M (first channel).
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg)]
    freq: Option<f64>,

    /// Channel offset from the centre frequency in Hz (first channel).
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg, allow_negative_numbers = true)]
    offset: Option<f64>,

    /// Modem mode (first channel): afsk1200, afsk300, v23, g3ruh4800, g3ruh9600, g3ruh19200,
    /// gmsk, qpsk2400, bpsk, qpsk, sx127x.
    #[arg(long, value_name = "MODE")]
    mode: Option<Mode>,

    /// SX127x setting for the first channel, repeatable: --sx bitrate=9600 --sx sync_word=2DD4
    /// (keys: bitrate, deviation, freq_tolerance, sync_word, sync_errors, length, address, crc,
    /// whitening, invert).
    #[arg(long = "sx", value_name = "KEY=VALUE")]
    sx: Vec<String>,

    /// LoRa setting for the first channel, repeatable: --lora sf=9 --lora bandwidth=125000
    /// (keys: sf, bandwidth, coding_rate, sync_word, preamble, implicit_header, length, crc,
    /// ldro, invert_iq).
    #[arg(long = "lora", value_name = "KEY=VALUE")]
    lora: Vec<String>,

    /// GMSK setting for the first channel, repeatable: --gmsk baud=9600 --gmsk scrambler=true
    /// (keys: baud, deviation, freq_tolerance, scrambler, invert).
    #[arg(long = "gmsk", value_name = "KEY=VALUE")]
    gmsk: Vec<String>,

    /// Receive framing for the first channel: ax25 (default), ax100_rs, ax100_asm.
    #[arg(long, value_name = "FRAMING")]
    framing: Option<String>,

    /// CCSDS concatenated setting (with --framing ccsds_concat), repeatable:
    /// --ccsds frame_size=223 --ccsds rs_basis=dual --ccsds convolutional=nasa-dsn
    #[arg(long = "ccsds", value_name = "KEY=VALUE")]
    ccsds: Vec<String>,

    /// PSK setting for the first channel (bpsk/qpsk), repeatable: --psk baud=1200
    /// --psk audio_carrier=1500 (keys: baud, scrambler, rrc_beta, freq_tolerance, audio_carrier,
    /// differential).
    #[arg(long = "psk", value_name = "KEY=VALUE")]
    psk: Vec<String>,

    /// rigctld-compatible server port for the first channel (Gpredict Doppler control), e.g. 4532.
    #[arg(long, value_name = "PORT")]
    rigctl_port: Option<u16>,

    /// Transmit frequency for the first channel (default: same as RX).
    #[arg(long, value_name = "HZ", value_parser = parse_freq_arg)]
    tx_freq: Option<f64>,

    /// Arm transmit for the first device and enable TX on its first channel (needs --tx-range).
    #[arg(long)]
    tx_arm: bool,

    /// Allowed transmit range in MHz, repeatable: --tx-range 144-146 --tx-range 430-440
    #[arg(long = "tx-range", value_name = "LO-HI")]
    tx_range: Vec<String>,

    /// Send transmissions to a file instead of a radio (.wav audio or .cf32 IQ).
    #[arg(long, value_name = "PATH")]
    tx_file: Option<PathBuf>,

    /// Transmit framing for the first channel: ax25, fx25, il2p.
    #[arg(long, value_name = "FRAMING")]
    tx_framing: Option<String>,

    /// Enable AFC (automatic frequency control) on the first channel.
    #[arg(long)]
    afc: bool,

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

    /// Append logs to this file instead of stderr.
    #[arg(long, value_name = "PATH")]
    log_file: Option<PathBuf>,
}

fn parse_freq_arg(s: &str) -> std::result::Result<f64, String> {
    config::parse_freq(s)
        .ok_or_else(|| format!("invalid number '{s}' (examples: 144.39M, 2400k, 48000)"))
}

fn parse_set(s: &str) -> Result<(String, toml::Value)> {
    let (k, v) = s
        .split_once('=')
        .with_context(|| format!("--set expects KEY=VALUE, got '{s}'"))?;
    let v = v.trim();
    let value = if let Ok(b) = v.parse::<bool>() {
        toml::Value::Boolean(b)
    } else if let Ok(i) = v.parse::<i64>() {
        toml::Value::Integer(i)
    } else if let Ok(f) = v.parse::<f64>() {
        toml::Value::Float(f)
    } else {
        toml::Value::String(v.to_string())
    };
    Ok((k.trim().to_string(), value))
}

/// Apply `key=value` overrides to a settings struct via its TOML form. Keys in `strings` are
/// kept as strings even if they look numeric (e.g. hex sync words).
fn merge_settings<T>(current: T, kvs: &[String], strings: &[&str]) -> Result<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned,
{
    let mut table = toml::Table::try_from(&current).context("settings")?;
    for kv in kvs {
        let (k, mut v) = parse_set(kv)?;
        if strings.contains(&k.as_str()) {
            v = toml::Value::String(
                kv.split_once('=')
                    .map(|x| x.1.trim().to_string())
                    .unwrap_or_default(),
            );
        }
        table.insert(k, v);
    }
    table
        .try_into()
        .map_err(|e| anyhow::anyhow!("invalid setting: {e}"))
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
    if let Some(s) = &cli.serial {
        dev.serial = Some(s.clone());
    }
    if let Some(i) = cli.index {
        dev.index = Some(i);
    }
    for r in &cli.tx_range {
        let (a, b) = r
            .split_once('-')
            .with_context(|| format!("--tx-range expects LO-HI in MHz, got '{r}'"))?;
        let mhz = |x: &str| -> Result<f64> {
            let v = config::parse_freq(x).with_context(|| format!("invalid frequency '{x}'"))?;
            Ok(if v < 100_000.0 { v * 1e6 } else { v })
        };
        dev.tx_ranges.push([mhz(a)?, mhz(b)?]);
    }
    if let Some(f) = &cli.tx_file {
        dev.tx_file = Some(f.clone());
    }
    if cli.tx_arm {
        dev.tx_armed = true;
    }
    for s in &cli.set {
        let (k, v) = parse_set(s)?;
        dev.params.insert(k, v);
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
            ch.offset = None;
        }
        if let Some(o) = cli.offset {
            ch.offset = Some(o);
            ch.freq = None;
        }
        if !cli.sx.is_empty() {
            if ch.mode != Mode::Sx127x {
                bail!("--sx needs --mode sx127x");
            }
            ch.sx127x = Some(merge_settings(
                ch.sx127x.clone().unwrap_or_default(),
                &cli.sx,
                &["sync_word"],
            )?);
        }
        if !cli.lora.is_empty() {
            if ch.mode != Mode::Lora {
                bail!("--lora needs --mode lora");
            }
            ch.lora = Some(merge_settings(
                ch.lora.clone().unwrap_or_default(),
                &cli.lora,
                &["sync_word", "ldro"],
            )?);
        }
        if ch.mode == Mode::Lora && ch.lora.is_none() {
            ch.lora = Some(Default::default());
        }
        if !cli.gmsk.is_empty() {
            if ch.mode != Mode::Gmsk {
                bail!("--gmsk needs --mode gmsk");
            }
            ch.gmsk = Some(merge_settings(
                ch.gmsk.clone().unwrap_or_default(),
                &cli.gmsk,
                &[],
            )?);
        }
        if !cli.psk.is_empty() {
            if !matches!(ch.mode, Mode::Bpsk | Mode::Qpsk) {
                bail!("--psk needs --mode bpsk or --mode qpsk");
            }
            ch.psk = Some(merge_settings(
                ch.psk.clone().unwrap_or_default(),
                &cli.psk,
                &[],
            )?);
        }
        if matches!(ch.mode, Mode::Bpsk | Mode::Qpsk) && ch.psk.is_none() {
            ch.psk = Some(Default::default());
        }
        if ch.mode == Mode::Sx127x && ch.sx127x.is_none() {
            ch.sx127x = Some(Default::default());
        }
        if ch.mode == Mode::Gmsk && ch.gmsk.is_none() {
            ch.gmsk = Some(Default::default());
        }
        if let Some(f) = &cli.framing {
            ch.framing = toml::Value::String(f.to_ascii_lowercase())
                .try_into()
                .map_err(|_| anyhow::anyhow!("--framing: use ax25, ax100_rs or ax100_asm"))?;
        }
        if !cli.ccsds.is_empty() {
            ch.ccsds = Some(merge_settings(
                ch.ccsds.clone().unwrap_or_default(),
                &cli.ccsds,
                &["rs_basis", "convolutional"],
            )?);
        }
        if cli.afc {
            ch.afc = true;
        }
        if cli.tx_arm || cli.tx_framing.is_some() {
            let tx = ch.tx.get_or_insert_with(Default::default);
            tx.enabled = true;
            if let Some(f) = &cli.tx_framing {
                tx.framing = toml::Value::String(f.to_ascii_lowercase())
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("--tx-framing: use ax25, fx25 or il2p"))?;
            }
        }
        if let Some(p) = cli.rigctl_port {
            ch.rigctl_port = Some(p);
        }
        if let Some(f) = cli.tx_freq {
            ch.tx_freq = Some(f);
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

struct Signals {
    shutdown: Arc<AtomicBool>,
    reload: Arc<AtomicBool>,
}

fn install_signal_handlers() -> Result<Signals> {
    let shutdown = Arc::new(AtomicBool::new(false));
    let reload = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        for sig in [SIGINT, SIGTERM] {
            // A second signal while shutting down terminates immediately.
            signal_hook::flag::register_conditional_shutdown(sig, 1, shutdown.clone())?;
            signal_hook::flag::register(sig, shutdown.clone())?;
        }
        signal_hook::flag::register(SIGHUP, reload.clone())?;
    }
    #[cfg(windows)]
    {
        let sd = shutdown.clone();
        ctrlc::set_handler(move || sd.store(true, Ordering::Relaxed))?;
    }
    Ok(Signals { shutdown, reload })
}

fn init_logging(cli: &Cli) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_new(&cli.log).unwrap_or_else(|_| "info".into());
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    match &cli.log_file {
        Some(path) => {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("opening log file {}", path.display()))?;
            builder
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(f))
                .init();
        }
        None => {
            // Under systemd, journald adds its own timestamps.
            let journald = std::env::var_os("JOURNAL_STREAM").is_some();
            let b = builder
                .with_writer(std::io::stderr)
                .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()));
            if journald {
                b.without_time().init();
            } else {
                b.init();
            }
        }
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = init_logging(&cli) {
        eprintln!("sdrmodem: {e:#}");
        std::process::exit(1);
    }
    if let Err(e) = run(cli) {
        tracing::error!("{e:#}");
        std::process::exit(1);
    }
}

/// `--check-update` / `--update`: explicit user output, so it goes to stdout.
fn self_update(install: bool) -> Result<()> {
    let inst = update::Installation::detect();
    println!("sdrmodem {} ({})", update::CURRENT, inst.describe());
    let release = match update::check()? {
        update::Status::UpToDate(r) => {
            println!("Up to date (latest release: {}).", r.tag);
            return Ok(());
        }
        update::Status::Available(r) => r,
    };
    println!("New version available: {}  {}", release.tag, release.page);
    if !install {
        if inst.can_self_update() {
            println!("Install it with: sdrmodem --update");
        } else {
            println!("Download it from the release page.");
        }
        return Ok(());
    }
    if !inst.can_self_update() {
        bail!(
            "this copy can't update itself ({}); download {} from {}",
            inst.describe(),
            release.tag,
            release.page
        );
    }
    let progress = std::sync::Arc::new(update::Progress::default());
    let p = progress.clone();
    let shown = std::thread::spawn(move || {
        let mut last = u64::MAX;
        while !p.cancel.load(Ordering::Relaxed) {
            let (d, t) = (
                p.done.load(Ordering::Relaxed),
                p.total.load(Ordering::Relaxed),
            );
            if t > 0 && d * 20 / t != last {
                last = d * 20 / t;
                eprint!(
                    "\rdownloading {:>3}% of {:.1} MB",
                    d * 100 / t,
                    t as f64 / 1e6
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    let r = update::install(&release, &inst, &progress);
    progress.cancel.store(true, Ordering::Relaxed);
    let _ = shown.join();
    eprintln!();
    match r? {
        update::Restart::Relaunch { .. } => {
            println!(
                "Updated to {}. Start sdrmodem again to use it.",
                release.tag
            )
        }
        r @ update::Restart::RunInstaller { .. } => {
            r.spawn()?;
            println!("The installer for {} is running.", release.tag);
        }
    }
    Ok(())
}

fn list_devices() {
    let (found, problems) = device::list_devices();
    // Listing is explicit user output, so it goes to stdout.
    if found.is_empty() {
        println!("No SDRs found.");
    }
    for d in &found {
        println!(
            "{:<7} index {}  serial {:<18} {}",
            d.kind, d.index, d.serial, d.description
        );
    }
    for p in problems {
        println!("note: {p}");
    }
    if !found.is_empty() {
        println!("\nUse in a profile:  kind = \"<kind>\"  serial = \"<serial>\"   (or --device/--serial)");
    }
}

fn run(cli: Cli) -> Result<()> {
    if cli.list_devices {
        list_devices();
        return Ok(());
    }
    if cli.check_update || cli.update {
        return self_update(cli.update);
    }
    if cli.udev_rules {
        print!("{}", update::desktop::UDEV_RULES);
        return Ok(());
    }
    if cli.install_desktop || cli.uninstall_desktop {
        let done = if cli.install_desktop {
            update::desktop::install()?
        } else {
            update::desktop::uninstall()?
        };
        for d in done {
            println!("{d}");
        }
        return Ok(());
    }
    if !cli.headless && !cli.print_profile {
        return run_gui(&cli);
    }
    let profile = build_profile(&cli)?;
    if cli.print_profile {
        print!("{}", profile.to_toml());
        return Ok(());
    }
    run_headless(&cli, profile)
}

/// Windows: the binary is a console program (so the CLI works in a terminal). When the GUI is
/// started from the Start menu or Explorer, the console window belongs to us alone: release it
/// so no empty terminal stays open next to the GUI. Started from a terminal, keep it (logs).
#[cfg(windows)]
fn detach_console_if_own() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut pids = [0u32; 2];
    // SAFETY: plain Win32 calls with a valid buffer.
    unsafe {
        if GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) == 1 {
            FreeConsole();
        }
    }
}

fn run_gui(cli: &Cli) -> Result<()> {
    #[cfg(windows)]
    detach_console_if_own();
    // With -c or one-off flags the GUI opens those devices; otherwise it starts empty.
    let one_off = cli.device.is_some() || cli.input.is_some();
    let initial = if cli.config.is_some() || one_off {
        let profile = build_profile(cli)?;
        let name = match &cli.config {
            Some(c)
                if !c.contains('/')
                    && !c.contains(std::path::MAIN_SEPARATOR)
                    && !c.ends_with(".toml") =>
            {
                c.clone()
            }
            Some(c) => std::path::Path::new(c)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "default".into()),
            None => "default".into(),
        };
        Some(gui::InitialProfile { name, profile })
    } else {
        None
    };
    gui::run(initial)
}

fn run_headless(cli: &Cli, mut profile: Profile) -> Result<()> {
    let signals = install_signal_handlers()?;
    loop {
        let stop = Arc::new(AtomicBool::new(false));
        let mut engine = engine::Engine::new(&profile)?;
        engine.set_wait_for_client(cli.wait_client);
        let running = engine.start(stop.clone(), None)?;

        // Supervise: shutdown, reload, or all sources finished.
        let mut reload = false;
        while !running.all_finished() {
            if signals.shutdown.load(Ordering::Relaxed) {
                break;
            }
            if signals.reload.swap(false, Ordering::Relaxed) {
                if cli.config.is_none() {
                    tracing::warn!("SIGHUP ignored: no profile to reload (started without -c)");
                    continue;
                }
                match build_profile(cli) {
                    Ok(p) => {
                        tracing::info!("SIGHUP: reloading profile");
                        profile = p;
                        reload = true;
                        break;
                    }
                    Err(e) => tracing::error!(
                        "SIGHUP: profile has errors, keeping the running one: {e:#}"
                    ),
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // TX (P3) must be stopped before anything else; the runners do that on stop.
        running.stop();
        let stats = running.join()?;
        let total: u64 = stats
            .iter()
            .flat_map(|s| s.channels.iter().map(|c| c.1))
            .sum();
        if reload {
            tracing::info!(frames = total, "restarting with the reloaded profile");
            // Give the OS a moment to release the USB device and TCP ports.
            std::thread::sleep(Duration::from_millis(300));
            continue;
        }
        if signals.shutdown.load(Ordering::Relaxed) {
            tracing::info!(frames = total, "stopped by signal");
        } else {
            tracing::info!(frames = total, "all sources finished");
        }
        return Ok(());
    }
}
