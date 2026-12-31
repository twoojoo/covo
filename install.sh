#!/bin/sh
# Build and install for the current user only. "./install.sh --remove" undoes it.
set -eu
cd "$(dirname "$0")"
[ "${1:-}" != --remove ] || exec sh packaging/setup.sh --remove
./build.sh build --release
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp target/release/covo target/release/covod data/covo.service data/io.github.twoojoo.Covo.* \
    LICENSE packaging/setup.sh "$stage"
sh "$stage/setup.sh"
