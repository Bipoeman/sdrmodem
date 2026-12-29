# Changelog

Release notes for sdrmodem. The release workflow publishes the section for each tag as that
release's notes on GitHub, and the in-app updater shows them before installing.

Hardware status: RTL-SDR, Airspy, Pluto (and clones) and an SX1278 module have been used on a
real bench (Linux). macOS and Windows builds are tested by CI only, except where noted.

## [Unreleased]

## [0.2.0] - 2026-12-29

### Added
- **Updates from GitHub Releases.** The GUI checks for a new release at startup (Help menu to
  turn it off, or set `SDRMODEM_NO_UPDATE_CHECK=1`), shows the release notes, and can install it:
  - Linux AppImage: replaces the AppImage file in place.
  - macOS: replaces `sdrmodem.app` from the new disk image.
  - Windows (installed with the setup program): runs the new installer silently, then restarts.
  - Other installs (tar.gz / zip archives, source builds) get the notice and a download link.

  Every download is checked against the release's `SHA256SUMS` before anything is replaced.
  On the command line: `sdrmodem --check-update` and `sdrmodem --update`.
- **Linux AppImage** (x86_64 and aarch64 / Raspberry Pi 4–5, 64-bit OS): one file with the SDR
  driver libraries inside. `sdrmodem --install-desktop` adds a menu entry, icons and the
  `sdrmodem` command (`~/.local/bin`); `sdrmodem --udev-rules` prints the udev rule for USB access.
- **macOS disk image** (`.dmg`): drag sdrmodem to Applications.
- `SHA256SUMS` file attached to every release.
- Help menu: version, update check, AppImage menu entry, link to the release page.

### Changed
- The macOS download is now a `.dmg` instead of a `.tar.gz`.
- Releases before this one can't update themselves: install this version by hand once.

## [0.1.9] - 2026-12-29

### Added
- **LoRa receive and transmit** (`mode = "lora"`): SF6–12, 7.8–500 kHz bandwidth, coding rates
  4/5–4/8, explicit or implicit header, CRC, low-data-rate optimisation, sync word, inverted IQ.
  Tested both ways against a real SX1278 (Ra-02): 65 of 65 packets across 13 settings, including
  255-byte packets, SF12 and 500 kHz. Clock drift between the radios is predicted from the
  measured carrier offset, so long packets decode.
- LoRa settings in the GUI and the `--lora KEY=VALUE` command-line option; example profile
  `examples/profiles/lora.toml`.
- SX1278 test firmware for an STM32F411 "Black Pill" (`firmware/sx1278-test/`) with a USB serial
  command set, wiring self-test and an interop script (`tools/interop.py`).

### Fixed
- `sx127x` mode now matches a real SX1278: the chip's bit-reversed whitening sequence, the
  alternate whitening it uses with the IBM CRC, preamble check, and back-to-back packets.
- Pluto: the TX local oscillator is always programmed and checked before transmitting
  (it could otherwise transmit on the wrong frequency); 100 ms receive blocks over the network
  (10 ms blocks lost most samples at 2.4 MS/s over Ethernet).

## [0.1.8] - 2026-12-24

### Added
- Every channel keeps one name, shown the same on its card, the spectrum, the packet list and in
  logs. Right-click (or double-click) a channel card, or right-click its spectrum marker, to rename.
- Profile menu: **Save as…** and **Open → From file…** to move profiles between computers.

### Fixed
- Clicking into the profile Name field no longer closes the Profile menu.

## [0.1.7] - 2026-12-24

### Added
- Network SDRs: `rtl_tcp`, `SpyServer`, and SoapySDR / SoapyRemote (needs SoapySDR 0.8 and the
  SoapyRemote module installed).

### Fixed
- Windows: pressing Stop with an Airspy running could crash. libairspy is now built from
  upstream commit fc61ab6, which fixes its stop sequence on Windows.

## [0.1.6] - 2026-12-23

### Fixed
- macOS: the app crashed at startup (libiio's network scan re-entered the window event loop).
  The Pluto scan now runs on its own thread; CI checks that the macOS app starts.

## [0.1.5] - 2026-12-23

### Added
- The SDR driver libraries (librtlsdr, libairspy, libiio, and libusb on macOS / Windows) are
  bundled in every package, so no separate driver install is needed. Windows packages include
  Zadig for the WinUSB driver.

## [0.1.4] - 2026-12-21

### Fixed
- macOS: the app bundle now includes librtlsdr and libairspy (v0.1.3 shipped only libusb).

## [0.1.3] - 2026-12-21

### Added
- Application icon.
- Install as a desktop application and a command-line tool: `install.sh` on Linux and macOS
  (`sdrmodem.app`), and a Windows installer (Start menu, optional desktop icon, PATH).

## [0.1.2] - 2026-12-19

### Added
- Pluto in the GUI device lists, with an address field; network-attached Plutos are found.
- Transmit as a resizable pane beside the spectrum; arm by double-clicking the TX indicator or
  with the Arm button.
- Changing the sample rate while running on devices that can transmit.

### Fixed
- Pluto transmit over the network: each transmission is preloaded on the board, so packets no
  longer break up (on-air test: 5 of 5 decoded, also by Dire Wolf).

## [0.1.1] - 2026-12-12

### Added
- BPSK / QPSK find the carrier anywhere within the frequency tolerance (FFT acquisition); AFC
  works for PSK.

## [0.1.0] - 2026-12-11

First release.

- Receive and transmit AX.25 packet radio from RTL-SDR, Airspy and Pluto, or from recordings
  (WAV, FLAC, raw IQ, SigMF); KISS TCP port per channel; several channels per device.
- Modes: AFSK 1200 (APRS), AFSK 300, V.23, G3RUH 4800 / 9600 / 19200, GMSK, Dire Wolf-compatible
  QPSK 2400, BPSK / QPSK, SX127x FSK packets. Framing: AX.25, FX.25, IL2P, GomSpace AX100, CCSDS
  concatenated (Viterbi + Reed-Solomon).
- GUI with device tabs, spectrum and waterfall, packet log, audio monitor and profiles; headless
  mode for servers (`--headless -c <profile>`, systemd unit).
- rigctld-compatible server for Gpredict Doppler control.
- Matches or beats Dire Wolf on its reference recordings; 18 real satellite recordings decode.

[Unreleased]: https://github.com/Bipoeman/sdrmodem/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.2.0
[0.1.9]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.9
[0.1.8]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.8
[0.1.7]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.7
[0.1.6]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.6
[0.1.5]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.5
[0.1.4]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.4
[0.1.3]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.3
[0.1.2]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.2
[0.1.1]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.1
[0.1.0]: https://github.com/Bipoeman/sdrmodem/releases/tag/v0.1.0
