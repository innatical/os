ARG BASE=innos-desktop-dev
FROM scratch AS zig-amd64
ADD --checksum=sha256:3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a \
    https://ziglang.org/download/0.17.1/zig-x86_64-linux-0.17.1.tar.xz /zig.tar.xz

FROM scratch AS zig-arm64
ADD --checksum=sha256:a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 \
    https://ziglang.org/download/0.17.1/zig-aarch64-linux-0.17.1.tar.xz /zig.tar.xz

FROM zig-$TARGETARCH AS zig

FROM $BASE
ARG SNAPSHOT=20261225T143819Z
RUN printf 'Types: deb\nURIs: http://snapshot.debian.org/archive/debian/%s\nSuites: sid\nComponents: main\nCheck-Valid-Until: no\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n' "$SNAPSHOT" > /etc/apt/sources.list.d/debian.sources && \
    echo 'Acquire::Retries "5";' > /etc/apt/apt.conf.d/80-retries
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential pkg-config ca-certificates curl git xz-utils libfontconfig-dev libfreetype-dev libvulkan1 mesa-vulkan-drivers libxkbcommon-dev libwayland-dev \
    && rm -rf /var/lib/apt/lists/*
RUN --mount=from=zig,target=/zig \
    mkdir /opt/zig && tar -xJf /zig/zig.tar.xz -C /opt/zig --strip-components 1 && \
    ln -s /opt/zig/zig /usr/local/bin/zig
ENV CARGO_HOME=/cargo RUSTUP_HOME=/rustup PATH=/rustup-cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | CARGO_HOME=/rustup-cargo sh -s -- -y --profile minimal --default-toolchain 1.100.0 --no-modify-path
