#!/usr/bin/env bash
# Fetch short real satellite recordings (48 kHz FM-discriminator audio) from Daniel Estévez's
# satellite-recordings collection (https://github.com/daniestevez/satellite-recordings),
# used by gr-satellites' tests. Output: testdata/sat/
set -euo pipefail
DEST="$(cd "$(dirname "$0")/.." && pwd)/testdata/sat"
BASE="https://raw.githubusercontent.com/daniestevez/satellite-recordings/master"
mkdir -p "$DEST"
cd "$DEST"
# name  sha256  (9600 baud FSK, AX.25 + G3RUH)
while read -r name sum; do
  [ -f "$name.wav" ] || curl -fL --retry 3 -o "$name.wav" "$BASE/$name.wav"
  echo "$sum  $name.wav" | sha256sum -c -
done <<'LIST'
us01 ef99d20ab8f0bbe474e1557414b8871dbcb10d1ced59f3f8788fb167fc4b05da
irazu 7add2edcb06c5fc2ab2bb6fe2aedb34431c0aaabc084d8466d4ab5a08c357dca
LIST
