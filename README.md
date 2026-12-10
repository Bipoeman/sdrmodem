# sdrmodem

A native, cross-platform SDR packet modem / TNC. It decodes (and later transmits) AFSK, G3RUH
FSK, GMSK and PSK packet modes directly from an SDR and serves frames over KISS TCP.
SoundModem-class modes, without a sound card in the middle.

- Scope and requirements: [SPEC.md](SPEC.md)
- Design: [ARCHITECTURE.md](ARCHITECTURE.md)
- Progress and roadmap: [TODO.md](TODO.md)

## Status: P0 (headless foundation)

Working now:

- AFSK 1200 (Bell 202) demodulator. On the WA8LMF TNC test CD it decodes 1001 frames from track 1
  and 975 from track 2, close to Dire Wolf's 1005 and 982 (see [testdata/README.md](testdata/README.md)).
- HDLC/NRZI deframing and the CRC-16 check. Frames that fail the check are dropped.
- AX.25 parsing, with TNC2-format frames written to the log.
- Input from files:
  - audio: WAV, FLAC
  - raw IQ: cu8, cs8, cs16, cf32
  - SigMF recordings

  IQ input is frequency-shifted, decimated and FM-demodulated for each channel.
- KISS over TCP, with one port per channel (from 8001) and multiple clients per port.
- TOML profiles, with bare-name lookup and command-line overrides.

Not yet: live SDR hardware (P1), the GUI (P1), the other modes (P2/P4), and transmit (P3).

## Build

Requires a recent stable Rust toolchain.

```
cargo build --release
```

The binary is `target/release/sdrmodem`.

## Usage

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
