FROM debian:sid@sha256:06889db0e48042b40d026b4505858812e4cb29f5cf7822189bb5be6522b4bee0
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential pkg-config ca-certificates cargo rustc \
        libwayland-dev libxkbcommon-dev libegl-dev libgles-dev libgbm-dev \
        libudev-dev libinput-dev libseat-dev libdisplay-info-dev \
        libxcb1-dev libxcb-cursor-dev clang libclang-dev \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_HOME=/cargo
WORKDIR /os
