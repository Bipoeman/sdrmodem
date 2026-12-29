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

- [x] Device sources + `DeviceControl` with data-driven parameter descriptors (`ParamDesc`)
- [x] Airspy backend (libairspy, loaded at runtime): sample rates, LNA/Mixer/VGA gains, linearity/sensitivity presets, bias-tee, packing — *untested on hardware*
- [x] RTL-SDR backend (librtlsdr, loaded at runtime): rate, tuner gain/AGC, RTL AGC, ppm, bias-tee, direct sampling, offset tuning — *untested on hardware*
- [ ] SoapySDR fallback backend (cargo feature)
- [x] `--list-devices`, `--serial`/`--index`, `--set key=value`
- [ ] DSP profiling on Pi 4 at 2.4 MSPS. x86 baseline after P2 optimisations: 4 AFSK channels at 2.38 MSPS ≈ 8 % of one core (NCO 2.7 ns + decimator 4.7 ns per sample per channel)
- [x] Capture thread → SPSC ring buffer, overrun counter surfaced in UI/logs
- [x] Engine command/event interface (`EngineCmd` / `EngineEvent`) — GUI uses only this
- [x] egui app shell: Chrome-like top tabs (1 tab = 1 SDR; add/close/drag-reorder), RX/TX selector (TX greyed until P3)
- [x] Left sidebar: per-device config generated from `ParamDesc`, collapsible sections (SDR++-style)
- [x] Spectrum (FFT, window, averaging, auto range) + GPU ring-texture waterfall (25 fps spectrum, UI repaint 30 fps)
- [x] Click-to-tune, drag channel bands, Ctrl+click recentre, channel markers on spectrum
- [x] Packet log panel (TNC2 + raw/hex, filter by channel), optional log file
- [x] Per-channel metrics: level, DCD, ok/bad counts, KISS clients
- [ ] SNR and frequency-offset readouts (with AFC in P2)
- [x] Demodulated audio out (cpal), per selected channel
- [x] Save/load profile from GUI (TOML, bare names in the config dir)
- [x] Service operation: SIGTERM/Ctrl-C clean shutdown, SIGHUP reload, `--log-file`, journald-friendly logs
- [x] Example systemd unit in `packaging/` (`sdrmodem@<profile>.service`)
- [x] CI release workflow: Linux x86_64, Linux aarch64, macOS Apple Silicon, Windows x86_64
- [x] Bundle librtlsdr / libairspy / libiio in all packages (built from pinned sources; Windows via MSYS2), loaded before system copies; CI smoke test that the bundle loads
- [x] macOS: install names of bundled dylibs rewritten to `@loader_path` (no Homebrew needed)
- [x] Windows installer ships Zadig (WinUSB driver); Linux `install.sh --system` installs a udev rule
- [ ] Test the bundled packages on clean machines (Windows, macOS, another Linux distribution)
- [x] Linux AppImage (x86_64, aarch64; pinned appimagetool 1.9.1 / type2 runtime 20251108), `--install-desktop`, `--udev-rules`; CI smoke test inside the AppImage
- [x] macOS `.dmg` (drag to Applications; CI mounts it and runs the app)
- [x] Self-update from GitHub Releases (AppImage in place, macOS app swap, Windows silent installer + relaunch), checked against `SHA256SUMS`; GUI notice + Help menu, `--check-update` / `--update`. Verified: AppImage update and bad-checksum refusal against a local fake release. **Not yet verified:** macOS and Windows update paths on real machines, the GUI update window on screen
- [x] Release notes from `CHANGELOG.md` (release body; `release-notes.yml` keeps published releases in step)
- [ ] macOS: notarize (needs an Apple Developer ID); Windows: code-sign the installer
- [ ] Signed updates (e.g. minisign key in CI secrets) so a compromised release can't push an update
- [ ] GUI: file picker dialog (currently a path text field)
- [ ] Pi 4 performance check against SPEC §10 targets
- **Done when:** live APRS from Airspy and RTL-SDR decoded in the GUI and over KISS; headless runs as a service.
  Status: everything verified with recordings (GUI, KISS, service signals); **live hardware test pending** (no SDR attached during development).

### P2 — More RX modes, multi-channel

- [x] Dedicated `sx127x` mode (Semtech SX127x / RFM9x FSK packet engine): 2-FSK/GFSK demod with
      carrier-offset tracking, sync word, variable/fixed length, address byte, CRC CCITT/IBM,
      PN9 whitening; profile `[device.channel.sx127x]`, CLI `--mode sx127x --sx key=value`, GUI editor
- [x] SX127x: verified against a real SX1278 both ways (`firmware/sx1278-test/tools/interop.py`).
      Findings: whitening is the CC1101 PN9 byte bit-reversed; with the IBM CRC the chip whitens TX
      with LFSR bits 8..1 ("alternate") but de-whitens RX with the plain sequence; a receiving chip
      needs ~4 ms of preamble between back-to-back packets.
- [ ] SX127x: Manchester encoding, preamble-polarity, CRC-off length-byte sanity checks
- [x] SX127x: TX (P3), verified with a real SX1278 receiving
- [ ] SX127x: FSK demod loses bit sync on long runs of identical bits (e.g. 30 unwhitened zero bytes at 4800 bit/s); the chip copes
- [x] LoRa RX + TX (`mode = "lora"`): SF6–12, 7.8–500 kHz, CR 4/5–4/8, implicit header, CRC, LDRO, IQ invert,
      sync word; clock-drift prediction from the carrier offset; 130/130 packets with a real SX1278 both ways
- [ ] LoRa: SX126x SF5 and its different sync/preamble; channel activity detection; carrier offsets beyond ±BW/4
      (a wider search at narrow bandwidths); soft-decision Hamming decoding for ~1 dB more sensitivity
- [x] Multi-channel per device; channel decimator picks smooth factors (2.4 MSPS was ×109 prime → one 2171-tap stage; now 12×9, 3× faster) and FIR inner loop unrolled (AFSK demod 35× → 106× realtime)
- [x] Per-channel KISS TCP port configured per tab
- [x] Parallel decoders per channel (HDLC + FX.25 + IL2P) with de-duplication
- [ ] Multiple slicers / demodulator variants per channel (Dire Wolf "+" style)
- [x] Carrier-offset measurement per FM channel
- [x] AFC: steer the channel NCO from the measured offset (`afc = true`, `afc_range`; CLI `--afc`; GUI checkbox)
- [x] AFSK variants: 300 baud HF (via USB front end), V.23
- [ ] AFSK 600 / 2400 (need a reference for the tone plan SoundModem uses)
- [x] G3RUH/K9NG FSK 4800 / 9600 / 19200 (scrambler, clock recovery) — matches Dire Wolf on gen_packets references
- [x] GFSK / GMSK RX (`mode = "gmsk"`, configurable baud/deviation/scrambler)
- [x] Real satellite recordings (gr-satellites collection, `scripts/fetch-sat-recordings.sh`): US01 and IRAZU 9600 AX.25/G3RUH decode in g3ruh9600 and gmsk modes
- [x] FX.25 RX (Reed-Solomon, correlation tags) — interoperates with Dire Wolf
- [x] IL2P RX (both polarities, header types 0/1) — interoperates with Dire Wolf
- [ ] Optional bit-error recovery (fix-bits / Chase), off by default
- [x] Eye diagram scope (selected channel, GUI sidebar → Scope)
- [x] Loopback test harness: AWGN + 1.2 kHz carrier + 50 ppm clock offset, PER vs Eb/N0 floors in CI (`--test per`)
- [ ] Sensitivity: limiter-discriminator GMSK/G3RUH need ~18–20 dB Eb/N0 for 50 % PER vs ~12–13 dB theoretical → coherent / matched-filter GMSK demodulator
- [x] Reference recordings via `scripts/gen-reference.sh` (Dire Wolf gen_packets) + `atest` baselines; regression test `--test genref`
- **Done when:** APRS 1200 + 9600 packet + a GMSK satellite recording decode simultaneously in one tab.
  ✅ Done: `--test combined` FM-modulates the AFSK 1200 and G3RUH 9600 references and the real IRAZU recording onto three carriers in one IQ stream; one device with three channels decodes 12/12, 60/66 (noise-ramp reference), 1/1.

### P3 — Transmit + Gpredict control

- [x] Pluto clone backend (libiio, loaded at runtime): RX + TX, full duplex, TX attenuation, RX gain/AGC, RF bandwidth, 70 MHz–6 GHz, TX LO powered down when idle, TX LO follows channel TX frequency (100 kHz IF) — verified on a Pluto Rev.B clone (AD9364, fw v0.38) over ip:: RX 5/5, TX 5/5 (Airspy), Dire Wolf decodes the on-air recording 5/5
- [x] Pluto TX: each transmission preloaded as one cyclic DMA buffer (block streaming underflowed over the network link: 0.3–6 ms gaps); >8 M samples falls back to streaming
- [x] Pluto discovery over the network (libiio usb:ip scan) + hint when a USB Pluto is not accessible (udev rule)
- [x] Sample-rate change while running on TX-capable devices (TX worker's sink is swapped) — verified on the Pluto: 2.4→1.2 MS/s, then RX 3/3 and TX decoded by the Airspy
- [ ] Pluto over ip: each transmission's upload (~0.5 s for a 0.65 s packet at 2.4 MS/s) costs ~15 ms of RX samples (full duplex); over usb: or at a lower rate this is smaller
- [x] Modulators for all P0–P2 modes (AFSK incl. HF USB, G3RUH FSK, GFSK/GMSK, SX127x) → audio or FM/SSB IQ
- [x] Framers: AX.25/HDLC (TXDELAY flags, TXTAIL), FX.25 TX, IL2P TX, SX127x — Dire Wolf decodes 80/80 (`--test interop`)
- [x] Independent RX and TX mode/baud per channel (`[device.channel.tx] mode`)
- [x] Per-channel TX frequency (`tx_freq`, CLI `--tx-freq`, rigctld `I`/VFO Sub) — stored; used by TX path
- [x] KISS TX path: frames from any client into the channel TX queue
- [x] Half-duplex channel access: DCD, PERSIST, SLOTTIME, TXDELAY, TXTAIL (config + KISS commands)
- [x] Full-duplex mode (satellite)
- [x] TX safety (engine): per-tab arm (off by default), max-TX watchdog, allowed ranges (none = refuse), TX status for indicator
- [x] TX safety (GUI): always-visible TX indicator (TX off / TX ARMED / ON AIR), arm by double-clicking the indicator or the TX pane's Arm button; GUI tabs always start disarmed
- [x] RX/TX selector button: popup sub-selector, click = select view (arming moved to the TX indicator: a click inside a menu closes it, so a double-click there never worked), hover tooltips; TX pane opens beside the spectrum like a split editor (resizable), beacon sender
- [ ] TX scope (modulated waveform of the last transmission)
- [x] rigctld-compatible server per channel (`rigctl_port`, CLI `--rigctl-port`, GUI toggle; GUI suggests 4532+)
  - [x] `F`/`f` → RX frequency; `I`/`i` split + VFO Main/Sub ("Duplex TRX") → TX frequency
  - [x] Other commands (mode, PTT, `\dump_state`, `\chk_vfo`, …) answered, no effect
  - [ ] Verify `\dump_state` against Hamlib's `rigctl -m 2` (needs libhamlib-utils) and Gpredict
  - [x] Localhost bind by default; explicit opt-in for network bind (`rigctl_bind`)
  - [x] Applied as digital shift; hardware retune only when channel leaves captured band
  - [x] TX frequency changes deferred to frame boundary; allowed-range checks enforced
  - [x] "Tracked by rigctld" badge in GUI
- [x] TX-to-file sink (`tx_file`: .wav audio or .cf32 IQ) — KISS → TX → WAV → Dire Wolf end-to-end test
- [x] Interop: sdrmodem TX → Dire Wolf decodes 80/80 (AFSK 1200/300, G3RUH 4800/9600, FX.25, IL2P)
- [ ] Interop with SoundModem / a hardware TNC; Gpredict + Hamlib `rigctl` against the rigctld server
- **Done when:** a Pluto-clone transmission is decoded by Dire Wolf, and Gpredict tunes RX/TX during a pass.
  Status: ✅ Pluto part done (2026-12-19: on-air AFSK from the Pluto clone decoded by Dire Wolf 5/5 and by sdrmodem + Airspy 5/5). **Pending your hardware:** Gpredict pass.

### P4 — PSK

- [x] Costas loop, RRC filters, Gardner clock recovery (cubic interpolation), FLL, squelch-gated loops
- [x] Audio-PSK: Dire Wolf-compatible QPSK 2400 (V.26B, 1800 Hz) RX + TX — RX 86 vs Dire Wolf 81 on its reference; Dire Wolf decodes our TX 10/10
- [ ] Audio-PSK SoundModem modes: BPSK 300–2400, QPSK 3600/4800 (need SoundModem's tone plan)
- [ ] Derive and document exact SoundModem PSK waveform; verify against real SoundModem
- [x] RF-PSK BPSK (coherent or differential detection) + differential QPSK, user-selectable baud — RX + TX; real PicSat / GR01 / KR01 BPSK 1200 recordings decode
- [x] PSK: coarse carrier acquisition (FFT of the M-th power over ±freq_tolerance), AFC for PSK (verified live: Pico/Si5351 BPSK 1.5 kHz off)
- [x] Constellation scope (GUI Scope panel switches to I/Q scatter for PSK channels)
- [x] IL2P/FX.25 over PSK modes (TX→RX loopback for all framings; differential BPSK re-integrates bits for IL2P)
- **Done when:** QPSK 2400 interoperates with SoundModem both ways; RF-BPSK satellite recording decodes.
  Status: RF-BPSK satellite recordings decode ✅; QPSK 2400 interoperates with **Dire Wolf** both ways ✅; SoundModem check pending (needs a SoundModem reference recording or an install).

### P5 — Satellite framing

- [x] Raw sync-word frames: SX127x engine (sync word, fixed/variable length, CRC, PN9) and GomSpace AX100 mode 5 (RS) / mode 6 (ASM+Golay) → opaque KISS frames (`framing = "ax100_rs" | "ax100_asm"`)
- [x] CCSDS Reed-Solomon (255,223, conventional basis), CCSDS randomizer, Golay (24,12)
- [x] CCSDS convolutional (K=7 r=1/2 soft Viterbi, CCSDS / NASA-DSN), dual-basis RS, interleaving, differential precoding → `framing = "ccsds_concat"`; TRISAT (5), BY70-1 (3), KS-1Q (1) decode
- [ ] AX100 Viterbi flag (VZLUSAT-2), other gr-satellites framings (Mobitex, AO-40 FEC, NGHam, …)
- [x] Satellite recording test set (gr-satellites recordings, `scripts/fetch-sat-recordings.sh`): 15 satellites
- **Done when:** at least two non-AX.25 satellites decode from recordings.
  ✅ Done: 13 non-AX.25 satellites decode — 10 AX100 (TY-2, FACSAT-1, AISTECHSAT-3, 1KUNS-PF, Delphini-1, SPOOQY-1, InnoSat-2, CA03, TW-1C, GOMX-3) + 3 CCSDS concatenated (TRISAT, BY70-1, KS-1Q) — `--test combined`.

---

## Next version (after v1)

- [ ] AGWPE server
- [ ] KISS over virtual serial port (pty on Linux/macOS, com0com on Windows)
- [x] Network SDR sources: rtl_tcp, SpyServer, SoapySDR / SoapyRemote (RX; Soapy TX for devices with TX channels)
- [ ] Network SDRs: test against real remote hardware (rtl_tcp on a Pi, a SpyServer, SoapyRemote); Soapy TX on air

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
