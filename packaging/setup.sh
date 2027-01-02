#!/bin/sh
# Installs the Covo in this folder for the current user, without root, or updates it.
# Terminals keep running. "setup.sh --remove" uninstalls; with --purge it also deletes
# projects, saved commands and history. --yes does not ask.
set -eu
cd "$(dirname "$0")"
id=io.github.twoojoo.Covo
bin=$HOME/.local/bin
share=${XDG_DATA_HOME:-$HOME/.local/share}
desktop=$share/applications/$id.desktop
icon=$share/icons/hicolor/scalable/apps/$id.svg
metainfo=$share/metainfo/$id.metainfo.xml
doc=$share/doc/covo
completion=$share/bash-completion/completions/covo
unit=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/covo.service

have() { command -v "$1" > /dev/null 2>&1; }
refresh() {
    systemctl --user daemon-reload 2> /dev/null || true
    if have update-desktop-database; then
        update-desktop-database "$share/applications" 2> /dev/null || true
    fi
}

die() { echo "$*" >&2; exit 1; }

remove= purge= yes=
for option; do
    case $option in
        --remove) remove=1 ;;
        --purge) purge=1 ;;
        --yes | -y) yes=--yes ;;
        *) die "Unknown option $option: there are --remove, --purge and --yes." ;;
    esac
done
[ -n "$remove" ] || [ -z "$purge$yes" ] || die "--purge and --yes only go with --remove."

if [ -n "$remove" ]; then
    # Relative ones do not count, as for Covo itself.
    case ${XDG_CONFIG_HOME:-} in /*) config=$XDG_CONFIG_HOME/covo ;; *) config=$HOME/.config/covo ;; esac
    case ${XDG_DATA_HOME:-} in /*) data=$XDG_DATA_HOME/covo ;; *) data=$HOME/.local/share/covo ;; esac

    # Stopping everything would end this script too, halfway.
    if [ "${TERM_PROGRAM:-}" = covo ] || grep -qs '/covo\.service' /proc/self/cgroup; then
        die "This terminal belongs to Covo. Run the command from another one, such as GNOME's."
    fi
    if [ -n "$purge" ] && [ -z "$yes" ]; then
        (: < /dev/tty) 2> /dev/null || die "There is no terminal to ask for confirmation. To go ahead, add --yes."
        printf 'This deletes your projects, saved commands and history for good:\n  %s\n  %s\nDelete them and remove Covo? [y/N] ' \
            "$config" "$data" > /dev/tty
        read -r answer < /dev/tty || answer=
        case $answer in [yY] | [yY][eE][sS]) ;; *) die "Nothing was removed." ;; esac
    fi
    # The one of this package, as the installed one may not know how to quit.
    covo=./covo
    [ -x "$covo" ] || covo=$bin/covo
    if [ -x "$covo" ] && "$covo" --version > /dev/null 2>&1; then
        "$covo" quit $yes || die "Covo was not removed."
    elif systemctl --user is-active --quiet covo.service 2> /dev/null; then
        die "Stop the terminals first: Menu > Stop everything and quit."
    fi
    systemctl --user disable --quiet covo.service 2> /dev/null || true
    rm -f "$bin/covo" "$bin/covod" "$desktop" "$icon" "$metainfo" "$unit" "$completion"
    rm -f "$doc/LICENSE" "$doc/THIRD_PARTY_NOTICES.txt"
    rmdir "$doc" 2> /dev/null || true
    refresh
    if [ -n "$purge" ]; then
        rm -rf "$config" "$data"
        echo "Covo removed, with its projects, commands and history."
    else
        echo "Covo removed. Projects, commands and history are still in:"
        echo "  $config"
        echo "  $data"
        echo "To delete them too, run this again with --purge."
    fi
    exit
fi

# Tried first: a version that cannot start here must not replace one that works.
if ! version=$(./covo --version 2>&1) || ! ./covod --version > /dev/null; then
    echo "$version" >&2
    echo "Covo does not start on this system, so nothing was installed." >&2
    echo "It needs GNOME 48 or later: GTK 4.18, libadwaita 1.7 and glibc 2.39." >&2
    exit 1
fi

mkdir -p "$bin" "$doc"
# Renamed into place, as the programs may be running.
for program in covo covod; do
    install -m755 "$program" "$bin/.$program.new"
    mv -f "$bin/.$program.new" "$bin/$program"
done
install -Dm644 "$id.svg" "$icon"
install -Dm644 "$id.metainfo.xml" "$metainfo"
install -m644 LICENSE "$doc/LICENSE"
mkdir -p "$(dirname "$completion")"
./covo completion bash > "$completion"
[ ! -e THIRD_PARTY_NOTICES.txt ] || install -m644 THIRD_PARTY_NOTICES.txt "$doc/"
mkdir -p "$(dirname "$desktop")" "$(dirname "$unit")"
path=$(printf %s "$bin" | sed 's/[&|\\]/\\&/g')
sed "s|@BIN@|$path/covo|" "$id.desktop" > "$desktop"
sed "s|@BIN@|$path/covod|" covo.service > "$unit"
refresh
echo "Installed $version in $bin"

# Reopen the window with the new version. This does not touch the terminals.
running() {
    gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
        --method org.freedesktop.DBus.NameHasOwner "$id" 2> /dev/null | grep -q true
}
reopen=
if running; then
    echo "Reopening the Covo window..."
    gdbus call --session --dest "$id" --object-path "/$(echo "$id" | tr . /)" \
        --method org.gtk.Actions.Activate quit '[]' '{}' > /dev/null
    tries=0
    while running && [ $tries -lt 60 ]; do sleep 0.5; tries=$((tries + 1)); done
    reopen=1
fi
# The background service too becomes the new version, with its terminals open.
if ! "$bin/covo" --finish-update 2> /dev/null; then
    echo "Open terminals keep running on the previous version of the background service."
    echo "The new one starts after Menu > Stop everything and quit, or: covo quit"
fi
if [ -z "$reopen" ]; then
    echo "Start it from the applications menu, or run: $bin/covo"
elif running; then
    echo "Covo is still open: the new version starts once you quit and reopen it."
else
    systemd-run --user --collect --quiet "$bin/covo"
fi
other=$(command -v covo || true)
if [ -n "$other" ] && [ "$other" != "$bin/covo" ]; then
    echo "Note: another copy comes first in your PATH: $other"
fi
