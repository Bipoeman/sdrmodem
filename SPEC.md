# SDR Packet Modem — Specification (draft v0.1)

Project name: **sdrmodem**.
License: **GPL-3.0-or-later**. Platforms: Linux x86_64 (primary), Linux aarch64 (Raspberry Pi 4, ≥4 GB),
macOS Apple Silicon, Windows x86_64.

## 1. Purpose

A native, cross-platform software TNC that talks **directly to SDR hardware** (no audio pipe),
demodulates and modulates amateur packet modes, and exposes each channel as a **KISS TCP** port —
with a GUI for tuning, configuration and spectrum, and a headless mode for unattended use.

Prior-art gap (see survey): Dire Wolf / QtSoundModem are audio-only; SDRangel only does
AFSK1200/G3RUH9600 with UDP output; gr-satellites needs GNU Radio; nothing combines direct SDR
I/O + SoundModem-class modes + KISS TNC + Pluto TX + native spectrum GUI.

## 2. Hardware

| Device | Direction | Access (v1) | Notes |
|---|---|---|---|
| Airspy (R2 / Mini) | RX | libairspy | LNA/Mixer/VGA gains, linearity/sensitivity presets, bias-tee, packing |
| RTL-SDR | RX | librtlsdr | tuner gain/AGC, ppm, bias-tee, direct sampling, offset tuning |
| Pluto clone (Zynq-7010 + AD9363) | RX + TX, full duplex | libiio | up to S-band; TX attenuation; USB (libiio usb/ip backend) |
| Anything else | RX/TX | SoapySDR (optional feature) | fallback only |
| File | RX (and TX-to-file) | built-in | IQ: cu8, cs8, cs16, cf32 (+ SigMF meta); audio: WAV |

USB only in v1. Network sources (rtl_tcp, SpyServer, SoapyRemote) were added after v1 (0.1.7).
Multiple devices may run simultaneously (one tab each).

## 3. Modes

Modes are a combination of **modulation × baud × framing**, selected per channel and
**independently for RX and TX**.

### 3.1 Modulations

| Family | Variants | Baud | Domain |
|---|---|---|---|
| AFSK | Bell 202 (1200/2200), V.23, HF 300 (200 Hz shift), 2400 | 300, 600, 1200, 2400 | audio after FM demod |
| FSK (G3RUH/K9NG) | 2-level, baseband FSK via FM discriminator, scrambled | 4800, 9600, 19200 | FM demod |
| GFSK / GMSK | BT selectable (0.3/0.5) | 1200 – 19200 | FM demod (RX) / direct IQ (TX) |
| SX127x / RFM9x FSK | 2-FSK / GFSK, configurable deviation, carrier-offset tolerant | 100 – 300 000 bit/s | FM demod |
| Audio-PSK (SoundModem-compatible) | BPSK, QPSK on an audio sub-carrier through an FM radio | BPSK 300–2400, QPSK 2400–4800 | audio after FM demod |
| RF-PSK | BPSK, QPSK directly on the carrier (satellites, S-band), RRC shaped, optional differential coding | user-selectable (presets 1200, 2400, 4800, 9600, …) | complex baseband |

Not supported: 4FSK. 8PSK: later or never.

### 3.2 Framing / FEC

- **AX.25** over HDLC with NRZI; G3RUH scrambler on/off.
- **FX.25** (Reed-Solomon wrapped AX.25) — RX and TX.
- **IL2P** — RX and TX (UZ7HO/Dire Wolf compatible).
- **SX127x packet engine** (dedicated `sx127x` mode): preamble, 1–8-byte sync word,
  variable (length byte) or fixed length, optional address byte, CRC-16 CCITT/IBM, PN9
  whitening. The payload (address included) is delivered as an opaque KISS frame.
- **Raw sync-word frames** for non-AX.25 satellites: configurable sync word, length, CRC,
  scrambler, and (later phase) CCSDS convolutional + RS FEC. Delivered as opaque KISS frames.
- Frames failing CRC/FEC are **dropped**.
- Bit-error recovery (Dire Wolf "fix bits" / SDRangel-style Chase) — optional, off by default.

### 3.3 Reference compatibility

UZ7HO SoundModem / QtSoundModem is the interoperability reference for AFSK, Audio-PSK, FX.25, IL2P.
Dire Wolf is the reference for AFSK/G3RUH demod performance (target: match or beat it on the
WA8LMF TNC test recordings). gr-satellites is the reference for satellite framings.

## 4. Channels & DSP behaviour

- A device tab has **N channels** inside the SDR's captured bandwidth, each with its own frequency
  offset, bandwidth, RX mode, TX mode, KISS port.
- Optional **multiple decoders per channel** (Dire Wolf style: different filter/slicer settings,
  results de-duplicated).
- Frequency tracking/AFC per channel (handles drift and residual Doppler). Doppler correction
  itself comes from an external tracker (Gpredict) via the rigctld server (§6).
- Per-channel metrics: signal level, SNR estimate, frequency offset, DCD, packets OK / dropped.

## 5. Transmit

- Device must be TX-capable (Pluto clone; Soapy devices that report TX).
- Per-channel TX: frequency (may differ from RX — e.g. satellite uplink), mode, baud, power/attenuation.
- **Half-duplex**: TNC-style channel access — TXDELAY, TXTAIL, PERSIST, SLOTTIME, using channel DCD.
  Parameters settable from config and via KISS commands.
- **Full-duplex**: transmit immediately while receiving (satellite operation).
- **Safety**: TX disabled by default per tab (explicit arm), maximum TX duration watchdog,
  TX indicator always visible, TX refused if TX frequency is outside configured allowed ranges.

## 6. Outputs & interfaces

- **KISS over TCP**, one port per channel, configured per tab (default first port 8001,
  incrementing). Multiple simultaneous clients; RX frames broadcast to all clients; TX frames
  accepted from any client into that channel's TX queue. KISS parameter commands honoured.
- **No stdout output** (decided): data leaves only via KISS TCP.
- Packet log in GUI (decoded AX.25 shown TNC2 style, raw/hex view), optional log file.
- Demodulated audio to speakers (per selected channel).
- **rigctld-compatible server** (Gpredict Doppler control), one port per channel (default 4532+),
  configured per tab:
  - `F`/`f` → channel RX frequency; `I`/`i` split and VFO Main/Sub ("Duplex TRX") → channel TX
    frequency. Mode/PTT/other commands are answered but change nothing.
  - Binds to localhost by default; network bind must be enabled explicitly (protocol has no auth).
  - TX allowed-range checks still apply; TX frequency changes are deferred to frame boundaries.
  - Applied as digital channel shifts; hardware retunes only if the channel leaves the captured band.
  - GUI shows a "tracked by rigctld" badge; manual GUI tuning is read back by Gpredict as an offset.
- Next version (out of v1): AGWPE server, KISS over virtual serial (pty / com0com), network SDR sources.

## 7. User interface (native, Rust + egui)

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ [ Airspy R2 ● ] [ RTL-SDR ● ] [ Pluto ● TX ] [ + ]                ← device tabs │
├───────────────┬──────────────────────────────────────────────────────────────┤
│ SIDEBAR       │  Spectrum  (click-to-tune, drag channel edges)                │
│ ▸ Device      │──────────────────────────────────────────────────────────────│
│   freq, rate, │  Waterfall                                                    │
│   gains, ppm, │                                                               │
│   bias-tee    │──────────────────────────────────────────────────────────────│
│ ▸ Channels    │  [RX|TX] ← selector button   │ Constellation │ Eye │ Level    │
│   ch1 APRS    │  (RX and TX scopes side by side when both shown)             │
│   ch2 ISS     │──────────────────────────────────────────────────────────────│
│ ▸ Modem/Mode  │  Packet log (per tab, filterable by channel)                  │
│ ▸ KISS ports  │                                                               │
│ ▸ TX / safety │                                                               │
└───────────────┴──────────────────────────────────────────────────────────────┘
```

- **Top tabs**: one tab = one SDR device (Chrome-like: add, close, reorder).
- **Left sidebar**: configuration for the active tab (SDR++-style collapsible sections).
- **RX/TX selector**: small button that pops a sub-selector; oscilloscope-channel semantics —
  click to select which is shown/edited, **double-click to enable/disable (TX only)**, hover
  tooltips explain state. When both RX and TX are visible their scopes render side by side.
- Displays: spectrum + waterfall (GPU), constellation (PSK), eye diagram, level/SNR meter,
  packet log, audio out.

## 8. Run modes & configuration

- One binary. `sdrmodem` → GUI. `sdrmodem --headless -c <profile>` → no GUI.
- No GUI-to-headless remote control in v1 (TODO, future: GUI attaches to a running headless
  instance). The core stays GUI-independent so it can be added. rigctld is the only v1 network control.
- Config: TOML. Holds devices (tabs), channels, modes, KISS ports, TX settings.
  GUI saves to it; headless runs it.
- Headless extras: `--list-devices`; CLI flags override profile values; one-off runs without a
  profile (`--device airspy --freq 144.39M --mode afsk1200 --kiss-port 8001`).
- **Service operation**: clean shutdown on SIGTERM/Ctrl-C (TX stopped first), SIGHUP reloads the
  profile, logs to stderr/journald or `--log-file`, example systemd unit shipped in `packaging/`.
- Path resolution: a **bare name** (`aprs`) resolves to `<config_dir>/profiles/aprs.toml`;
  anything containing a path separator or `.toml` is used as given.
  `<config_dir>` = `~/.config/sdrmodem` (Linux), `~/Library/Application Support/sdrmodem` (macOS),
  `%APPDATA%\sdrmodem` (Windows).

## 9. Packaging

Bare minimum: GitHub release archives with a prebuilt binary per platform.
Linux uses system libs (librtlsdr, libairspy, libiio); macOS/Windows archives bundle them.
Windows users install WinUSB via Zadig for RTL/Airspy.

## 10. Non-functional targets

- Pi 4: Airspy at 2.5 MSPS (or RTL 2.4 MSPS) with 4 AFSK/G3RUH channels + GUI at ≤ 70 % total CPU.
- x86: Airspy at 10 MSPS with 8 channels comfortably.
- Spectrum/waterfall ≥ 30 fps without dropping samples; sample drops are counted and shown.
- KISS latency from end-of-frame to TCP send < 50 ms.

## 11. Phasing

Detailed per-phase checklist: [TODO.md](TODO.md).

| Phase | Content |
|---|---|
| P0 | Workspace, DSP core, file input, AFSK1200 RX → AX.25 → KISS TCP, headless CLI, test vectors |
| P1 | Airspy + RTL live input, egui shell: tabs, sidebar, spectrum, waterfall, click-to-tune, packet log, audio out, TOML save/load |
| P2 | G3RUH 4800/9600/19200, GFSK/GMSK, FX.25, IL2P, multi-channel, multi-decoder, AFC |
| P3 | Pluto clone via libiio, modulators for P0–P2 modes, half/full duplex, CSMA, TX UI + safety, rigctld server |
| P4 | Audio-PSK (SoundModem-compatible) and RF-PSK BPSK/QPSK RX+TX, constellation + eye |
| P5 | Raw sync-word sat frames, CCSDS FEC |
| Next | AGWPE, KISS virtual serial, network SDR sources |
| Future ideas | GUI attaching to a running headless instance (remote control), built-in TLE/SGP4 Doppler tracking, pass scheduling, rotator control (rotctld) |

## 12. Open questions

1. Exact SoundModem Audio-PSK waveform (carrier, shaping, differential encoding) must be derived
   from QtSoundModem source/behaviour — interop risk until verified against real SoundModem.
