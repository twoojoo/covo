#!/bin/sh
# Build covo. Uses the system GTK development files when installed
# (sudo apt install libadwaita-1-dev); otherwise unpacks them into .sysroot,
# without root and without touching the system.
set -eu
cd "$(dirname "$0")"

if ! pkg-config --exists libadwaita-1; then
    lib=usr/lib/$(gcc -dumpmachine)
    if [ ! -e .sysroot/ready ]; then
        mkdir -p .sysroot/debs
        packages=$(LC_ALL=C apt-get install -s libadwaita-1-dev | awk '/^Inst/ { print $2 }')
        (cd .sysroot/debs && apt-get download $packages)
        for deb in .sysroot/debs/*.deb; do dpkg-deb -x "$deb" .sysroot; done
        # Development links point to libraries that live in the real system.
        for link in .sysroot/"$lib"/*.so; do
            [ -e "$link" ] || ln -sf "/$lib/$(basename "$(readlink "$link")")" "$link"
        done
        touch .sysroot/ready
    fi
    export PKG_CONFIG_PATH="$PWD/.sysroot/$lib/pkgconfig:$PWD/.sysroot/usr/share/pkgconfig"
    export RUSTFLAGS="-L native=$PWD/.sysroot/$lib"
fi
[ $# -gt 0 ] || set -- build --release
exec cargo "$@"
