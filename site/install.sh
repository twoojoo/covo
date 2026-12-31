#!/bin/sh
# Installs or updates Covo to the latest release:
#
#   curl -fsSL https://twoojoo.github.io/covo/install.sh | sh
#   curl -fsSL https://twoojoo.github.io/covo/install.sh | sh -s -- --remove
#
# With "--remove --purge", projects, saved commands and history are deleted too. It asks
# before stopping what is running and before deleting; --yes goes ahead without asking.
#
# It goes in ~/.local, without root. When Covo is already installed as a .deb,
# that package is updated instead (sudo asks for the password).
#
# The download must match SHA256SUMS.txt; where OpenSSL 3 is available the
# signature of SHA256SUMS.txt (Covo release key) is verified too.
set -eu

RELEASE="https://github.com/twoojoo/covo/releases/latest/download"
PUBLIC_KEY="yVoE9zVU61CCxxHslEjZHi2u46O0Ueb9X8+z4JVUa7Q="

die() { printf 'covo: %s\n' "$*" >&2; exit 1; }
get() { curl -fL --proto =https "$@"; }
have() { command -v "$1" > /dev/null 2>&1; }

verify_signature() {
    case "$(openssl version 2> /dev/null || true)" in
        "OpenSSL "[3-9]*) ;;
        *) return 0 ;;
    esac
    get -sS -o "$tmp/sums.sig" "$RELEASE/SHA256SUMS.txt.sig" || die "can't download the release signature"
    # An ed25519 public key in PEM is a fixed prefix and the raw key.
    printf -- '-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA%s\n-----END PUBLIC KEY-----\n' "$PUBLIC_KEY" > "$tmp/key.pem"
    openssl base64 -d -A -in "$tmp/sums.sig" -out "$tmp/sums.raw" 2> /dev/null || die "the release signature is malformed"
    openssl pkeyutl -verify -pubin -inkey "$tmp/key.pem" -rawin -in "$tmp/sums" -sigfile "$tmp/sums.raw" > /dev/null 2>&1 ||
        die "the release is not signed by the Covo release key: nothing was installed"
}

# fetch <end of the name>: downloads that file of the release and verifies it; sets $file.
fetch() {
    get -sS -o "$tmp/sums" "$RELEASE/SHA256SUMS.txt" || die "can't reach the releases on GitHub"
    verify_signature
    name=$(sed -n 's/^[0-9a-f]\{64\} [ *]\(covo[-_][0-9A-Za-z._-]*\)$/\1/p' "$tmp/sums" | grep -e "$1\$" | head -n 1) || true
    [ -n "$name" ] || die "the latest release has no package for this system"
    file=$tmp/$name
    echo "Downloading $name"
    get --progress-bar -o "$file" "$RELEASE/$name" || die "download failed"
    want=$(awk -v n="$name" '$2 == n || $2 == "*" n { print $1 }' "$tmp/sums")
    got=$(sha256sum < "$file")
    [ "${got%% *}" = "$want" ] || die "checksum mismatch for $name: nothing was installed"
}

# In a function: a download cut halfway runs nothing.
main() {
    [ "$(uname -s)" = Linux ] || die "Covo is for GNOME on Linux"
    case "$(uname -m)" in
        x86_64 | amd64) ;;
        *) die "there is no package for $(uname -m) yet: build it from https://github.com/twoojoo/covo" ;;
    esac
    have curl || die "curl is needed"
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    chmod 755 "$tmp" # apt reads the package as another user

    if have dpkg-query && dpkg-query -W -f='${Status}' covo 2> /dev/null | grep -q "ok installed"; then
        [ $# = 0 ] || die "Covo is installed as a package. Remove it with: covo quit && sudo apt remove covo"
        fetch '_amd64\.deb'
        if [ "$(id -u)" = 0 ]; then apt-get install -y "$file"; else sudo apt-get install -y "$file"; fi
        echo "Close the Covo window and open it again to use this version."
        return
    fi
    # "curl … | sudo sh" would install in the home of root.
    if [ "$(id -u)" = 0 ] && [ -n "${SUDO_USER:-}" ]; then
        die "run the command without sudo: Covo is installed for your user"
    fi
    fetch '-linux-amd64\.tar\.gz'
    tar -xzf "$file" -C "$tmp"
    sh "${file%.tar.gz}/setup.sh" "$@" < /dev/null
}

main "$@"
