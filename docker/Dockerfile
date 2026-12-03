FROM oven/bun:1.4.4-alpine@sha256:4cf82f5686b196504fe119db3fcd9185b191f82ece82c40680e597228ec6070a AS ui
WORKDIR /ui
COPY ui/package.json ui/bun.lock ui/bunfig.toml ./
RUN bun install --frozen-lockfile
COPY ui .
RUN bun run build

FROM rust:1.100.0-alpine3.24@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33 AS build
WORKDIR /src
COPY .cargo .cargo
COPY Cargo.toml Cargo.lock install.sh ./
COPY migrations migrations
COPY src src
COPY sdk/wit sdk/wit
COPY --from=ui /ui/dist ui/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && cp target/release/innos /innos

FROM docker:29.10.0-dind-alpine3.24@sha256:4bbc7223f81db790097c6dea42fb93e05b8fead4f0431fbe6ccaba6e8473201c
COPY --from=build /innos /usr/local/bin/innos
COPY --chmod=755 docker/start.sh /usr/local/bin/start
ENTRYPOINT ["start"]
