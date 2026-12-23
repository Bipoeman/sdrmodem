#!/bin/sh
# Install sdrmodem as a desktop application (menu entry + icon) and as a command-line tool.
#
#   ./install.sh               per user:    ~/.local/bin, ~/.local/share/applications, icons
#   sudo ./install.sh --system system-wide: /usr/local (the systemd unit expects this path),
#                              plus a udev rule so users can open RTL-SDR / Airspy / Pluto USB
#   ./install.sh --prefix DIR  any prefix
#   ./install.sh --uninstall   remove (combine with --system / --prefix as used to install)
#
# Works from a release archive (files next to this script) and from a source checkout after
# `cargo build --release` (packaging/linux/install.sh).
set -eu

prefix="${HOME:-}/.local"
uninstall=0
while [ $# -gt 0 ]; do
    case "$1" in
        --system) prefix=/usr/local ;;
        --prefix) shift; prefix="${1:?--prefix needs a directory}" ;;
        --uninstall) uninstall=1 ;;
        -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
    shift
done

here=$(cd "$(dirname "$0")" && pwd)
first() { for f in "$@"; do [ -e "$f" ] && { echo "$f"; return 0; }; done; return 1; }

bindir="$prefix/bin"
libdir="$prefix/lib/sdrmodem"
appdir="$prefix/share/applications"
icondir="$prefix/share/icons/hicolor"
sizes="16 24 32 48 64 128 256 512"

refresh() {
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$appdir" 2>/dev/null || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$icondir" 2>/dev/null || true
}

if [ "$uninstall" = 1 ]; then
    rm -f "$bindir/sdrmodem" "$appdir/sdrmodem.desktop" "$icondir/scalable/apps/sdrmodem.svg"
    rm -rf "$libdir"
    if [ "$prefix" = /usr/local ] && [ -e /etc/udev/rules.d/60-sdrmodem.rules ]; then
        rm -f /etc/udev/rules.d/60-sdrmodem.rules
        udevadm control --reload-rules 2>/dev/null || true
    fi
    for s in $sizes; do rm -f "$icondir/${s}x${s}/apps/sdrmodem.png"; done
    refresh
    echo "sdrmodem removed from $prefix (profiles in ~/.config/sdrmodem are kept)"
    exit 0
fi

bin=$(first "$here/sdrmodem" "$here/../../target/release/sdrmodem") || {
    echo "sdrmodem binary not found (in a source checkout run: cargo build --release)" >&2
    exit 1
}
icons=$(first "$here/icons" "$here/../../assets/icon") || { echo "icons not found" >&2; exit 1; }
desktop=$(first "$here/sdrmodem.desktop") || { echo "sdrmodem.desktop not found" >&2; exit 1; }

install -d "$bindir" "$appdir" "$icondir/scalable/apps"
install -m 755 "$bin" "$bindir/sdrmodem"
# SDR driver libraries bundled in release archives (lib/), found by sdrmodem in ../lib/sdrmodem.
if [ -d "$here/lib" ]; then
    rm -rf "$libdir"
    install -d "$libdir"
    for f in "$here"/lib/*; do install -m 644 "$f" "$libdir/"; done
fi
for s in $sizes; do
    install -d "$icondir/${s}x${s}/apps"
    install -m 644 "$icons/sdrmodem-$s.png" "$icondir/${s}x${s}/apps/sdrmodem.png"
done
install -m 644 "$icons/sdrmodem.svg" "$icondir/scalable/apps/sdrmodem.svg"
# Absolute Exec path: ~/.local/bin is not always on the desktop session's PATH.
sed "s|^Exec=.*|Exec=$bindir/sdrmodem|" "$desktop" > "$appdir/sdrmodem.desktop"
chmod 644 "$appdir/sdrmodem.desktop"
refresh
udev=""
if [ "$prefix" = /usr/local ] && [ -d /etc/udev/rules.d ] && [ -w /etc/udev/rules.d ]; then
    rules=$(first "$here/60-sdrmodem.rules") && {
        install -m 644 "$rules" /etc/udev/rules.d/60-sdrmodem.rules
        udevadm control --reload-rules 2>/dev/null && udevadm trigger --subsystem-match=usb 2>/dev/null || true
        udev=yes
    }
fi

echo "Installed sdrmodem $("$bindir/sdrmodem" --version 2>/dev/null | cut -d' ' -f2) to $prefix"
echo "  application: sdrmodem in the desktop menu"
echo "  command:     $bindir/sdrmodem   (sdrmodem --help)"
case ":${PATH:-}:" in
    *":$bindir:"*) ;;
    *) echo "  note: $bindir is not on your PATH; add it to use 'sdrmodem' in a terminal" ;;
esac
if [ -d "$libdir" ]; then
    echo "  SDR drivers: bundled RTL-SDR, Airspy and libiio (Pluto) libraries in $libdir"
else
    echo "  SDR drivers: none bundled (source build); install librtlsdr / libairspy / libiio"
fi
if [ -n "$udev" ]; then
    echo "  USB access:  udev rule installed (replug the SDRs once)"
else
    echo "  USB access:  for non-root access to USB SDRs run once: sudo ./install.sh --system"
    echo "               (or copy 60-sdrmodem.rules to /etc/udev/rules.d/)"
fi
