ARG BASE=innos-desktop-dev
FROM $BASE
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential pkg-config ca-certificates curl libfontconfig-dev libfreetype-dev libvulkan1 mesa-vulkan-drivers libxkbcommon-dev libwayland-dev \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_HOME=/cargo RUSTUP_HOME=/rustup PATH=/rustup-cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | CARGO_HOME=/rustup-cargo sh -s -- -y --profile minimal --default-toolchain 1.100.0 --no-modify-path
