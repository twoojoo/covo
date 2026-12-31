#!/bin/sh
# The key that signs releases. Keep the file private, out of the repository and backed up:
# without it, installed copies of install.sh refuse new releases.
#
#   scripts/key.sh new <file>    creates it and writes its public half in site/install.sh
#   scripts/key.sh sign <file>   signs dist/SHA256SUMS.txt
set -eu
umask 077
[ $# = 2 ] || { sed -n '2,6s/^# \{0,1\}//p' "$0"; exit 1; }
key=$(realpath -m "$2")
cd "$(dirname "$0")/.."
public() { openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | openssl base64 -A; }
case $1 in
    new)
        [ ! -e "$key" ] || { echo "$key exists already" >&2; exit 1; }
        case $key in "$PWD"/*) echo "Keep the key out of the repository" >&2; exit 1 ;; esac
        openssl genpkey -algorithm ed25519 -out "$key"
        sed -i "s|^PUBLIC_KEY=.*|PUBLIC_KEY=\"$(public)\"|" site/install.sh
        ;;
    sign)
        grep -qxF "PUBLIC_KEY=\"$(public)\"" site/install.sh ||
            { echo "site/install.sh expects another key" >&2; exit 1; }
        openssl pkeyutl -sign -inkey "$key" -rawin -in dist/SHA256SUMS.txt |
            openssl base64 -A > dist/SHA256SUMS.txt.sig
        chmod 644 dist/SHA256SUMS.txt.sig
        ;;
esac
