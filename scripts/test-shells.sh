#!/bin/sh
# Runs the tests in a container that has all the shells Covo works with: here some may be
# missing, and their tests are skipped.
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" = --inside ]; then
    shift
    cargo test --locked --no-run
    # As a user could have them.
    configure() {
        mkdir -p "$1/.config/fish" "$2"
        echo 'MARK=envrc; PROMPT_COMMAND=false' > "$1/.bashrc"
        echo 'set -g MARK envrc; function mine --on-event fish_postexec; false; end' \
            > "$1/.config/fish/config.fish"
        echo 'MARK=env' > "$2/.zshenv"
        echo 'MARK+=rc; precmd() { false }; precmd_functions+=(precmd)' > "$2/.zshrc"
    }
    export COVO_EXPECT_MARK=envrc CARGO_HOME
    # Zsh's files in their usual place, and together in a folder of their own.
    configure /tmp/usual /tmp/usual
    configure /tmp/own /tmp/own/zsh
    HOME=/tmp/usual XDG_RUNTIME_DIR=/tmp/usual/run cargo test --locked --lib shell > /tmp/usual.log 2>&1 &
    HOME=/tmp/own ZDOTDIR=/tmp/own/zsh cargo test --locked "$@" || failed=1
    wait $! || failed=1
    cat /tmp/usual.log
    exit ${failed:-0}
fi

docker build -q -t covo-build packaging > /dev/null
docker build -q -t covo-shells - > /dev/null <<'DOCKER'
FROM covo-build
RUN apt-get update \
    && apt-get install -y --no-install-recommends zsh fish procps \
    && rm -rf /var/lib/apt/lists/*
DOCKER
mkdir -p target/release-build/cargo
exec docker run --rm --init --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src \
    -e HOME=/tmp -e XDG_RUNTIME_DIR=/tmp/run -e COVO_ALL_SHELLS=1 \
    -e CARGO_HOME=/src/target/release-build/cargo \
    -e CARGO_TARGET_DIR=/src/target/release-build covo-shells scripts/test-shells.sh --inside "$@"
