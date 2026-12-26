FROM debian:sid@sha256:b0f6e1fc2c96ae35458c7cb139100f2453c68977d8962bf7d25b0ab06dea6225
ARG SNAPSHOT=20261225T143819Z
RUN printf 'Types: deb\nURIs: http://snapshot.debian.org/archive/debian/%s\nSuites: sid\nComponents: main\nCheck-Valid-Until: no\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n' "$SNAPSHOT" > /etc/apt/sources.list.d/debian.sources && \
    echo 'Acquire::Retries "5";' > /etc/apt/apt.conf.d/80-retries
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential pkg-config ca-certificates cargo rustc \
        libwayland-dev libxkbcommon-dev libegl-dev libgles-dev libgbm-dev \
        libudev-dev libinput-dev libseat-dev libdisplay-info-dev \
        libxcb1-dev libxcb-cursor-dev clang libclang-dev \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_HOME=/cargo
WORKDIR /os
