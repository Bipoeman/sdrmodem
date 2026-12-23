#!/usr/bin/env bash
# Collect the SDR driver DLLs for the Windows package. Run in an MSYS2 UCRT64 shell with
#   mingw-w64-ucrt-x86_64-{gcc,cmake,ninja,pkgconf,libusb,rtl-sdr,libiio} and git installed.
#
#   packaging/windows/bundle-sdr-libs.sh OUT_DIR
#
# librtlsdr and libiio (0.x API) come from MSYS2; libairspy (not packaged by MSYS2) is built
# from the pinned upstream release. Every MinGW DLL they depend on is copied too, so the
# directory next to sdrmodem.exe is self-contained.
set -euo pipefail

AIRSPY_TAG=v1.0.10

out=$(cygpath -u "${1:?usage: bundle-sdr-libs.sh OUT_DIR}")
mkdir -p "$out"
prefix=${MINGW_PREFIX:?run this in an MSYS2 UCRT64 shell}
work=$(mktemp -d)

git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$AIRSPY_TAG" \
    https://github.com/airspy/airspyone_host.git "$work/airspy"
# LIBUSB_LIBRARIES / THREADS_PTHREADS_WIN32_LIBRARY set: skips copying prebuilt DLLs from
# libs_win32 (MSVC layout); MinGW uses winpthreads.
cmake -S "$work/airspy" -B "$work/build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
    "-DLIBUSB_INCLUDE_DIR=$prefix/include/libusb-1.0" \
    "-DLIBUSB_LIBRARIES=$prefix/lib/libusb-1.0.dll.a" \
    -DTHREADS_PTHREADS_WIN32_LIBRARY=
cmake --build "$work/build" --target airspy
cp "$(find "$work" -name 'libairspy*.dll' | head -1)" "$out/libairspy.dll"

for lib in librtlsdr libiio; do
    f=$(ls "$prefix"/bin/$lib*.dll | head -1)
    cp "$f" "$out/$lib.dll"
done

# Transitive MinGW dependencies (system DLLs from C:\Windows are left alone).
for f in "$out"/*.dll; do
    ldd "$f" | awk '{print $3}' | grep -i "^$prefix/bin/" | while read -r dep; do
        [ -e "$out/$(basename "$dep")" ] || cp "$dep" "$out/"
    done
done
ls -la "$out"
