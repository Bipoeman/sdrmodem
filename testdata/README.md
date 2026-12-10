# Test data

Large recordings are not committed. Fetch them with the scripts in `scripts/`.

## WA8LMF TNC Test CD (AFSK 1200)

`scripts/fetch-wa8lmf.sh` downloads the version-2 CD image from <http://wa8lmf.net/TNCtest/>
and extracts tracks 1–4 to `testdata/wa8lmf/trackNN.flac` (44.1 kHz, 16-bit, stereo; left channel used).

| Track | Content | Dire Wolf 1.7 `atest -B 1200` (E+) | sdrmodem P0 | Regression floor |
|---|---|---|---|---|
| 1 | 25 min of 144.39 MHz traffic, flat | 1005 | 1001 | 990 |
| 2 | same traffic, de-emphasised | 982 | 975 | 960 |
| 3 | 100 Mic-E bursts, flat | 100 | 100 | 100 |
| 4 | drive test | 101 | 99 | 97 |

Run the regression (release mode, ~1 min):

```
cargo test --release -p sdrmodem-engine --test wa8lmf -- --ignored --nocapture
```

## Dire Wolf gen_packets references (all modes)

`scripts/gen-reference.sh` makes 100-frame recordings with increasing noise using Dire Wolf's
`gen_packets`, and stores Dire Wolf's own `atest` decode counts in `testdata/gen/baseline.txt`.

| File | Mode | sdrmodem | Dire Wolf |
|---|---|---|---|
| afsk1200 | afsk1200 | 70 | 72 |
| afsk300 | afsk300 | 73 | 70 |
| v23 | v23 | 79 | 75 |
| g3ruh4800 | g3ruh4800 | 100 | 100 |
| g3ruh9600 | g3ruh9600 | 66 | 66 |
| g3ruh19200 | g3ruh19200 | 66 | 66 |
| fx25_1200_16 / 32 / 64 | afsk1200 | 81 / 80 / 88 | 80 / 82 / 83 |
| fx25_9600_16 | g3ruh9600 | 66 | 67 |
| il2p_1200 | afsk1200 | 90 | 88 |
| il2p_9600 | g3ruh9600 | 74 | 77 |
| qpsk2400 (V.26B, `-J`) | qpsk2400 | 86 | 81 |

```
cargo test --release -p sdrmodem-engine --test genref -- --ignored --nocapture
```

## Real satellite recordings

`scripts/fetch-sat-recordings.sh` downloads short 48 kHz FM-discriminator recordings from
<https://github.com/daniestevez/satellite-recordings> (the gr-satellites test set):

| File | Satellite | Mode | Result |
|---|---|---|---|
| us01.wav | US01 (QBUS01) | 9600 FSK, AX.25 + G3RUH | decodes (g3ruh9600, gmsk) |
| irazu.wav | IRAZU (TI0IRA) | 9600 FSK, AX.25 + G3RUH | decodes (g3ruh9600, gmsk) |
| picsat.wav | PicSat (PICSAT-2) | 1200 BPSK SSB audio, carrier 1463.5 Hz | decodes (bpsk) |
| gr01.wav | GR01 (SZ7DUT) | 1200 BPSK SSB audio, carrier 1400.6 Hz | decodes (bpsk) |
| kr01.wav | KR01 (ON01KR) | 1200 BPSK SSB audio, carrier 1478.7 Hz | decodes (bpsk) |
| ty_2, facsat_1, aistechsat3, delphini1, spooqy_1 | GomSpace AX100 ASM+Golay | 9600 FSK | 3 / 8 / 5 / 23 / 8 frames (`gmsk` + `framing = "ax100_asm"`) |
| 1kuns_pf, innosat_2 | AX100 ASM+Golay | 1200 / 4800 FSK | 2 / 7 frames |
| ca03_9k6, tw_1c, gomx_3 | AX100 RS (mode 5) | 9600 / 4800 / 19200 FSK | 9 / 3 / 2 frames (`framing = "ax100_rs"`) |
| trisat | CCSDS concatenated, NASA-DSN, dual basis | 9766 FSK | 5 frames (`framing = "ccsds_concat"`) |
| ks_1q | CCSDS concatenated, dual basis | 20000 FSK | 1 frame |
| by701 | CCSDS concatenated, differential, conventional RS, 114 B | 9600 BPSK SSB audio (carrier ≈ 11.08 kHz) | 3 frames |

```
cargo test --release -p sdrmodem-engine --test combined -- --ignored --nocapture
```
also runs the P2 acceptance test: AFSK 1200 + G3RUH 9600 + IRAZU on three carriers in one IQ
stream, decoded by one device with three channels.

## Loopback PER (runs in CI)

`cargo test --release -p sdrmodem-engine --test per -- --nocapture` (add `--ignored` for full curves).
AWGN with a 1.2 kHz carrier offset and 50 ppm clock error; frames decoded out of 40:

| Eb/N0 (dB) | 16 | 18 | 20 | 22 | 24 |
|---|---|---|---|---|---|
| afsk1200 (FM, ±3 kHz) | 0 | 4 | 36 | 40 | 40 |
| g3ruh9600 | 30 | 39 | 39 | 39 | 39 |
| gmsk 9600 | 0 | 12 | 33 | 38 | 40 |
