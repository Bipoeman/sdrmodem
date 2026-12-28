#!/usr/bin/env python3
"""Drive the SX1278 test bridge over its USB serial port (stdlib only).

  sx1278.py selftest
  sx1278.py "lora sf=9 bw=125000" "tx 48656c6c6f"
  sx1278.py --listen 30 "fsk br=9600 fdev=5000" rx      # print packets for 30 s
  sx1278.py --json --listen 30 rx                       # one JSON object per packet

Each argument is one command; the tool waits for its ok/err reply.
"""
import argparse
import glob
import json
import os
import select
import sys
import termios
import time


def find_port():
    ports = sorted(glob.glob("/dev/serial/by-id/*SX1278_test_bridge*"))
    if not ports:
        sys.exit("SX1278 test bridge not found (is the Black Pill plugged in and flashed?)")
    return ports[0]


class Bridge:
    def __init__(self, port):
        self.fd = os.open(port, os.O_RDWR | os.O_NOCTTY)
        attrs = termios.tcgetattr(self.fd)
        attrs[0] = 0  # iflag
        attrs[1] = 0  # oflag
        attrs[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
        attrs[3] = 0  # lflag: raw
        termios.tcsetattr(self.fd, termios.TCSANOW, attrs)
        termios.tcflush(self.fd, termios.TCIOFLUSH)
        self.buf = b""

    def lines(self, timeout):
        end = time.monotonic() + timeout
        while True:
            while b"\n" in self.buf:
                line, self.buf = self.buf.split(b"\n", 1)
                line = line.strip().decode(errors="replace")
                if line:
                    yield line
            left = end - time.monotonic()
            if left <= 0:
                return
            r, _, _ = select.select([self.fd], [], [], left)
            if r:
                self.buf += os.read(self.fd, 4096)

    def command(self, cmd, timeout=60.0):
        os.write(self.fd, (cmd + "\n").encode())
        out = []
        for line in self.lines(timeout):
            out.append(line)
            if line.startswith("ok") or line.startswith("err"):
                return out
        out.append("err timeout")
        return out


def parse_rx(line):
    """'rx lora len=3 crc=ok ... data=414243' -> dict"""
    parts = line.split()
    d = {"modem": parts[1]}
    for p in parts[2:]:
        k, _, v = p.partition("=")
        d[k] = v
    return d


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port")
    ap.add_argument("--listen", type=float, default=0, help="after the commands, print rx lines for N s")
    ap.add_argument("--json", action="store_true", help="print rx packets as JSON")
    ap.add_argument("commands", nargs="*")
    a = ap.parse_args()
    b = Bridge(a.port or find_port())
    status = 0
    for c in a.commands:
        for line in b.command(c):
            if line.startswith("rx ") and a.json:
                print(json.dumps(parse_rx(line)), flush=True)
            else:
                print(line, flush=True)
            if line.startswith("err"):
                status = 1
    if a.listen:
        for line in b.lines(a.listen):
            if line.startswith("rx ") and a.json:
                print(json.dumps(parse_rx(line)), flush=True)
            else:
                print(line, flush=True)
    sys.exit(status)


if __name__ == "__main__":
    main()
