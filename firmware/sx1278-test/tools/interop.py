#!/usr/bin/env python3
"""SX1278 <-> sdrmodem interop matrix (stdlib only).

For every case: start sdrmodem on the Pluto, configure the SX1278 bridge to the same
settings, send random payloads in one direction and compare them byte for byte.

  interop.py --list
  interop.py fsk-default lora-sf7            # run some cases, both directions
  interop.py --dir sx2sdr all                # every case, SX1278 -> SDR only

The Pluto transmits only in sdr2sx, armed for 433.4-433.6 MHz at --tx-atten dB.
"""
import argparse
import os
import random
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
sys.path.insert(0, HERE)
import sx1278  # noqa: E402

FREQ = 433_500_000
CENTER = 433_400_000

# name: (bridge command, sdrmodem channel args, payload length)
CASES = {
    # --- FSK packet engine ---
    "fsk-default": ("fsk br=4800 fdev=5000 sync=01010101 len=var addr=off crc=ccitt white=0 pre=3",
                    ["--mode", "sx127x"], 24),
    "fsk-1200-ibm": ("fsk br=1200 fdev=2500 sync=2dd4 len=var addr=off crc=ibm white=0 pre=4",
                     ["--mode", "sx127x", "--sx", "bitrate=1200", "--sx", "deviation=2500",
                      "--sx", "sync_word=2dd4", "--sx", "crc=ibm"], 16),
    "fsk-9600-white": ("fsk br=9600 fdev=5000 sync=c194c1 len=var addr=off crc=ccitt white=1 pre=4",
                       ["--mode", "sx127x", "--sx", "bitrate=9600", "--sx", "deviation=5000",
                        "--sx", "sync_word=c194c1", "--sx", "whitening=true"], 40),
    "fsk-19200-white-ibm": ("fsk br=19200 fdev=10000 sync=d391d391 len=var addr=off crc=ibm white=1 pre=5",
                            ["--mode", "sx127x", "--sx", "bitrate=19200", "--sx", "deviation=10000",
                             "--sx", "sync_word=d391d391", "--sx", "crc=ibm", "--sx", "whitening=true"], 48),
    "fsk-38400-fixed-nocrc": ("fsk br=38400 fdev=20000 sync=aa55a55a len=32 addr=off crc=none white=0 pre=6",
                              ["--mode", "sx127x", "--sx", "bitrate=38400", "--sx", "deviation=20000",
                               "--sx", "sync_word=aa55a55a", "--sx", "length=32", "--sx", "crc=none"], 32),
    "fsk-50k-addr": ("fsk br=50000 fdev=25000 sync=12345678 len=var addr=42 crc=ccitt white=0 pre=8",
                     ["--mode", "sx127x", "--sx", "bitrate=50000", "--sx", "deviation=25000",
                      "--sx", "sync_word=12345678", "--sx", "address=true"], 30),
    "fsk-long-var": ("fsk br=9600 fdev=5000 sync=2dd4 len=var addr=off crc=ccitt white=1 pre=4",
                     ["--mode", "sx127x", "--sx", "bitrate=9600", "--sx", "deviation=5000",
                      "--sx", "sync_word=2dd4", "--sx", "whitening=true"], 250),
    "fsk-long-fixed": ("fsk br=19200 fdev=10000 sync=2dd4 len=600 addr=off crc=ccitt white=0 pre=5",
                       ["--mode", "sx127x", "--sx", "bitrate=19200", "--sx", "deviation=10000",
                        "--sx", "sync_word=2dd4", "--sx", "length=600"], 600),
    "fsk-sync1": ("fsk br=4800 fdev=5000 sync=d3 len=var addr=off crc=ccitt white=0 pre=4",
                  ["--mode", "sx127x", "--sx", "sync_word=d3"], 20),
    "fsk-sync8-gauss": ("fsk br=9600 fdev=4800 sync=0123456789abcdef len=var addr=off crc=ccitt white=0 pre=4 shape=0.5",
                        ["--mode", "sx127x", "--sx", "bitrate=9600", "--sx", "deviation=4800",
                         "--sx", "sync_word=0123456789abcdef"], 20),
    "fsk-100k": ("fsk br=100000 fdev=50000 sync=2dd4 len=var addr=off crc=ccitt white=1 pre=8",
                 ["--mode", "sx127x", "--sx", "bitrate=100000", "--sx", "deviation=50000",
                  "--sx", "sync_word=2dd4", "--sx", "whitening=true"], 60),
}

# LoRa cases: (sf, bw, cr, extra bridge keys, extra sdrmodem --lora keys, payload length)
LORA = {
    "lora-sf7": (7, 125000, 5, "", [], 20),
    "lora-sf9-cr8": (9, 125000, 8, "", [], 32),
    "lora-sf12-ldro": (12, 125000, 5, "", [], 16),
    "lora-sf10-250k-cr6": (10, 250000, 6, "", [], 40),
    "lora-sf8-500k-cr7": (8, 500000, 7, "", [], 64),
    "lora-sf11-62k5": (11, 62500, 5, "", [], 10),
    "lora-sf7-31k25": (7, 31250, 5, "", [], 12),
    "lora-implicit": (8, 125000, 5, "hdr=imp len=12", ["implicit_header=true", "length=12"], 12),
    "lora-sf6-implicit": (6, 125000, 5, "hdr=imp len=8", ["implicit_header=true", "length=8"], 8),
    "lora-sync34": (7, 125000, 5, "sync=34", ["sync_word=34"], 20),
    "lora-nocrc": (7, 125000, 5, "crc=0", ["crc=false"], 20),
    "lora-iq": (7, 125000, 5, "iq=1", ["invert_iq=true"], 20),
    "lora-long": (7, 125000, 5, "", [], 255),
}
for _n, (_sf, _bw, _cr, _bx, _sx, _len) in LORA.items():
    _cmd = f"lora sf={_sf} bw={_bw} cr={_cr} pre=8 crc=1 sync=12 " + _bx
    _args = ["--mode", "lora", "--lora", f"sf={_sf}", "--lora", f"bandwidth={_bw}",
             "--lora", f"coding_rate={_cr}"]
    for _k in _sx:
        _args += ["--lora", _k]
    CASES[_n] = (_cmd.strip(), _args, _len)


def lora_airtime(cmd, length):
    kv = dict(t.split("=", 1) for t in cmd.split()[1:])
    sf, bw, cr = int(kv["sf"]), float(kv["bw"]), int(kv["cr"].split("/")[-1]) - 4
    crc = kv.get("crc", "1") != "0"
    ih = kv.get("hdr") == "imp" or sf == 6
    de = (1 << sf) / bw > 0.016
    n = 8 + max(-(-(8 * length - 4 * sf + 28 + 16 * crc - 20 * ih) // (4 * (sf - 2 * de))) * (cr + 4), 0)
    return (int(kv.get("pre", 8)) + 4.25 + n) * (1 << sf) / bw


def sdrmodem_bin():
    return os.path.join(ROOT, "target", "release", "sdrmodem")


def kiss_frames(sock, timeout):
    """Collect KISS data frames for `timeout` seconds."""
    sock.settimeout(0.2)
    buf, frames, end = b"", [], time.monotonic() + timeout
    while time.monotonic() < end:
        try:
            d = sock.recv(65536)
            if not d:
                break
            buf += d
        except socket.timeout:
            pass
        while buf.count(b"\xc0") >= 2:
            start = buf.index(b"\xc0")
            stop = buf.index(b"\xc0", start + 1)
            raw, buf = buf[start + 1:stop], buf[stop:]
            if not raw:
                continue
            raw = raw.replace(b"\xdb\xdc", b"\xc0").replace(b"\xdb\xdd", b"\xdb")
            if raw[0] & 0x0F == 0:
                frames.append(raw[1:])
    return frames


def kiss_encode(data):
    return b"\xc0\x00" + data.replace(b"\xdb", b"\xdb\xdd").replace(b"\xc0", b"\xdb\xdc") + b"\xc0"


def start_sdr(args, port, tx, tx_atten, log):
    cmd = [sdrmodem_bin(), "--headless", "--device", "pluto", "--serial", "ip:192.168.28.31",
           "--center-freq", str(CENTER), "--freq", str(FREQ), "--kiss-port", str(port),
           "--log", "info"] + args
    if "--sx" in args or args[1] == "sx127x":
        cmd += ["--sx", "freq_tolerance=10000"]
    if tx:
        cmd += ["--tx-arm", "--tx-range", "433.4-433.6", "--set", f"tx_attenuation={tx_atten}"]
    logf = open(log, "w")
    p = subprocess.Popen(cmd, stdout=logf, stderr=subprocess.STDOUT)
    end = time.monotonic() + 20
    while time.monotonic() < end:
        time.sleep(0.2)
        if "channel ready" in open(log).read():
            break
        if p.poll() is not None:
            raise RuntimeError("sdrmodem exited: " + open(log).read()[-800:])
    else:
        p.kill()
        raise RuntimeError("sdrmodem did not become ready")
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    return p, s


def payloads(name, n, length):
    rng = random.Random(name)
    return [bytes(rng.randrange(256) for _ in range(length)) for _ in range(n)]


def addr_of(bridge_cmd):
    for tok in bridge_cmd.split():
        if tok.startswith("addr=") and tok != "addr=off":
            return bytes([int(tok[5:], 16)])
    return b""


def airtime_s(bridge_cmd, length):
    br = 4800
    for tok in bridge_cmd.split():
        if tok.startswith("br="):
            br = int(tok[3:])
        if tok.startswith("bw="):
            return lora_airtime(bridge_cmd, length) + 0.2
    return (length + 24) * 8 / br + 0.3


def run(bridge, name, direction, count, tx_atten):
    cmd, sdr_args, length = CASES[name]
    addr = addr_of(cmd)
    if addr and cmd.split()[0] == "fsk" and "len=var" not in cmd:
        pass
    body_len = length - len(addr) if "len=var" not in cmd else length
    pls = payloads(name, count, body_len)
    log = f"/tmp/interop-{name}-{direction}.log"
    r = bridge.command("freq %d" % FREQ)
    r = bridge.command("pwr 2")
    r = bridge.command(cmd)
    if not r[-1].startswith("ok"):
        return f"bridge rejected: {r[-1]}"
    port = 18100 + random.randrange(800)
    p, s = start_sdr(sdr_args, port, direction == "sdr2sx", tx_atten, log)
    got = []
    try:
        if direction == "sx2sdr":
            time.sleep(1.0)
            for pl in pls:
                r = bridge.command("tx " + pl.hex(), timeout=30)
                if not r[-1].startswith("ok"):
                    return f"bridge tx failed: {r[-1]}"
                time.sleep(0.15)
            got = kiss_frames(s, 2.0)
            want = [addr + pl for pl in pls]
        else:
            bridge.command("rx")
            time.sleep(0.5)
            for pl in pls:
                s.sendall(kiss_encode(addr + pl))
                wait = airtime_s(cmd, length) + 0.6
                for line in bridge.lines(wait):
                    if line.startswith("rx "):
                        d = sx1278.parse_rx(line)
                        if d.get("crc") in ("ok", "none"):
                            got.append(bytes.fromhex(d.get("addr", "")) + bytes.fromhex(d["data"]))
                        else:
                            got.append(("crc-bad", d))
            for line in bridge.lines(1.0):
                if line.startswith("rx "):
                    d = sx1278.parse_rx(line)
                    got.append(bytes.fromhex(d.get("addr", "")) + bytes.fromhex(d["data"]))
            bridge.command("idle")
            want = [addr + pl for pl in pls]
    finally:
        s.close()
        p.terminate()
        p.wait(10)
    ok = sum(1 for w in want if w in got)
    extra = [g for g in got if g not in want]
    stats = open(log).read()
    fin = [l for l in stats.splitlines() if "channel finished" in l]
    note = ""
    if fin:
        import re
        m = re.search(r"bad_fcs=(\d+)", fin[-1])
        if m and direction == "sx2sdr":
            note = f" sdr_bad={m.group(1)}"
    bad = [g for g in extra if isinstance(g, tuple)]
    if bad:
        note += f" sx_crc_bad={len(bad)}"
    wrong = [g for g in extra if not isinstance(g, tuple)]
    if wrong:
        note += f" wrong={len(wrong)} e.g. {wrong[0][:16].hex()}"
    return f"{ok}/{count}{note}"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("cases", nargs="*")
    ap.add_argument("--dir", choices=["both", "sx2sdr", "sdr2sx"], default="both")
    ap.add_argument("--count", type=int, default=5)
    ap.add_argument("--tx-atten", type=float, default=40.0)
    ap.add_argument("--list", action="store_true")
    a = ap.parse_args()
    if a.list:
        for k, v in CASES.items():
            print(f"{k:24} {v[0]}")
        return
    names = list(CASES) if a.cases in ([], ["all"]) else a.cases
    dirs = ["sx2sdr", "sdr2sx"] if a.dir == "both" else [a.dir]
    bridge = sx1278.Bridge(sx1278.find_port())
    fails = 0
    for n in names:
        for d in dirs:
            try:
                res = run(bridge, n, d, a.count, a.tx_atten)
            except Exception as e:  # keep going through the matrix
                res = f"ERROR {e}"
            good = res.startswith(f"{a.count}/{a.count}")
            fails += 0 if good else 1
            print(f"{'PASS' if good else 'FAIL'}  {n:24} {d:7} {res}", flush=True)
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
