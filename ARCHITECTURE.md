# Architecture (draft v0.1)

Companion to [SPEC.md](SPEC.md). Rust, stable toolchain, Cargo workspace.

## 1. Workspace layout

```
crates/
  dsp/        pure DSP primitives — no I/O, no threads
  modem/      modulators + demodulators built from dsp/
  framing/    bits ⇄ frames: HDLC, NRZI, scramblers, AX.25, FX.25, IL2P, sync-word, CRC, RS
  device/     Device trait + backends: airspy, rtlsdr, pluto (libiio), soapy (feature), file
  engine/     per-device runtime: capture → channelizer → channels → modems → frame bus; TX path
  kiss/       KISS codec + per-channel TCP servers (multi-client)
  rigctl/     rigctld-compatible server per channel (Gpredict frequency control)
  config/     TOML schema, defaults, profile path resolution
  gui/        egui/eframe app: tabs, sidebar, spectrum/waterfall, scopes, packet log
  app/        `sdrmodem` binary: CLI (clap), GUI or --headless
testdata/     recordings + expected counts (downloaded by scripts/, not committed)
```

Planned later: a `control/` crate exposing the engine over a network API so the GUI can attach to a
running headless instance (TODO, not v1). To keep that cheap, the GUI talks to the engine only
through a command/event interface (`EngineCmd` in, `EngineEvent` + display taps out), never by
reaching into engine internals. The v1 rigctld server (`rigctl/`) uses the same `EngineCmd` path.

Dependency direction: `dsp ← modem ← engine → device, framing, kiss, rigctl, config ← gui ← app`.
`engine` never depends on `gui`, so headless and a future remote-control front-end reuse it unchanged.

## 2. Data flow (RX)

```
 USB thread                DSP thread (per device)                         net threads
┌──────────┐  ring   ┌────────────────────────────────────────────┐
│ Device   │ buffer  │ DC/IQ fix → spectrum tap ─────────────────────────────▶ GUI (latest-only)
│ backend  ├────────▶│          ↓                                  │
└──────────┘ (SPSC)  │ per channel: NCO shift → FIR decimate       │
                     │   → (FM disc | complex) → demod(s)          │  frame bus
                     │   → bit slicer/clock rec → framing → CRC ──────────────▶ KISS port N
                     │   → scope taps (eye/const/level) ─────────────────────▶ GUI
                     └────────────────────────────────────────────┘          ▶ packet log
```

- **Capture**: each backend runs its own thread (libairspy/librtlsdr callbacks, libiio blocking
  refill) and pushes complex `f32` blocks into a lock-free SPSC ring. Overruns are counted.
- **Channelizer**: per-channel frequency-translating polyphase FIR decimator. With ≤ ~16 channels
  this is cheaper and simpler than a full PFB; revisit if channel counts grow.
- **Channels** are independent; when a device has many, channel work is spread over a small
  worker pool (rayon or fixed threads) per block.
- **Multi-decoder**: a channel may host several demod variants on the same decimated stream;
  a de-dup stage (CRC + time window) emits each frame once.
- **Display taps** are decimated and published latest-value-wins (triple buffer), so a slow GUI
  can never back-pressure DSP.

## 3. Data flow (TX)

```
KISS client ─▶ channel TX queue ─▶ access control (half: DCD+PERSIST/SLOTTIME | full: immediate)
            ─▶ framing (AX.25/FX.25/IL2P/raw + TXDELAY flags/TXTAIL)
            ─▶ modulator @ channel rate ─▶ NCO shift + interpolate to device rate ─▶ Pluto TX buffer
```

- TX uses the same `framing` and mode definitions as RX, so loopback tests are symmetric.
- Safety layer in `engine` (not GUI): arm state, max-TX watchdog, allowed-frequency ranges.
- Full duplex on the Pluto clone: RX and TX streams of the same libiio context run concurrently.

## 4. Key abstractions

```rust
trait Device {
    fn info(&self) -> DeviceInfo;                    // name, serial, rx/tx caps, rate/freq ranges
    fn params(&self) -> Vec<ParamDesc>;              // generic gain/bias/ppm/... → sidebar UI is data-driven
    fn set_param(&mut self, id: &str, v: ParamValue) -> Result<()>;
    fn start_rx(&mut self, cfg: RxCfg, sink: RxSink) -> Result<()>;
    fn start_tx(&mut self, cfg: TxCfg) -> Result<Option<TxHandle>>;  // None if RX-only
    fn stop(&mut self);
}

trait Demodulator { fn process(&mut self, input: &[C32], out: &mut Vec<SoftBit>, taps: &mut ScopeTaps); }
trait Modulator   { fn modulate(&mut self, bits: &[u8], out: &mut Vec<C32>); }
trait Deframer    { fn push(&mut self, bits: &[SoftBit], out: &mut Vec<Frame>); }
trait Framer      { fn frame(&mut self, payload: &[u8]) -> BitVec; }
```

Device parameters are described as data (`ParamDesc`: kind, range, unit, tooltip) so the sidebar
is generated per device and new backends need no GUI code.

## 5. DSP building blocks (dsp/)

FIR design (windowed sinc, RRC, Gaussian), polyphase decimator/interpolator, NCO, FM
discriminator, AGC, DC blocker, Goertzel/correlator (AFSK), Costas loop (BPSK/QPSK),
clock recovery (Gardner, Mueller-Müller; WPCR-style whole-packet recovery as an option for G3RUH),
FFT (rustfft) with windowing + averaging for spectrum, SNR estimator.

## 6. Crates & native libraries

| Need | Choice | Notes |
|---|---|---|
| GUI | `eframe`/`egui` (wgpu backend), `egui_dock` or custom tab bar | waterfall as GPU texture, row-scrolled |
| Audio out | `cpal` | |
| FFT | `rustfft` | |
| Networking | `std::net` + threads (KISS: accept thread, per-client reader/writer, bounded queues) | no async runtime needed at these rates; revisit if rigctld/AGWPE make it worthwhile |
| File input | `hound` (WAV), `claxon` (FLAC), raw IQ + SigMF in-house | |
| Ring buffers | `rtrb` / `triple_buffer` | |
| CLI / config | `clap`, `serde` + `toml`, `directories` | |
| Logging | `tracing` | |
| Airspy | libairspy, loaded at runtime (`libloading`), hand-written FFI table | builds/runs without the library; pure-Rust `rs_spy` considered later |
| RTL-SDR | librtlsdr, loaded at runtime (`libloading`) | pure-Rust `rtl-sdr-rs` considered later |
| Pluto | `industrial-io` (libiio) | |
| Fallback | `soapysdr` behind cargo feature | |
| Reed-Solomon | own impl or `reed-solomon` crate (FX.25 uses CCSDS-like RS(255,239) etc.) | verify parameters vs Dire Wolf |

## 7. Algorithm references (license-compatible)

- **Dire Wolf** (GPL-2.0-or-later): AFSK demod variants, multi-decoder, fix-bits, FX.25, IL2P, KISS.
- **RustRadio** (MIT): G3RUH/AX.25 chain, WPCR.
- **SDRangel** (GPL-3): MLSE + Chase decoding ideas for AFSK.
- **gr-satellites** (GPL-3): satellite framings, CCSDS FEC.
- **QtSoundModem**: license not yet confirmed — behavioural reference only until it is.

## 8. Testing

- **Unit**: each dsp/framing block with known vectors (CRC, scrambler, RS, HDLC bit-stuffing).
- **Loopback**: modulator → channel model (AWGN, frequency offset, clock offset, multipath-lite)
  → demodulator; packet-error-rate vs Eb/N0 curves tracked in CI to catch regressions.
- **Golden recordings**: WA8LMF TNC test tracks (AFSK), 9600 G3RUH recordings, satellite IQ
  recordings (SatNOGS observations) → expected decoded frame counts.
- **Interop**: TX from sdrmodem → real Dire Wolf / SoundModem / hardware TNC, and the reverse.
- **Headless smoke test** in CI: file source → KISS TCP client asserts frames.

## 9. Risks

| Risk | Mitigation |
|---|---|
| SoundModem Audio-PSK exact waveform undocumented | derive from QtSoundModem behaviour; test against real SoundModem early in P4 |
| Pi 4 CPU at high sample rates | default to low device rates on ARM; channelizer decimates early; profile in P1 |
| Windows/macOS native lib bundling | CI builds per-platform archives from P1 onward, not at the end |
| libiio variants on Pluto clones | test with actual clone hardware once it arrives; Soapy fallback |
