#!/bin/sh
# Build and install for the current user only. "./install.sh --remove" undoes it,
# and with --purge it also deletes projects, saved commands and history.
set -eu
cd "$(dirname "$0")"
[ $# = 0 ] || exec sh packaging/setup.sh "$@"
./build.sh build --release
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cp target/release/covo target/release/covod data/covo.service data/io.github.twoojoo.Covo.* \
    LICENSE packaging/setup.sh "$stage"
sh "$stage/setup.sh"
