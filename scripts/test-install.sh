#!/bin/sh
# Tries site/install.sh and the packages in dist/ on clean systems, in containers. The
# releases come from a local folder and are signed with a key made for the occasion.
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" != --inside ]; then
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    mkdir "$work/release"
    cp dist/covo* dist/SHA256SUMS.txt "$work/release"
    openssl genpkey -algorithm ed25519 -out "$work/key" 2> /dev/null
    public=$(openssl pkey -in "$work/key" -pubout -outform DER | tail -c 32 | openssl base64 -A)
    openssl pkeyutl -sign -inkey "$work/key" -rawin -in "$work/release/SHA256SUMS.txt" |
        openssl base64 -A > "$work/release/SHA256SUMS.txt.sig"
    sed "s|^PUBLIC_KEY=.*|PUBLIC_KEY=\"$public\"|" site/install.sh > "$work/install.sh"
    cp scripts/test-install.sh "$work/test.sh"
    rm "$work/key"
    chmod -R a+rX "$work"

    apt='apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends'
    tools='curl openssl xvfb xauth dbus dbus-x11 procps'
    pids=
    # try <name> <image> <what to install> <kind of test>
    try() {
        (
            printf 'FROM %s\nRUN %s\n' "$2" "$3" | docker build -q -t "covo-test-$1" - > /dev/null
            docker run --rm --init -v "$work:/work:ro" "covo-test-$1" sh /work/test.sh --inside "$4"
        ) > "$work/$1.log" 2>&1 &
        pids="$pids $1:$!"
    }
    try debian13 debian:13 "$apt $tools libadwaita-1-0 libglib2.0-bin adwaita-icon-theme" full
    try ubuntu2604 ubuntu:26.04 "$apt $tools libadwaita-1-0 libglib2.0-bin adwaita-icon-theme" full
    try fedora42 fedora:42 'dnf install -y -q curl openssl xorg-x11-server-Xvfb xorg-x11-xauth dbus-x11 dbus-daemon procps-ng libadwaita diffutils' full
    try ubuntu2404 ubuntu:24.04 "$apt $tools libadwaita-1-0" old
    try deb debian:13 "$apt curl openssl xvfb xauth dbus-x11 procps" deb
    failed=0
    for pid in $pids; do
        name=${pid%:*}
        if wait "${pid#*:}"; then echo "ok      $name"; else
            failed=1
            echo "FAILED  $name"
            tail -n 40 "$work/$name.log" | sed 's/^/    /'
        fi
    done
    exit $failed
fi

fail() { echo "FAILED: $*" >&2; exit 1; }
mkdir -p /fake /release
cp /work/release/* /release
cat > /fake/curl <<'CURL'
#!/bin/sh
while [ $# -gt 1 ]; do [ "$1" = -o ] && out=$2; shift; done
cp "/release/${1##*/}" "$out"
CURL
chmod -R a+rwX /fake /release
chmod +x /fake/curl
export PATH="/fake:$PATH"

# The window opens and its daemon answers.
starts() {
    cat > /tmp/start.sh <<START
export XDG_RUNTIME_DIR=/tmp/run-\$(id -u) GDK_BACKEND=x11 GSK_RENDERER=cairo NO_AT_BRIDGE=1
mkdir -p -m 700 "\$XDG_RUNTIME_DIR"
"$1" > /tmp/covo.log 2>&1 &
window=\$!
for _ in \$(seq 40); do
    [ -S "\$XDG_RUNTIME_DIR/covo/daemon.sock" ] && break
    sleep 0.25
done
sleep 3
kill -0 \$window || { cat /tmp/covo.log; exit 1; }
[ -S "\$XDG_RUNTIME_DIR/covo/daemon.sock" ] || { echo "no daemon"; cat /tmp/covo.log; exit 1; }
gdbus call --session --dest io.github.twoojoo.Covo --object-path /io/github/twoojoo/Covo \
    --method org.gtk.Actions.List | grep -q new-tab || { echo "not on D-Bus"; exit 1; }
gdbus call --session --dest io.github.twoojoo.Covo --object-path /io/github/twoojoo/Covo \
    --method org.gtk.Actions.Activate new-tab '[]' '{}' > /dev/null
sleep 1
pgrep -P "\$(pgrep -x covod)" > /dev/null || { echo "no terminal"; exit 1; }
kill \$window; pkill -x covod
START
    chmod 755 /tmp/start.sh
    $2 xvfb-run -a dbus-run-session -- sh /tmp/start.sh || fail "$1 does not start"
}

if [ "$2" = deb ]; then
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends /release/covo_*.deb
    /usr/bin/covo --version
    /usr/bin/covo project | grep -q home || fail "no projects"
    [ -e /usr/share/bash-completion/completions/covo ] || fail "no completion"
    [ -e /usr/lib/systemd/user/covo.service ] || fail "no service"
    useradd -m someone
    starts /usr/bin/covo "runuser -u someone --"
    sh /work/install.sh | tee /tmp/out
    grep -q 'Downloading covo_.*deb' /tmp/out || fail "the script did not update the package"
    [ ! -e "$HOME/.local/bin/covo" ] || fail "installed twice"
    apt-get remove -y -qq covo
    [ ! -e /usr/bin/covo ] || fail "still there"
    exit
fi

useradd -m -d "/home/some & one" someone
as() { runuser -u someone -- env HOME="/home/some & one" PATH="$PATH" "$@"; }
home="/home/some & one"
refused() {
    if as sh /work/install.sh > /tmp/out 2>&1; then cat /tmp/out; fail "installed, expected: $1"; fi
    grep -q "$1" /tmp/out || { cat /tmp/out; fail "expected: $1"; }
}
nothing() { [ ! -e "$home/.local" ] || fail "something was installed"; }

if [ "$2" = old ]; then
    refused "It needs GNOME 48 or later"
    nothing
    exit
fi

archive=$(echo /release/covo-*-linux-amd64.tar.gz)
echo x >> "$archive"
refused "checksum mismatch"
cp /work/release/covo-* /release
echo "$(printf %064d 0)  covo-9.9.9-linux-amd64.tar.gz" >> /release/SHA256SUMS.txt
refused "not signed by the Covo release key"
cp /work/release/SHA256SUMS.txt /release
nothing

as sh /work/install.sh
as "$home/.local/bin/covo" --version
as "$home/.local/bin/covo" project | grep -q home || fail "no projects"
[ -s "$home/.local/share/bash-completion/completions/covo" ] || fail "no completion"
grep -qxF "Exec=\"$home/.local/bin/covo\"" "$home/.local/share/applications/io.github.twoojoo.Covo.desktop" || fail "wrong menu entry"
grep -qxF "ExecStart=\"$home/.local/bin/covod\"" "$home/.config/systemd/user/covo.service" || fail "wrong service"
starts "$home/.local/bin/covo" as

# A version that does not start leaves the one that works.
before=$(sha256sum < "$home/.local/bin/covo")
mkdir /tmp/broken
tar -xzf "$archive" -C /tmp/broken --strip-components=1
printf '#!/bin/sh\necho missing library\nexit 127\n' > /tmp/broken/covo
chmod -R a+rX /tmp/broken
if as sh /tmp/broken/setup.sh; then fail "a broken version was installed"; fi
[ "$before" = "$(sha256sum < "$home/.local/bin/covo")" ] || fail "the working version was replaced"

as sh /work/install.sh > /dev/null
as mkdir -p "$home/.config/covo" "$home/.local/share/covo"
as touch "$home/.config/covo/mine" "$home/.local/share/covo/mine"
as sh -c 'cat /work/install.sh | sh -s -- --remove'
[ -e "$home/.config/covo/mine" ] && [ -e "$home/.local/share/covo/mine" ] || fail "data deleted without --purge"
[ -z "$(find "$home/.local/bin" "$home/.local/share" "$home/.config/systemd" -type f -path '*ovo*' -not -path '*/share/covo/*')" ] || fail "files left"

# With the window open and a command running.
as sh /work/install.sh > /dev/null
if as sh /work/install.sh --purge > /dev/null 2>&1; then fail "--purge without --remove"; fi
cat > /tmp/purge.sh <<'PURGE'
export XDG_RUNTIME_DIR=/tmp/run-purge GDK_BACKEND=x11 GSK_RENDERER=cairo NO_AT_BRIDGE=1
mkdir -p -m 700 "$XDG_RUNTIME_DIR"
"$HOME/.local/bin/covo" > /tmp/purge.log 2>&1 &
window=$!
sleep 4
"$HOME/.local/bin/covo" run --folder / -- sleep 4321
sleep 2
pgrep -x sleep -a | grep -q 4321 || { echo "nothing runs"; exit 1; }
# No terminal to ask on.
if setsid -w sh /work/install.sh --remove; then echo "did not ask"; exit 1; fi
if setsid -w sh /work/install.sh --remove --purge; then echo "did not ask"; exit 1; fi
kill -0 $window && pgrep -x covod > /dev/null || { echo "stopped without asking"; exit 1; }
sh /work/install.sh --remove --purge --yes || exit 1
sleep 1
if kill -0 $window 2> /dev/null; then echo "window still open"; exit 1; fi
if pgrep -x covod || pgrep -x sleep -a | grep 4321; then echo "still running"; exit 1; fi
PURGE
chmod 755 /tmp/purge.sh
as xvfb-run -a dbus-run-session -- sh /tmp/purge.sh || { cat /tmp/purge.log; fail "purge"; }
[ -z "$(find "$home/.config" "$home/.local" -path '*ovo*')" ] || fail "purge left files"
