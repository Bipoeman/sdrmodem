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
