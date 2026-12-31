#!/bin/sh
# Builds the release in a container and packs it in dist/ as .tar.gz and .deb.
set -eu
cd "$(dirname "$0")/.."
if [ "${1:-}" != --inside ]; then
    docker build -q -t covo-build packaging > /dev/null
    mkdir -p target/release-build/cargo
    exec docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src \
        -e HOME=/tmp -e CARGO_HOME=/src/target/release-build/cargo \
        -e CARGO_TARGET_DIR=/src/target/release-build covo-build scripts/package.sh --inside
fi

id=io.github.twoojoo.Covo
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
grep -q "<release version=\"$version\"" "data/$id.metainfo.xml" ||
    { echo "data/$id.metainfo.xml does not mention version $version" >&2; exit 1; }
appstreamcli validate --no-net "data/$id.metainfo.xml"

# Without the paths of this machine.
export RUSTFLAGS="--remap-path-prefix=$CARGO_HOME=/cargo --remap-path-prefix=$PWD=/covo"
cargo build --release --locked
built=$CARGO_TARGET_DIR/release
rm -rf dist
name=covo-$version-linux-amd64
mkdir -p "dist/$name"
python3 scripts/notices.py > "dist/$name/THIRD_PARTY_NOTICES.txt"
cp "$built/covo" "$built/covod" data/covo.service "data/$id".* LICENSE packaging/setup.sh "dist/$name"

root=dist/deb
install -Dm755 -t "$root/usr/bin" "$built/covo" "$built/covod"
install -Dm644 -t "$root/usr/share/icons/hicolor/scalable/apps" "data/$id.svg"
install -Dm644 -t "$root/usr/share/metainfo" "data/$id.metainfo.xml"
install -Dm644 -t "$root/usr/share/doc/covo" "dist/$name/THIRD_PARTY_NOTICES.txt"
install -Dm644 data/completion.bash "$root/usr/share/bash-completion/completions/covo"
install -Dm644 LICENSE "$root/usr/share/doc/covo/copyright"
mkdir -p "$root/usr/share/applications" "$root/usr/lib/systemd/user" "$root/DEBIAN"
sed "s|\"@BIN@\"|/usr/bin/covo|" "data/$id.desktop" > "$root/usr/share/applications/$id.desktop"
sed "s|\"@BIN@\"|/usr/bin/covod|" data/covo.service > "$root/usr/lib/systemd/user/covo.service"
desktop-file-validate "$root/usr/share/applications/$id.desktop"
cat > "$root/DEBIAN/control" <<CONTROL
Package: covo
Version: $version
Architecture: amd64
Maintainer: twoojoo <twoojoo@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: libc6 (>= 2.39), libgcc-s1, libgtk-4-1 (>= 4.18), libadwaita-1-0 (>= 1.7), libglib2.0-bin
Recommends: systemd
Section: x11
Priority: optional
Homepage: https://github.com/twoojoo/covo
Description: Your commands, kept running
 A native GNOME app for terminals, services and scheduled jobs. They are grouped
 by project, keep running when the window is closed and leave a history of what
 they did.
CONTROL
dpkg-deb --root-owner-group --build "$root" "dist/covo_${version}_amd64.deb" > /dev/null
tar -C dist --owner=0 --group=0 --numeric-owner -czf "dist/$name.tar.gz" "$name"
rm -r "$root" "dist/$name"
cd dist
sha256sum covo* > SHA256SUMS.txt
ls -l
