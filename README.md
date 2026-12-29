# sdrmodem

A native, cross-platform SDR packet modem / TNC. It decodes (and later transmits) AFSK, G3RUH
FSK, GMSK and PSK packet modes directly from an SDR and serves frames over KISS TCP.
SoundModem-class modes, without a sound card in the middle.

- Scope and requirements: [SPEC.md](SPEC.md)
- Design: [ARCHITECTURE.md](ARCHITECTURE.md)
- Progress and roadmap: [TODO.md](TODO.md)

## Status

**P0 (headless foundation) is done.** The AFSK 1200 demodulator was tuned on the WA8LMF TNC
test CD and compared against Dire Wolf:

| Track | sdrmodem | Dire Wolf |
|---|---|---|
| 1 | 1001 | 1005 |
| 2 | 975 | 982 |

See [testdata/README.md](testdata/README.md) for all tracks.

**P1 (live SDR and GUI) is implemented. It still needs a test with real hardware.**

- **Live SDRs:** RTL-SDR and Airspy. librtlsdr and libairspy are loaded at runtime, so the binary
  starts even when they are missing.
- **GUI:**
  - Chrome-style tabs, one per SDR or file
  - a sidebar whose device settings are generated from each driver's parameter list
  - spectrum and waterfall
  - click or drag to tune channels
  - per-channel level, DCD and frame counts
  - packet log with TNC2/hex view and a log file
  - audio monitor
  - profiles saved to and loaded from the config dir; *Save as…* / *Open → From file…* to move a
    profile to another computer
  - each channel has a name (shown on its card, the spectrum and the packet list); right-click
    the card or its spectrum marker to rename it
- **Inputs:** WAV, FLAC, raw IQ (cu8, cs8, cs16, cf32) and SigMF recordings.
- **Output:** KISS over TCP, one port per channel (from 8001), with several clients per port.
- **Service operation:** SIGTERM shuts down cleanly, SIGHUP reloads the profile, `--log-file` writes
  logs to a file, and `packaging/` has a systemd unit.

**SX127x / RFM9x FSK packets** (`mode = "sx127x"`): 2-FSK/GFSK from 100 bit/s to 300 kbit/s,
sync word, variable or fixed length, address byte, CRC CCITT/IBM, PN9 whitening. The
defaults are the chip's power-on values. Example:

```
sdrmodem --headless --device rtlsdr --freq 433.92M --mode sx1278 \
         --sx bitrate=9600 --sx deviation=4800 --sx sync_word=2DD4 --sx whitening=true
```

Verified against a real SX1278 (Ra-02) in both directions: 11 settings from 1.2 to 100 kbit/s,
including IBM CRC, whitening, an address byte and 600-byte packets, 220/220 packets.

**LoRa** (`mode = "lora"`): receive and transmit SX127x-compatible LoRa: SF6–SF12, 7.8–500 kHz,
coding rate 4/5–4/8, explicit or implicit header, payload CRC, low-data-rate optimisation,
sync word (0x12 private, 0x34 LoRaWAN) and inverted IQ. Packets go to and from KISS as raw
payload bytes. The receiver measures each packet's carrier offset (up to ±BW/4) and predicts
the transmitter's clock drift from it, so long packets at high SF decode too. Example:

```
sdrmodem --headless --device pluto --center-freq 433.4M --freq 433.5M --mode lora \
         --lora sf=9 --lora bandwidth=125000
```

Verified against a real SX1278 in both directions (13 settings, 130/130 packets). Sensitivity is
at the chip's datasheet limits in simulation (SF7 −7.5 dB, SF9 −12.5 dB, SF12 −20 dB SNR) and within
about 1 dB of it on the chip's own signal. Not supported: LoRaWAN (MAC layer, encryption), channel
activity detection, frequency hopping and SF5 (SX126x). Transmit needs an IQ device (Pluto, or a file).

**P2 (more receive modes) is done.** The table compares decodes against Dire Wolf's own
reference recordings, made with its `gen_packets` tool:

| Mode | Notes | sdrmodem vs Dire Wolf |
|---|---|---|
| `afsk1200` | APRS / VHF packet | matches |
| `afsk300` | HF packet, upper sideband | ahead (73 vs 70) |
| `v23` | V.23 | ahead (79 vs 75) |
| `g3ruh4800`, `g3ruh9600`, `g3ruh19200` | 9600-style packet | identical |
| `gmsk` | satellites | decodes the real US01 and IRAZU recordings |
| `sx127x` | SX127x / RFM9x radios (FSK) | — (checked against a real SX1278) |
| `lora` | SX127x / RFM9x radios (LoRa) | — (checked against a real SX1278) |

- Every AX.25-family mode also decodes FX.25 and IL2P, with error correction.
- AFC is available per channel.
- The GUI has an eye-diagram scope.

**P3 (transmit and Gpredict) is implemented.** Pluto transmit is verified on air (a Pluto+
clone's AFSK packets decode 5/5 in Dire Wolf); a Gpredict pass is still to be tested.

- **Pluto clones:** receive and transmit, including full duplex.
  - Reached over their network link (`ip:192.168.2.1`, listed by `--list-devices`) or USB.
    On Linux, USB access needs Analog Devices' udev rule (`53-adi-plutosdr-usb.rules`);
    `--list-devices` says so when a USB Pluto can't be opened.
  - Each transmission is uploaded to the Pluto's memory before it is keyed (≈0.5 s for a
    typical packet), so the network link can't starve the transmitter.
- **TX path:** KISS clients' frames are sent in every receive mode.
- **Framing:** AX.25, FX.25 or IL2P.
- **Channel access:** TNC-style (TXDELAY / PERSIST / SLOTTIME / TXTAIL, also settable by KISS commands).
- **Safety:**
  - Each tab must be armed before it transmits.
  - Only frequencies inside the allowed ranges are used.
  - A watchdog limits transmission length.
  - The GUI always shows the TX state.
- **Gpredict:** each channel can run a rigctld-compatible server.

```
# Test without RF: what you send over KISS ends up in out.wav (decode it with Dire Wolf's atest)
sdrmodem --headless --input rx.wav --tx-arm --tx-range 144-146 --tx-freq 144.39M --tx-file out.wav
# Pluto clone, 2 m APRS, Gpredict on localhost:4532
sdrmodem --headless --device pluto --serial ip:192.168.2.1 --freq 144.39M --tx-arm --tx-range 144-146 --rigctl-port 4532
```

**P4 (PSK) is implemented.**

| Mode | What it is | Tested against |
|---|---|---|
| `qpsk2400` | Dire Wolf's 2400 bit/s V.26B QPSK | interoperates with Dire Wolf both ways |
| `bpsk` | BPSK directly on the RF carrier | real PicSat, GR01 and KR01 satellite recordings decode |
| `qpsk` | differential QPSK directly on the RF carrier | own transmit/receive loopback |

The GUI shows a constellation for PSK channels. SoundModem's own PSK modes still need a
SoundModem recording to check against.

**P5 (satellite framing) is done.**

- **GomSpace AX100 framings** (`framing = "ax100_asm"` and `"ax100_rs"`).
- **CCSDS concatenated framing** (`framing = "ccsds_concat"`): Viterbi decoding, the CCSDS
  randomizer, and Reed-Solomon in either basis.
- **Real recordings:** 13 non-AX.25 satellites decode.

**Network SDRs.** An SDR on another machine (e.g. a Raspberry Pi at the antenna) can be used
like a local one. Give its address as the device (`--serial`, or *Address* in the GUI):

| Kind | Server | Address (default port) | Notes |
|---|---|---|---|
| `rtl_tcp` | `rtl_tcp -a 0.0.0.0` with an RTL-SDR | `host[:1234]` | same settings as a local RTL-SDR |
| `spyserver` | Airspy SpyServer (Airspy, Airspy HF+, RTL-SDR) | `host[:5555]` | server-side decimation: low bandwidth. Only the first client may tune freely and set the gain |
| `soapy` | `SoapySDRServer` (SoapyRemote), any Soapy device | `host[:55132]` or Soapy args (`driver=remote,remote=tcp://pi:55132`) | needs SoapySDR 0.8 + SoapyRemote installed locally (not bundled); servers on the LAN are listed. Transmits if the device has TX channels |

```
sdrmodem --headless --device rtl_tcp --serial pi.local --freq 144.39M
sdrmodem --headless --device spyserver --serial 192.168.1.20:5555 --freq 144.39M
sdrmodem --headless --device soapy --serial pi.local --freq 144.39M
```

All three are receive-tested against test servers (a packet recording served over rtl_tcp and
SpyServer decodes exactly as from a file; SoapyRemote streams through `SoapySDRServer`).
Not yet tested against real remote hardware; Soapy transmit is untested.

## Install

One program serves as both the desktop application (no arguments) and the command-line
tool (`sdrmodem --headless …`). Downloads are on the
[Releases](https://github.com/Bipoeman/sdrmodem/releases) page.

| Platform | Download | Install |
|---|---|---|
| Linux x86_64 / Raspberry Pi 4–5 (64-bit OS) | `sdrmodem-<ver>-linux-<arch>.AppImage` | `chmod +x` the file and run it. `./sdrmodem-….AppImage --install-desktop` adds a menu entry, icons and the `sdrmodem` command (`~/.local/bin`); `--uninstall-desktop` removes them. If AppImageLauncher or Gear Lever is installed, let it integrate the AppImage instead. Needs FUSE (`fusermount`, from the `fuse3` package, which desktops already have); without it, run it with `--appimage-extract-and-run`. |
| Linux, as a service | `sdrmodem-<ver>-linux-<arch>.tar.gz` | unpack, then `./install.sh` (per user, `~/.local`) or `sudo ./install.sh --system` (`/usr/local`, what the systemd unit expects, plus the udev rule). `./install.sh --uninstall` removes it. |
| macOS (Apple silicon) | `sdrmodem-<ver>-macos-arm64.dmg` | open it and drag sdrmodem to Applications. The app is not notarized: the first time, right-click it and choose Open. For the `sdrmodem` command: `sudo ln -s /Applications/sdrmodem.app/Contents/MacOS/sdrmodem /usr/local/bin/sdrmodem` (or run `install.sh` from the disk image, which does both). |
| Windows x86_64 | `sdrmodem-<ver>-windows-x86_64-setup.exe` | run it: Start menu entry, optional desktop icon, and `sdrmodem` on PATH. A plain `.zip` is also provided. |

`SHA256SUMS` on each release lists the checksum of every file (`sha256sum -c SHA256SUMS --ignore-missing`).

### Updates

The GUI asks GitHub for the latest release when it starts and shows **⬆ Update vX.Y.Z** in the
top bar when there is one. The update window shows the release notes and offers:

- **Install and restart:** the AppImage, the macOS app or the Windows installation replaces
  itself. The download is checked against the release's `SHA256SUMS` first; if it doesn't
  match, nothing is changed. On Windows the new installer runs silently and starts sdrmodem
  again when it is done.
- **Skip this version**, or **Later**.

Copies installed from the tar.gz or zip archives, source builds and distribution packages only
get the notice and a link to the download page. The check sends nothing but a request for the
latest release (GitHub sees the IP address and `sdrmodem/<version>` as the client). Turn it
off under **Help → Check for updates at startup**, or set `SDRMODEM_NO_UPDATE_CHECK=1`.
Headless runs never check. From a terminal: `sdrmodem --check-update`, `sdrmodem --update`.

Release notes for every version are in [CHANGELOG.md](CHANGELOG.md).

The RTL-SDR, Airspy and Pluto driver libraries (librtlsdr 2.0.3, libairspy from upstream commit fc61ab6,
libiio 0.26) are bundled in every package, so nothing else needs installing; they are loaded
in preference to any system copy.

- **Linux:** the only system requirement is libusb (`libusb-1.0-0`, present on practically
  every distribution). USB access for non-root users needs a udev rule:
  `sudo ./install.sh --system` installs `60-sdrmodem.rules`; otherwise (AppImage, per-user
  install) run
  `sdrmodem --udev-rules | sudo tee /etc/udev/rules.d/60-sdrmodem.rules && sudo udevadm control --reload-rules`,
  then replug the device. A Pluto on its network link (`ip:192.168.2.1`) needs no rule.
- **macOS:** everything, including libusb, is inside `sdrmodem.app`.
- **Windows:** the DLLs sit next to `sdrmodem.exe`. RTL-SDR and Airspy still need the WinUSB
  driver: the installer includes Zadig (Start menu → *sdrmodem USB driver (Zadig)*; pick the
  device, WinUSB, *Install Driver*). A Pluto needs Analog Devices' PlutoSDR USB driver.

To build the bundled libraries yourself: `packaging/build-sdr-libs.sh OUT_DIR` (Linux, macOS)
or `packaging/windows/bundle-sdr-libs.sh OUT_DIR` (MSYS2 UCRT64 shell).

From a source checkout: `cargo build --release && packaging/linux/install.sh`.

## Build

Requires Rust 1.95 or newer. On Linux the GUI's audio output also needs the ALSA headers
(`libasound2-dev`). For live SDRs, install the driver packages: `librtlsdr` and `libairspy`.

```
cargo build --release
```

The binary is `target/release/sdrmodem`.

## Usage

GUI:

```
sdrmodem                      # opens the first SDR found
sdrmodem -c aprs              # opens and starts the devices of profile "aprs"
```

Live SDR without the GUI:

```
sdrmodem --list-devices
sdrmodem --headless --device rtlsdr --freq 144.39M --set gain_mode=manual --set tuner_gain=33.8
sdrmodem --headless --device airspy --center-freq 144.8M --freq 144.39M --set gain=16
```

Decode a recording and serve the frames on KISS TCP port 8001:

```
sdrmodem --headless --input recording.flac
sdrmodem --headless --input capture.cu8 --sample-rate 2.4M --center-freq 144.8M --freq 144.39M
```

Use a profile:

```
sdrmodem --headless -c aprs                    # ~/.config/sdrmodem/profiles/aprs.toml
sdrmodem --headless -c ./my-profile.toml
sdrmodem -c aprs --kiss-port 8010 --print-profile   # show the effective profile after overrides
```

See [examples/profiles/aprs-file.toml](examples/profiles/aprs-file.toml) for the profile format.

Useful flags:

- `--realtime` plays files at their real speed.
- `--wait-client` holds processing until a KISS client connects.
- `--kiss-bind 0.0.0.0` exposes KISS on the network. The default is localhost only.

Frames are delivered over KISS only. Logs go to stderr, and nothing is written to stdout.

Point any KISS-over-TCP client at `localhost:8001`, for example Xastir, YAAC, APRSIS32, or
`kissutil` from Dire Wolf.

## Tests

```
cargo test                                   # unit tests, loopback modem tests, headless smoke test
scripts/fetch-wa8lmf.sh                      # ~250 MB WA8LMF TNC test CD
cargo test --release -p sdrmodem-engine --test wa8lmf -- --ignored --nocapture
```

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE).

The AFSK demodulator structure follows techniques published in Dire Wolf by WB2OSZ (GPL-2.0-or-later):
tone mixers, per-tone AGC and DPLL symbol timing. The code here is an independent implementation.
