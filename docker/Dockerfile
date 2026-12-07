FROM --platform=$BUILDPLATFORM oven/bun:1.4.4-alpine@sha256:4cf82f5686b196504fe119db3fcd9185b191f82ece82c40680e597228ec6070a AS ui
WORKDIR /ui
COPY ui/package.json ui/bun.lock ui/bunfig.toml ./
RUN bun install --frozen-lockfile
COPY ui .
RUN bun run build

FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS builtin
RUN rustup target add wasm32-wasip2
WORKDIR /src
COPY sdk/wit sdk/wit
COPY apps apps
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/apps-target,id=innos-apps-target \
    CARGO_TARGET_DIR=/src/apps-target apps/build.sh

FROM rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS build
ARG TARGETARCH
ARG INNOS_VERSION
WORKDIR /src
COPY .cargo .cargo
COPY Cargo.toml Cargo.lock install.sh ./
COPY migrations migrations
COPY src src
COPY sdk/wit sdk/wit
COPY sdk/template sdk/template
COPY --from=ui /ui/dist ui/dist
COPY --from=builtin /src/builtin builtin
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=innos-target-$TARGETARCH \
    cargo build --release --locked && cp target/release/innos /innos

FROM scratch AS zig-amd64
ADD --checksum=sha256:70e49664a74374b48b51e6f3fdfbf437f6395d42509050588bd49abe52ba3d00 \
    https://ziglang.org/download/0.16.0/zig-x86_64-linux-0.16.0.tar.xz /zig.tar.xz

FROM scratch AS zig-arm64
ADD --checksum=sha256:ea4b09bfb22ec6f6c6ceac57ab63efb6b46e17ab08d21f69f3a48b38e1534f17 \
    https://ziglang.org/download/0.16.0/zig-aarch64-linux-0.16.0.tar.xz /zig.tar.xz

FROM zig-$BUILDARCH AS zig

FROM --platform=$BUILDPLATFORM rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS cross-tools
RUN --mount=from=zig,target=/zig \
    mkdir /opt/zig && tar -xJf /zig/zig.tar.xz -C /opt/zig --strip-components 1 && \
    ln -s /opt/zig/zig /usr/local/bin/zig
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo install --locked cargo-zigbuild --version =0.24.1 && \
    rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl

FROM cross-tools AS cross
ARG ARCH
ARG INNOS_VERSION
WORKDIR /src
COPY .cargo .cargo
COPY Cargo.toml Cargo.lock install.sh ./
COPY migrations migrations
COPY src src
COPY sdk/wit sdk/wit
COPY sdk/template sdk/template
COPY --from=ui /ui/dist ui/dist
COPY --from=builtin /src/builtin builtin
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=innos-target-cross \
    cargo zigbuild --release --locked --target "$ARCH-unknown-linux-musl" && \
    cp "target/$ARCH-unknown-linux-musl/release/innos" /innos

FROM docker:29.10.0-dind-alpine3.24@sha256:4bbc7223f81db790097c6dea42fb93e05b8fead4f0431fbe6ccaba6e8473201c AS runtime
RUN apk add --no-cache bash=5.3.9-r1 shadow=4.20.4-r0
RUN ln -s innos /usr/local/bin/inn
COPY --chmod=755 docker/start.sh /usr/local/bin/start
ENTRYPOINT ["start"]

FROM runtime AS local
COPY --from=bin innos /usr/local/bin/innos

FROM runtime
COPY --from=build /innos /usr/local/bin/innos
