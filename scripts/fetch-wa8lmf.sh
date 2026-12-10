#!/usr/bin/env bash
# Fetch the WA8LMF TNC Test CD (version 2, FLAC tracks) into testdata/wa8lmf/.
# Source: http://wa8lmf.net/TNCtest/  (~250 MB download). Needs: curl, and 7z or bsdtar.
set -euo pipefail

URL="http://wa8lmf.net/TNCtest/TNC_Test_2.iso"
ISO_SHA256="28a115891ba94aa9df9fe00abfe17dde190804f2013647c118b38225fc69e09c"
DEST="$(cd "$(dirname "$0")/.." && pwd)/testdata/wa8lmf"
mkdir -p "$DEST"
cd "$DEST"

if [ ! -f TNC_Test_2.iso ]; then
    echo "Downloading $URL ..."
    curl -fL --retry 3 -o TNC_Test_2.iso.part "$URL"
    mv TNC_Test_2.iso.part TNC_Test_2.iso
fi

echo "$ISO_SHA256  TNC_Test_2.iso" | sha256sum -c -

if command -v 7z >/dev/null; then
    7z e -y TNC_Test_2.iso 'Audio-Tracks/0[1-4]_*.flac' >/dev/null
elif command -v bsdtar >/dev/null; then
    bsdtar -xf TNC_Test_2.iso --strip-components=1 'Audio-Tracks/0[1-4]_*.flac'
else
    echo "need 7z or bsdtar to extract the ISO" >&2
    exit 1
fi

# Stable names used by the regression test.
for n in 01 02 03 04; do
    src=$(ls ${n}_*.flac | head -1)
    [ "$src" = "track${n}.flac" ] || mv -f "$src" "track${n}.flac"
done
ls -la track*.flac
echo "Done. Run: cargo test --release -p sdrmodem-engine --test wa8lmf -- --ignored --nocapture"
