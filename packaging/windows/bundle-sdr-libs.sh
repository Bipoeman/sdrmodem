#!/usr/bin/env bash
# Collect the SDR driver DLLs for the Windows package. Run in an MSYS2 UCRT64 shell with
#   mingw-w64-ucrt-x86_64-{gcc,cmake,ninja,pkgconf,libusb,rtl-sdr,libiio} and git installed.
#
#   packaging/windows/bundle-sdr-libs.sh OUT_DIR
#
# librtlsdr and libiio (0.x API) come from MSYS2; libairspy (not packaged by MSYS2) is built
# from a pinned upstream commit. Every MinGW DLL they depend on is copied too, so the
# directory next to sdrmodem.exe is self-contained.
set -Eeuo pipefail

# In GitHub Actions, report failures as annotations (visible without access to the job log).
annotate() { # message, then the tail of a log file if given
    local msg=$1
    if [ -n "${2:-}" ] && [ -f "$2" ]; then msg+=$'\n'"$(tail -40 "$2")"; fi
    msg=${msg//'%'/'%25'}
    msg=${msg//$'\r'/'%0D'}
    msg=${msg//$'\n'/'%0A'}
    echo "::error title=bundle-sdr-libs::$msg"
}
trap 'annotate "line $LINENO: $BASH_COMMAND"' ERR
run() { # log-name command...: run quietly, show + annotate the output on failure
    local log="$work/$1.log"
    shift
    if ! "$@" >"$log" 2>&1; then
        cat "$log"
        annotate "$* failed" "$log"
        trap - ERR
        exit 1
    fi
}

# Same libairspy commit as packaging/build-sdr-libs.sh (fixes the crash on Stop seen with v1.0.10).
AIRSPY_REV=fc61ab6be57ed61f0e2bdd9c6dfae74cacef57d0

out=$(cygpath -u "${1:?usage: bundle-sdr-libs.sh OUT_DIR}")
mkdir -p "$out"
prefix=${MINGW_PREFIX:?run this in an MSYS2 UCRT64 shell}
work=$(mktemp -d)

run airspy-init git init --quiet "$work/airspy"
run airspy-fetch git -C "$work/airspy" fetch --quiet --depth 1 https://github.com/airspy/airspyone_host.git "$AIRSPY_REV"
run airspy-checkout git -C "$work/airspy" -c advice.detachedHead=false checkout --quiet FETCH_HEAD
# LIBUSB_LIBRARIES / THREADS_PTHREADS_WIN32_LIBRARY set: skips copying prebuilt DLLs from
# libs_win32 (MSVC layout); MinGW uses winpthreads.
# C11: airspy.c does `typedef int bool`, an error in GCC 15+'s default C23.
# MSYS2's cmake is a native Windows program: give it Windows-style (C:/...) paths.
wprefix=$(cygpath -m "$prefix")
run airspy-configure cmake -S "$(cygpath -m "$work/airspy")" -B "$(cygpath -m "$work/build")" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_POLICY_VERSION_MINIMUM=3.5 \
    -DCMAKE_C_STANDARD=11 -DCMAKE_C_EXTENSIONS=ON \
    "-DLIBUSB_INCLUDE_DIR=$wprefix/include/libusb-1.0" \
    "-DLIBUSB_LIBRARIES=$wprefix/lib/libusb-1.0.dll.a" \
    -DTHREADS_PTHREADS_WIN32_LIBRARY=
run airspy-build cmake --build "$(cygpath -m "$work/build")" --target airspy
dll=$(find "$work/build" -name '*airspy*.dll' | head -1)
[ -n "$dll" ] || { annotate "no airspy DLL built: $(find "$work/build" -name '*.dll' -o -name '*.a' | tr '\n' ' ')"; exit 1; }
cp "$dll" "$out/libairspy.dll"

for lib in librtlsdr libiio; do
    f=$(ls "$prefix"/bin/*"${lib#lib}"*.dll 2>/dev/null | head -1 || true)
    [ -n "$f" ] || { annotate "$lib DLL not in $prefix/bin: $(ls "$prefix"/bin/*.dll | grep -iE 'rtl|iio' | tr '\n' ' ')"; exit 1; }
    cp "$f" "$out/$lib.dll"
done

# Transitive MinGW dependencies (system DLLs from C:\Windows are left alone).
for f in "$out"/*.dll; do
    { ldd "$f" || true; } | awk '{print $3}' | { grep -i "^$prefix/bin/" || true; } | while read -r dep; do
        [ -e "$out/$(basename "$dep")" ] || cp "$dep" "$out/"
    done
done
ls -la "$out"
