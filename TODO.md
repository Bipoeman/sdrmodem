# TODO — Feature checklist

Source of truth for scope: [SPEC.md](SPEC.md). Design: [ARCHITECTURE.md](ARCHITECTURE.md).
Tick items as they land. Each phase ends with its **Done when** criteria met.

---

## v1

### P0 — Foundation (headless, file input, AFSK 1200)

- [x] Cargo workspace skeleton (`dsp`, `modem`, `framing`, `device`, `engine`, `kiss`, `rigctl`, `config`, `gui`, `app`)
- [x] GPL-3.0-or-later LICENSE, README, CI (build + test on Linux x86_64)
- [x] DSP core: FIR design (windowed sinc, Kaiser, RRC), multi-stage decimator, polyphase interpolator, NCO, FM discriminator, AGC, DC blocker
- [x] File source: IQ (cu8, cs8, cs16, cf32), WAV + FLAC audio, SigMF metadata
- [x] AFSK 1200 (Bell 202) demodulator + clock recovery + bit slicer
- [x] HDLC deframer (NRZI, bit-unstuffing, flags), CRC-16/X.25, drop bad frames
- [x] AX.25 frame parsing (addresses, control, PID, info) + TNC2 text formatting for logs
- [x] KISS codec (FEND/FESC escaping, port nibble, data + parameter commands)
- [x] KISS TCP server per channel, multi-client broadcast (default port 8001)
- [x] Config: TOML schema, defaults, bare-name profile resolution per OS config dir
- [x] CLI: `--headless -c <profile>`, one-off flags (`--device file --input … --mode afsk1200 --kiss-port …`)
- [x] Test data: WA8LMF TNC test tracks fetch script + expected packet counts
- [x] Headless smoke test: file → KISS TCP client receives frames
- **Done when:** WA8LMF track 1 decodes within reach of Dire Wolf's count, frames arrive over KISS TCP.
  ✅ Done: track 1 = 1001 vs Dire Wolf 1005 (track 2: 975 vs 982); smoke test passes. See testdata/README.md.

### P1 — Live SDR + GUI shell

- [ ] `Device` trait with data-driven parameter descriptors (`ParamDesc`)
- [ ] Airspy backend (libairspy): sample rates, LNA/Mixer/VGA gains, linearity/sensitivity presets, bias-tee, packing
- [ ] RTL-SDR backend (librtlsdr): rate, tuner gain/AGC, ppm, bias-tee, direct sampling, offset tuning
- [ ] SoapySDR fallback backend (cargo feature)
- [ ] `--list-devices`
- [ ] DSP profiling on Pi 4 at 2.4 MSPS (AFSK prefilter is ~10 symbols long; consider decimating audio before the demod)
- [ ] Capture thread → SPSC ring buffer, overrun counter surfaced in UI/logs
- [ ] Engine command/event interface (`EngineCmd` / `EngineEvent`) — GUI uses only this
- [ ] egui app shell: Chrome-like top tabs (1 tab = 1 SDR; add/close/reorder)
- [ ] Left sidebar: per-device config generated from `ParamDesc`, collapsible sections (SDR++-style)
- [ ] Spectrum (FFT, window, averaging) + GPU waterfall, ≥ 30 fps
- [ ] Click-to-tune, drag channel edges, channel markers on spectrum
- [ ] Packet log panel (TNC2 + raw/hex, filter by channel), optional log file
- [ ] Level / SNR meter, per-channel metrics (level, SNR, freq offset, DCD, ok/dropped counts)
- [ ] Demodulated audio out (cpal), per selected channel
- [ ] Save/load profile from GUI (TOML)
- [ ] Service operation: SIGTERM/Ctrl-C clean shutdown, SIGHUP reload, `--log-file`, journald-friendly logs
- [ ] Example systemd unit in `packaging/`
- [ ] CI release archives: Linux x86_64, Linux aarch64, macOS Apple Silicon, Windows x86_64 (bundled native libs)
- [ ] Pi 4 performance check against SPEC §10 targets
- **Done when:** live APRS from Airspy and RTL-SDR decoded in the GUI and over KISS; headless runs as a service.

### P2 — More RX modes, multi-channel

- [ ] Multi-channel per device (frequency-translating decimating channelizer)
- [ ] Per-channel KISS TCP port configured per tab
- [ ] Multiple decoders per channel + de-duplication
- [ ] AFC / frequency tracking per channel
- [ ] AFSK variants: 300 (HF), 600, 2400, V.23
- [ ] G3RUH/K9NG FSK 4800 / 9600 / 19200 (scrambler, clock recovery)
- [ ] GFSK / GMSK RX (BT 0.3 / 0.5), 1200–19200
- [ ] FX.25 RX (Reed-Solomon, correlation tags)
- [ ] IL2P RX
- [ ] Optional bit-error recovery (fix-bits / Chase), off by default
- [ ] Eye diagram scope
- [ ] Loopback test harness: channel model (AWGN, freq/clock offset) + PER vs Eb/N0 regression in CI
- [ ] 9600 G3RUH golden recordings + expected counts
- **Done when:** APRS 1200 + 9600 packet + a GMSK satellite recording decode simultaneously in one tab.

### P3 — Transmit + Gpredict control

- [ ] Pluto clone backend (libiio): RX + TX, full duplex, TX attenuation, up to S-band
- [ ] Modulators for all P0–P2 modes (AFSK, G3RUH FSK, GFSK/GMSK)
- [ ] Framers: AX.25/HDLC (TXDELAY flags, TXTAIL), FX.25 TX, IL2P TX
- [ ] Independent RX and TX mode/baud per channel
- [ ] Per-channel TX frequency (may differ from RX)
- [ ] KISS TX path: frames from any client into the channel TX queue
- [ ] Half-duplex channel access: DCD, PERSIST, SLOTTIME, TXDELAY, TXTAIL (config + KISS commands)
- [ ] Full-duplex mode (satellite)
- [ ] TX safety: per-tab arm (off by default), max-TX watchdog, allowed frequency ranges, always-visible TX indicator
- [ ] RX/TX selector button: popup sub-selector, click = select, double-click = enable/disable TX, hover tooltips, RX/TX scopes side by side
- [ ] rigctld-compatible server, one port per channel (default 4532+)
  - [ ] `F`/`f` → RX frequency; `I`/`i` split + VFO Main/Sub ("Duplex TRX") → TX frequency
  - [ ] Other commands (mode, PTT, `\dump_state`, `\chk_vfo`, …) answered, no effect
  - [ ] Localhost bind by default; explicit opt-in for network bind
  - [ ] Applied as digital shift; hardware retune only when channel leaves captured band
  - [ ] TX frequency changes deferred to frame boundary; allowed-range checks enforced
  - [ ] "Tracked by rigctld" badge in GUI
- [ ] TX-to-file sink (for testing without RF)
- [ ] Interop tests: sdrmodem TX ⇄ Dire Wolf / SoundModem / hardware TNC; Gpredict + `rigctl` client
- **Done when:** a Pluto-clone transmission is decoded by Dire Wolf, and Gpredict tunes RX/TX during a pass.

### P4 — PSK

- [ ] Costas loop, RRC filters, Gardner / M&M clock recovery
- [ ] Audio-PSK (SoundModem-compatible) BPSK 300–2400, QPSK 2400–4800 — RX + TX
- [ ] Derive and document exact SoundModem PSK waveform; verify against real SoundModem
- [ ] RF-PSK BPSK + QPSK, user-selectable baud, optional differential coding — RX + TX
- [ ] Constellation scope
- [ ] IL2P/FX.25 over PSK modes
- **Done when:** QPSK 2400 interoperates with SoundModem both ways; RF-BPSK satellite recording decodes.

### P5 — Satellite framing

- [ ] Raw sync-word frames: configurable sync word, length, CRC, scrambler → opaque KISS frames
- [ ] CCSDS FEC: convolutional (Viterbi) + Reed-Solomon
- [ ] Satellite recording test set (SatNOGS observations)
- **Done when:** at least two non-AX.25 satellites decode from recordings.

---

## Next version (after v1)

- [ ] AGWPE server
- [ ] KISS over virtual serial port (pty on Linux/macOS, com0com on Windows)
- [ ] Network SDR sources (rtl_tcp, SpyServer)

## Future (ideas, no timeline)

- [ ] GUI attaching to a running headless instance (`control/` crate over `EngineCmd`/`EngineEvent`)
- [ ] Built-in TLE/SGP4 Doppler tracking (QTH, CelesTrak auto-download)
- [ ] Pass scheduling + automatic actions at pass start (auto-TX needs extra safety confirmation)
- [ ] Antenna rotator control (rotctld)
- [ ] 8PSK
- [ ] Pure-Rust Airspy / RTL-SDR drivers (`rs_spy`, `rtl-sdr-rs`) to simplify packaging
- [ ] Packaging beyond release archives (Flatpak, AUR, Homebrew, Windows installer)

## Dropped (not planned)

- stdout output — KISS TCP only
- 4FSK
- macOS Intel

## Open questions

- [x] Project name: `sdrmodem` (decided)
