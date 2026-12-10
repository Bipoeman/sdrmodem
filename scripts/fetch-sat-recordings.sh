#!/usr/bin/env bash
# Fetch short real satellite recordings (48 kHz FM-discriminator audio) from Daniel Estévez's
# satellite-recordings collection (https://github.com/daniestevez/satellite-recordings),
# used by gr-satellites' tests. Output: testdata/sat/
set -euo pipefail
DEST="$(cd "$(dirname "$0")/.." && pwd)/testdata/sat"
BASE="https://raw.githubusercontent.com/daniestevez/satellite-recordings/master"
mkdir -p "$DEST"
cd "$DEST"
# name  sha256
# us01/irazu: 9600 FSK AX.25+G3RUH; gr01/kr01/picsat: 1200 BPSK SSB audio AX.25+G3RUH;
# AX100 sats: GomSpace AX100 (ASM+Golay or RS) FSK, FM-discriminator audio;
# trisat/ks_1q (FSK) and by701 (BPSK 9600 SSB audio): CCSDS concatenated (Viterbi + RS)
while read -r name sum; do
  [ -f "$name.wav" ] || curl -fL --retry 3 -o "$name.wav" "$BASE/$name.wav"
  echo "$sum  $name.wav" | sha256sum -c -
done <<'LIST'
us01 ef99d20ab8f0bbe474e1557414b8871dbcb10d1ced59f3f8788fb167fc4b05da
irazu 7add2edcb06c5fc2ab2bb6fe2aedb34431c0aaabc084d8466d4ab5a08c357dca
gr01 8ea5c23133b5358dfd1ddd5f22f57dadb5166abef048360f4234f2dd2af5c309
kr01 ecac61b9ae06d5cd1f5a07facb478da4723b1a5f748ec42c6d7f9ff1acc5148e
picsat 41d9eb1fb24b2c1c637f161a44c738576853cbf5396d959c38eff218ddf0fabd
ty_2 eb832c2aebbf3742d118babc8cfec51f7e43c6dce627a0434d5ca7eeb6be1430
facsat_1 2e385776ce7c194ade038581f13c2948b88b25e43121814c7e31eee19135e39c
aistechsat3 c3adbf04ca4025dfe9e9ca2c60f58c3f0343946528b31180d6c70713a369ea08
1kuns_pf c882f2f5af0f6df264795293d58d486c98bdf751f9e635a414f245af46f22178
delphini1 8dacdbd98d2ce14acc6acc47a8438ec50089de1959acdfd63c3c119b23441c95
spooqy_1 2f103a4fe0a4febd3dbec004913cccb439d884479d0bcd57d882d83969377bf7
innosat_2 bcd5f4f1373efd9170c0fe90ea8f104061ecfefc6f58ea5fc64ad69bd49b8b8a
ca03_9k6 5d9d439c44f29ca3938ecc8f289c7549ee900e1096f08df7342f45ecbe3538f6
tw_1c b7c167361fed9a08a3a5a5550076ca91f4f8450b58f2ca0e559ffe19468c140b
gomx_3 a2243d23ff145d8a4a164fba6fbde6e17f68c53da35aae8cfd13290a8bc7e020
trisat 9b72492c561835b69533bda3ccd0cf2b9ab6883b095f3b2db3b982f636b0c70f
ks_1q f2dc4dea525b7829bcc8341c06d2271be324cbc0a56971f70744c28f72d42be6
by701 e6c866c7dfcb2d8a46864fb056fb945fe220b333cd766e1c01ac8857ef574ccb
LIST
