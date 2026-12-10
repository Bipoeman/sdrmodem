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

```
cargo test --release -p sdrmodem-engine --test genref -- --ignored --nocapture
```
