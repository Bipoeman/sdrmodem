#!/usr/bin/env bash
# Fetch short real satellite recordings (48 kHz FM-discriminator audio) from Daniel Estévez's
# satellite-recordings collection (https://github.com/daniestevez/satellite-recordings),
# used by gr-satellites' tests. Output: testdata/sat/
set -euo pipefail
DEST="$(cd "$(dirname "$0")/.." && pwd)/testdata/sat"
BASE="https://raw.githubusercontent.com/daniestevez/satellite-recordings/master"
mkdir -p "$DEST"
cd "$DEST"
# name  sha256  (us01/irazu: 9600 FSK; gr01/kr01/picsat: 1200 BPSK SSB audio; all AX.25 + G3RUH)
while read -r name sum; do
  [ -f "$name.wav" ] || curl -fL --retry 3 -o "$name.wav" "$BASE/$name.wav"
  echo "$sum  $name.wav" | sha256sum -c -
done <<'LIST'
us01 ef99d20ab8f0bbe474e1557414b8871dbcb10d1ced59f3f8788fb167fc4b05da
irazu 7add2edcb06c5fc2ab2bb6fe2aedb34431c0aaabc084d8466d4ab5a08c357dca
gr01 8ea5c23133b5358dfd1ddd5f22f57dadb5166abef048360f4234f2dd2af5c309
kr01 ecac61b9ae06d5cd1f5a07facb478da4723b1a5f748ec42c6d7f9ff1acc5148e
picsat 41d9eb1fb24b2c1c637f161a44c738576853cbf5396d959c38eff218ddf0fabd
LIST
