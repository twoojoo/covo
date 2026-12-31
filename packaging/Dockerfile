# Where releases are built: Debian 13 has the oldest GNOME that Covo supports.
FROM rust:1.100.1-trixie
RUN apt-get update \
    && apt-get install -y --no-install-recommends libadwaita-1-dev appstream desktop-file-utils \
    && rm -rf /var/lib/apt/lists/*
