#!/bin/sh
# Install sdrmodem.app (Launchpad / Finder) and the sdrmodem command-line tool.
#
#   ./install.sh               app to /Applications, command link in /usr/local/bin (asks for sudo if needed)
#   ./install.sh --user        app to ~/Applications, command link in ~/.local/bin
#   ./install.sh --uninstall   remove (combine with --user as used to install)
set -eu

apps=/Applications
bindir=/usr/local/bin
uninstall=0
for a in "$@"; do
    case "$a" in
        --user) apps="$HOME/Applications"; bindir="$HOME/.local/bin" ;;
        --uninstall) uninstall=1 ;;
        -h|--help) sed -n '2,7p' "$0"; exit 0 ;;
        *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
done
sudo_if_needed() { if [ -w "$1" ]; then shift; "$@"; else shift; sudo "$@"; fi; }

if [ "$uninstall" = 1 ]; then
    [ -e "$apps/sdrmodem.app" ] && sudo_if_needed "$apps" rm -rf "$apps/sdrmodem.app"
    [ -L "$bindir/sdrmodem" ] && sudo_if_needed "$bindir" rm -f "$bindir/sdrmodem"
    echo "sdrmodem removed (profiles in ~/Library/Application Support/sdrmodem are kept)"
    exit 0
fi

here=$(cd "$(dirname "$0")" && pwd)
[ -d "$here/sdrmodem.app" ] || { echo "sdrmodem.app not found next to this script" >&2; exit 1; }
mkdir -p "$apps" 2>/dev/null || true
[ -e "$apps/sdrmodem.app" ] && sudo_if_needed "$apps" rm -rf "$apps/sdrmodem.app"
sudo_if_needed "$apps" cp -R "$here/sdrmodem.app" "$apps/"
# Downloaded archives are quarantined; the app is not notarized, so clear the flag.
sudo_if_needed "$apps" xattr -dr com.apple.quarantine "$apps/sdrmodem.app" 2>/dev/null || true
mkdir -p "$bindir" 2>/dev/null || sudo mkdir -p "$bindir"
sudo_if_needed "$bindir" ln -sf "$apps/sdrmodem.app/Contents/MacOS/sdrmodem" "$bindir/sdrmodem"

echo "Installed sdrmodem:"
echo "  application: $apps/sdrmodem.app (Launchpad / Spotlight)"
echo "  command:     $bindir/sdrmodem   (sdrmodem --help)"
case ":${PATH:-}:" in
    *":$bindir:"*) ;;
    *) echo "  note: $bindir is not on your PATH; add it to use 'sdrmodem' in a terminal" ;;
esac
