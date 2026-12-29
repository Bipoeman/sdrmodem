#!/usr/bin/env python3
"""Print the release notes for one version from CHANGELOG.md.

    packaging/release-notes.py 0.2.0            notes + download guide (GitHub release body)
    packaging/release-notes.py v0.2.0 --plain   the CHANGELOG section only
    packaging/release-notes.py --versions       every released version in CHANGELOG.md

Exits with status 1 if CHANGELOG.md has no section for the version.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
HEADING = re.compile(r"^## \[([^\]]+)\]")

DOWNLOADS = """
### Downloads

| System | File |
|---|---|
| Linux PC (x86_64) | `sdrmodem-{tag}-linux-x86_64.AppImage`: `chmod +x` it and run; `--install-desktop` adds a menu entry |
| Raspberry Pi 4/5, 64-bit OS | `sdrmodem-{tag}-linux-aarch64.AppImage` |
| Linux, installed with `install.sh` (servers, systemd, udev rule) | `sdrmodem-{tag}-linux-<arch>.tar.gz` |
| macOS (Apple silicon) | `sdrmodem-{tag}-macos-arm64.dmg`: open it, drag sdrmodem to Applications |
| Windows | `sdrmodem-{tag}-windows-x86_64-setup.exe` (or the `.zip`) |

`SHA256SUMS` lists the checksum of every file. The macOS app is not notarized: the first time,
right-click it and choose Open. On Windows, RTL-SDR and Airspy need the WinUSB driver once
(Start menu → sdrmodem USB driver (Zadig)).
"""


def sections(text):
    out, name, buf = {}, None, []
    for line in text.splitlines():
        m = HEADING.match(line)
        if m or line.startswith("[") and "]: " in line:
            if name is not None:
                out[name] = "\n".join(buf).strip()
            name, buf = (m.group(1), []) if m else (None, [])
            continue
        if name is not None:
            buf.append(line)
    if name is not None:
        out[name] = "\n".join(buf).strip()
    return out


def main(argv):
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    secs = sections(text)
    if argv[1:2] == ["--versions"]:
        for v in secs:
            if v != "Unreleased":
                print(v)
        return 0
    if len(argv) < 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    version = argv[1].removeprefix("refs/tags/").removeprefix("v")
    body = secs.get(version)
    if not body:
        print(f"CHANGELOG.md has no section for {version}", file=sys.stderr)
        return 1
    print(body)
    if "--plain" not in argv:
        print(DOWNLOADS.format(tag="v" + version))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
