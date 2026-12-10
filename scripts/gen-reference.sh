#!/usr/bin/env bash
# Generate reference recordings with Dire Wolf's gen_packets and record Dire Wolf's own
# decode counts (atest) as baselines. Output: testdata/gen/*.wav + testdata/gen/baseline.txt
# Each file has 100 frames with increasing noise (-n 100), so counts measure robustness.
# Note: atest cannot set AFSK tones, so the V.23 baseline uses its Bell 202 decoder.
set -euo pipefail
command -v gen_packets >/dev/null || { echo "gen_packets (Dire Wolf) not found" >&2; exit 1; }
DEST="$(cd "$(dirname "$0")/.." && pwd)/testdata/gen"
mkdir -p "$DEST"
cd "$DEST"

# name | gen_packets args | atest args
CASES=(
  "afsk1200|-n 100 -r 44100|-B 1200"
  "afsk300|-B 300 -n 100 -r 44100|-B 300"
  "v23|-m 1300 -s 2100 -b 1200 -n 100 -r 44100|-B 1200"
  "g3ruh4800|-g -b 4800 -n 100 -r 48000|-g -B 4800"
  "g3ruh9600|-B 9600 -n 100 -r 48000|-B 9600"
  "g3ruh19200|-g -b 19200 -n 100 -r 96000|-B 19200"
  "fx25_1200_16|-X 16 -n 100 -r 44100|-B 1200"
  "fx25_1200_32|-X 32 -n 100 -r 44100|-B 1200"
  "fx25_1200_64|-X 64 -n 100 -r 44100|-B 1200"
  "fx25_9600_16|-B 9600 -X 16 -n 100 -r 48000|-B 9600"
  "il2p_1200|-I 1 -n 100 -r 44100|-B 1200"
  "il2p_9600|-B 9600 -I 1 -n 100 -r 48000|-B 9600"
  "qpsk2400|-B 2400 -J -n 100 -r 44100|-B 2400 -J"
)

: > baseline.txt
for c in "${CASES[@]}"; do
  IFS='|' read -r name gargs aargs <<<"$c"
  # shellcheck disable=SC2086
  gen_packets $gargs -o "$name.wav" >/dev/null 2>&1
  # shellcheck disable=SC2086
  n=$(atest $aargs "$name.wav" 2>&1 | sed 's/\x1b\[[0-9;]*m//g' | grep -c '^DECODED\[' || true)
  printf "%-14s %s\n" "$name" "$n" | tee -a baseline.txt
done
