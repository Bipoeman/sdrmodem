#!/usr/bin/env bash
# Build the SDR driver libraries that sdrmodem loads at runtime, for bundling with a release.
#
#   packaging/build-sdr-libs.sh OUT_DIR [--with-libusb]
#
# Builds librtlsdr, libairspy and libiio (0.x API, with network + USB backends) from pinned
# upstream releases and copies the shared libraries into OUT_DIR:
#   Linux: librtlsdr.so.0 libairspy.so.0 libiio.so.0 (RUNPATH $ORIGIN; libxml2 linked in
#          statically; libusb-1.0.so.0 comes from the system — every distribution has it)
#   macOS: lib*.dylib incl. libusb, with install names rewritten to @loader_path
#          (self-contained; deployment target 11.0)
# --with-libusb builds libusb too (always on macOS; on Linux only needed without
# libusb-1.0-0-dev — the built copy is then not bundled).
# Needs: cmake, a C compiler, make, curl, git, pkg-config.
set -euo pipefail

RTLSDR_TAG=v2.0.3
# libairspy: upstream commit after v1.0.10 (no newer tag). It carries the fixes to the
# stop/close sequence (sdrmodem crashed on Stop on Windows with v1.0.10) and the C23 build fix.
AIRSPY_REV=fc61ab6be57ed61f0e2bdd9c6dfae74cacef57d0
LIBIIO_TAG=v0.26
LIBXML2_TAG=v2.14.6
LIBUSB_VER=1.0.29

out_arg=${1:?usage: build-sdr-libs.sh OUT_DIR [--with-libusb]}
shift
with_libusb=0
for a in "$@"; do
    case "$a" in
        --with-libusb) with_libusb=1 ;;
        *) echo "unknown option: $a" >&2; exit 2 ;;
    esac
done
mkdir -p "$out_arg"
out=$(cd "$out_arg" && pwd)
os=$(uname -s)
[ "$os" = Darwin ] && with_libusb=1
work=${WORK:-$(mktemp -d)}
src=$work/src
prefix=$work/prefix
mkdir -p "$src" "$prefix"
jobs=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)
export PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"

cmake_args=(-DCMAKE_BUILD_TYPE=Release "-DCMAKE_INSTALL_PREFIX=$prefix" "-DCMAKE_PREFIX_PATH=$prefix"
    -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_POLICY_VERSION_MINIMUM=3.5)
if [ "$os" = Darwin ]; then
    export MACOSX_DEPLOYMENT_TARGET=11.0
    cmake_args+=(-DCMAKE_OSX_DEPLOYMENT_TARGET=11.0)
else
    cmake_args+=('-DCMAKE_INSTALL_RPATH=$ORIGIN' -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON)
fi

fetch() { # name url tag-or-commit
    [ -d "$src/$1" ] && return
    if [[ $3 =~ ^[0-9a-f]{40}$ ]]; then
        git init --quiet "$src/$1"
        git -C "$src/$1" fetch --quiet --depth 1 "$2" "$3"
        git -C "$src/$1" -c advice.detachedHead=false checkout --quiet FETCH_HEAD
    else
        git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$3" "$2" "$src/$1"
    fi
}
build() { # name [cmake args...]
    local name=$1
    shift
    cmake -S "$src/$name" -B "$work/build-$name" "${cmake_args[@]}" "$@" >"$work/$name.log" 2>&1 ||
        { tail -40 "$work/$name.log"; exit 1; }
    cmake --build "$work/build-$name" -j "$jobs" >>"$work/$name.log" 2>&1 ||
        { tail -40 "$work/$name.log"; exit 1; }
    cmake --install "$work/build-$name" >>"$work/$name.log" 2>&1
    echo "built $name"
}

if [ "$with_libusb" = 1 ]; then
    if [ ! -d "$src/libusb-$LIBUSB_VER" ]; then
        curl -fsSL "https://github.com/libusb/libusb/releases/download/v$LIBUSB_VER/libusb-$LIBUSB_VER.tar.bz2" |
            tar xj -C "$src"
    fi
    (cd "$src/libusb-$LIBUSB_VER" &&
        ./configure --prefix="$prefix" --disable-static $([ "$os" = Linux ] && echo --disable-udev) >"$work/libusb.log" 2>&1 &&
        make -j "$jobs" >>"$work/libusb.log" 2>&1 && make install >>"$work/libusb.log" 2>&1) ||
        { tail -40 "$work/libusb.log"; exit 1; }
    echo "built libusb"
fi

fetch rtl-sdr https://gitea.osmocom.org/sdr/rtl-sdr.git "$RTLSDR_TAG"
# Detach the kernel DVB driver automatically, so no blacklisting is needed.
build rtl-sdr -DDETACH_KERNEL_DRIVER=ON -DINSTALL_UDEV_RULES=OFF -DBUILD_SHARED_LIBS=ON

fetch airspyone_host https://github.com/airspy/airspyone_host.git "$AIRSPY_REV"
build airspyone_host -DINSTALL_UDEV_RULES=OFF

dnssd=OFF
if [ "$os" = Linux ]; then
    # Static, minimal libxml2 inside libiio: libxml2's soname differs between distributions.
    fetch libxml2 https://github.com/GNOME/libxml2.git "$LIBXML2_TAG"
    build libxml2 -DBUILD_SHARED_LIBS=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
        -DLIBXML2_WITH_ICU=OFF -DLIBXML2_WITH_ICONV=OFF -DLIBXML2_WITH_LZMA=OFF -DLIBXML2_WITH_ZLIB=OFF \
        -DLIBXML2_WITH_PYTHON=OFF -DLIBXML2_WITH_PROGRAMS=OFF -DLIBXML2_WITH_TESTS=OFF \
        -DLIBXML2_WITH_HTTP=OFF -DLIBXML2_WITH_MODULES=OFF -DLIBXML2_WITH_DOCS=OFF
else
    dnssd=ON # Bonjour is part of macOS
fi
fetch libiio https://github.com/analogdevicesinc/libiio.git "$LIBIIO_TAG"
build libiio -DWITH_USB_BACKEND=ON -DWITH_NETWORK_BACKEND=ON -DWITH_XML_BACKEND=ON \
    -DWITH_LOCAL_BACKEND=OFF -DWITH_SERIAL_BACKEND=OFF -DHAVE_DNS_SD=$dnssd -DWITH_ZSTD=OFF \
    -DWITH_IIOD=OFF -DWITH_TESTS=OFF -DWITH_DOC=OFF -DPYTHON_BINDINGS=OFF -DCSHARP_BINDINGS=OFF \
    -DINSTALL_UDEV_RULE=OFF -DOSX_FRAMEWORK=OFF -DOSX_PACKAGE=OFF -DENABLE_PACKAGING=OFF

if [ "$os" = Linux ]; then
    for lib in librtlsdr libairspy libiio; do
        f=$(ls "$prefix"/lib/$lib.so.* | head -1)
        soname=$(readelf -d "$f" | sed -n 's/.*SONAME.*\[\(.*\)\].*/\1/p')
        cp -L "$prefix/lib/$soname" "$out/$soname"
        strip --strip-unneeded "$out/$soname"
    done
else
    for lib in librtlsdr libairspy libiio libusb-1.0; do
        f=$(ls "$prefix"/lib/$lib*.dylib | head -1)
        name=$(basename "$(otool -D "$f" | tail -1)")
        cp -L "$prefix/lib/$name" "$out/$name"
        chmod u+w "$out/$name"
        install_name_tool -id "@rpath/$name" "$out/$name"
    done
    # Point every dependency on a bundled library at the copy next to it.
    for f in "$out"/*.dylib; do
        otool -L "$f" | tail -n +2 | awk '{print $1}' | while read -r dep; do
            base=$(basename "$dep")
            if [ "$base" != "$(basename "$f")" ] && [ -e "$out/$base" ]; then
                install_name_tool -change "$dep" "@loader_path/$base" "$f"
            fi
        done
        codesign --force --sign - "$f"
    done
    # Fail if anything still points outside the bundle or the system.
    if otool -L "$out"/*.dylib | grep -E '^\s+/(opt|usr/local)/'; then
        echo "bundled libraries still reference non-system paths" >&2
        exit 1
    fi
fi
ls -la "$out"
