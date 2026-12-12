# Developing innatical OS

## Layout

| Path | What |
| --- | --- |
| `crates/innos-core` | The server and `inn` command (the `innos` binary) |
| `crates/innos-shell`, `-shell-protocol`, `-installer`, `-keyring`, `-portal` | The desktop edition's compositor and system services (Linux) |
| `crates/innos-ui`, `-api`, `-shell-ui`, `-web` | The GPUI desktop and its native and web front ends |
| `crates/innos-setup` | The setup app: USB installer maker, and installs next to Windows |
| `crates/innos-sdk`, `apps/` | The native app SDK (MIT) and built-in apps |
| `web/` | The server's own web pages (React) |
| `image/` | The live and installer ISO |
| `scripts/`, `patches/` | Build scripts and the gpui patch |
| `docker/`, `packaging/` | Build and test containers, release packaging |

There are two Cargo workspaces. The root one builds `innos-core` by default. The GPUI crates have their own, rooted at `crates/innos-ui`: run cargo inside one, or pass `--manifest-path crates/innos-ui/Cargo.toml`. They need `.gpui`, which `just gpui` makes from crates.io plus `patches/gpui.patch`.

## Build

You need stable Rust and Bun.

```sh
(cd web && bun install --frozen-lockfile && bun run build)
cargo build --release --locked
```

This makes a single binary at `target/release/innos` with the web pages built in. That's the server build. The desktop ISO uses `--no-default-features --features desktop`, which leaves out clustering, Docker apps, deploys, file sharing and the Cloud link, because a desktop never joins a cluster. The Mac release is only the `inn` client, so it builds with `--no-default-features`.

## Develop

```sh
mkdir -p dev
echo '{"listen":"127.0.0.1:8090","data_dir":"dev/data"}' > dev/config.json
cargo run --locked -- --config dev/config.json
(cd web && bun run dev)
```

Tests need `rustup target add wasm32-wasip2` for the example app in `crates/innos-sdk`. See [`DESIGN.md`](../crates/innos-sdk/DESIGN.md) for native apps.

`just server deploy user@server` builds this checkout and installs it over ssh. `inn os update` goes back to a release.

### In Docker

```sh
just server up        # on the real API
just server up dev    # on your local backend (just dev in the backend repo)
just server code
```

Open http://localhost:8090 and enter the code. Only ports 8080 to 8099 are published, so give test apps those, and `just server reset real` or `dev` wipes a server's data. The container is privileged, so don't run a real server this way.

### The desktop

The server downloads the signed desktop from `desktop_url` after you make an account. Until then, and always at `/basic`, it serves `web/`.

To work on the desktop, copy `.env.example` to `.env`, run `bun run dev` in the frontend repo, and set `INNOS_DESKTOP_DEV` (`desktop_dev` in the config) to its address. The browser then loads the desktop from it with hot reload. Because this skips signing, it only accepts `http://localhost` and `https` addresses ending in `.test` or `.localhost`. To test a signed build from `just shell web-signed` instead, set `INNOS_DESKTOP_URL`.

## Desktop shell

| Command | For |
| --- | --- |
| `just shell preview` | The desktop UI in a window on a Mac |
| `just shell iso dev`, `just shell vm`, `just shell update` | The whole shell in an arm64 VM |
| `just shell iso-pc dev`, `just shell usb`, `just shell push` | A dev stick for a PC |

Builds use Font Awesome Pro when `FONTAWESOME_PACKAGE_TOKEN` is set. [The shell's README](shell/README.md) has the rest.

## Setup app

`just setup` runs it. To check the Windows code from a Mac, use [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo xwin clippy --tests --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-setup --target x86_64-pc-windows-msvc
```

`just setup-dmg` builds the Mac DMG and `just setup-appimage` the Linux AppImage. `.github/workflows/setup.yml` builds all three and tests the Windows code on a real Windows machine. Each OS release runs it and attaches the builds with `innos-setup.json`, a list of their hashes signed with the OS key. Builds from a release check that list when they start, and replace themselves with a newer release's build after you click Update. CI signs and notarizes the DMG with the secrets in the `publish` environment. To do it locally, set `INNOS_SIGN_IDENTITY` and `INNOS_NOTARY_PROFILE` (see `scripts/setup-dmg.sh`). The Windows exe isn't signed yet, so Windows warns before opening it.

The icon is `crates/innos-setup/icons/AppIcon.icon`, which you can edit in Icon Composer, and Xcode compiles it so macOS 26 draws it in Liquid Glass. The DMG background is a page in `docs/marketing/dmg`. After changing either, run `just setup-icons` on a Mac to export the Windows and Linux icons and the background.

## Release

Versions are `year.week.n`, like `26.50.0`. `just next-version` prints the next one (`beta` for a pre-release).

When you create a GitHub release tagged `v26.50.0`, Actions builds, tests and attaches both architectures and bumps the version on `main`. A pre-release like `v26.50.0-beta.1` is built the same way but never becomes the latest or touches `main`, and you install it with `inn os update --version 26.50.0-beta.1`. A server that ran a pre-release may not start on an older version.

To withdraw a release, add it to `os` in the frontend repo's `revocations.json`.
