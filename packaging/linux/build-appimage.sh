#!/bin/sh
# Build sdrmodem-<tag>-linux-<arch>.AppImage from a packaged release folder.
#
#   packaging/linux/build-appimage.sh <pkg dir> <arch: x86_64|aarch64> <output.AppImage>
#
# <pkg dir> is the Linux release folder: sdrmodem, lib/ (bundled SDR libraries), icons/,
# sdrmodem.desktop, README.md, LICENSE, profiles/. appimagetool and the AppImage runtime are
# downloaded at pinned versions and checked against their SHA-256 (set APPIMAGE_TOOLS to a
# folder that already holds them to skip the download).
#
# Inside the AppImage the program is usr/bin/sdrmodem and the libraries usr/lib/sdrmodem, the
# layout sdrmodem already searches (../lib/sdrmodem next to the executable).
set -eu

pkg=$(cd "${1:?package folder}" && pwd)
arch=${2:?arch}
out=${3:?output file}
case "$arch" in
    x86_64)
        tool_sha=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
        rt_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64)
        tool_sha=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
        rt_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
    *) echo "unsupported arch: $arch" >&2; exit 2 ;;
esac
TOOL_URL=https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-$arch.AppImage
RT_URL=https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() { # url sha dest
    name=$(basename "$1")
    if [ -n "${APPIMAGE_TOOLS:-}" ] && [ -f "$APPIMAGE_TOOLS/$name" ]; then
        cp "$APPIMAGE_TOOLS/$name" "$3"
    else
        curl -fsSL --retry 3 -o "$3" "$1"
    fi
    echo "$2  $3" | sha256sum -c --quiet - || { echo "checksum mismatch: $name" >&2; exit 1; }
}
fetch "$TOOL_URL" "$tool_sha" "$work/appimagetool"
fetch "$RT_URL" "$rt_sha" "$work/runtime"
chmod +x "$work/appimagetool"

app="$work/sdrmodem.AppDir"
mkdir -p "$app/usr/bin" "$app/usr/lib/sdrmodem" "$app/usr/share/applications" \
    "$app/usr/share/doc/sdrmodem" "$app/usr/share/icons/hicolor/scalable/apps"
install -m 755 "$pkg/sdrmodem" "$app/usr/bin/sdrmodem"
if [ -d "$pkg/lib" ]; then cp -a "$pkg/lib/." "$app/usr/lib/sdrmodem/"; fi
for s in 16 24 32 48 64 128 256 512; do
    install -D -m 644 "$pkg/icons/sdrmodem-$s.png" "$app/usr/share/icons/hicolor/${s}x${s}/apps/sdrmodem.png"
done
install -m 644 "$pkg/icons/sdrmodem.svg" "$app/usr/share/icons/hicolor/scalable/apps/sdrmodem.svg"
install -m 644 "$pkg/sdrmodem.desktop" "$app/sdrmodem.desktop"
install -m 644 "$pkg/sdrmodem.desktop" "$app/usr/share/applications/sdrmodem.desktop"
install -m 644 "$pkg/icons/sdrmodem-256.png" "$app/sdrmodem.png"
ln -s sdrmodem.png "$app/.DirIcon"
ln -s usr/bin/sdrmodem "$app/AppRun"
cp "$pkg/README.md" "$pkg/LICENSE" "$app/usr/share/doc/sdrmodem/"
if [ -d "$pkg/profiles" ]; then cp -r "$pkg/profiles" "$app/usr/share/doc/sdrmodem/profiles"; fi

# appimagetool is itself an AppImage: extract-and-run avoids needing FUSE on the build machine.
ARCH=$arch APPIMAGE_EXTRACT_AND_RUN=1 "$work/appimagetool" --no-appstream \
    --runtime-file "$work/runtime" "$app" "$out"
chmod 755 "$out"
echo "built $out"
