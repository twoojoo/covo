#!/bin/sh
# Install for the current user only. "./install.sh --remove" undoes it.
set -eu
cd "$(dirname "$0")"
bin=$HOME/.local/bin
share=${XDG_DATA_HOME:-$HOME/.local/share}
desktop=$share/applications/dev.covo.Covo.desktop
icon=$share/icons/hicolor/scalable/apps/dev.covo.Covo.svg
unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/covo.service

if [ "${1:-}" = --remove ]; then
    if systemctl --user is-active --quiet covo.service; then
        echo "Stop the terminals first: Menu > Stop everything and quit." >&2
        exit 1
    fi
    systemctl --user disable --quiet covo.service 2>/dev/null || true
    rm -f "$bin/covo" "$bin/covod" "$desktop" "$icon" "$unit"
    systemctl --user daemon-reload
    exit
fi

./build.sh build --release
daemon_changed=true
cmp -s target/release/covod "$bin/covod" && daemon_changed=false
install -Dm755 target/release/covo "$bin/covo"
install -Dm755 target/release/covod "$bin/covod"
install -Dm644 data/dev.covo.Covo.svg "$icon"
mkdir -p "$(dirname "$desktop")" "$(dirname "$unit")"
sed "s|@BIN@|$bin/covo|" data/dev.covo.Covo.desktop > "$desktop"
sed "s|@BIN@|$bin/covod|" data/covo.service > "$unit"
systemctl --user daemon-reload
update-desktop-database "$share/applications" 2>/dev/null || true

if $daemon_changed && systemctl --user is-active --quiet covo.service; then
    echo "Open terminals keep running on the previous daemon."
    echo "The new one starts after Menu > Stop everything and quit."
fi

# Reopen the window with the new version. This does not touch the terminals, except
# for versions without the daemon: those ask first if any command is running.
running() {
    gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
        --method org.freedesktop.DBus.NameHasOwner dev.covo.Covo 2>/dev/null | grep -q true
}
if running; then
    echo "Reopening the Covo window (if it asks to confirm, answer there)..."
    gdbus call --session --dest dev.covo.Covo --object-path /dev/covo/Covo \
        --method org.gtk.Actions.Activate quit '[]' '{}' > /dev/null
    tries=0
    while running && [ $tries -lt 60 ]; do sleep 0.5; tries=$((tries + 1)); done
    if running; then
        echo "Covo is still open: the new version starts once you quit and reopen it."
    else
        systemd-run --user --collect --quiet "$bin/covo"
        echo "Done."
    fi
fi
