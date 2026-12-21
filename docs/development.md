# Developing innaticalOS

## Layout

| Path | What |
| --- | --- |
| `crates/innos-core` | Code the server and desktop share |
| `crates/innos-cli` | The `inn` command-line tool, on servers, desktops and Macs |
| `crates/innos-server` | The server (the `innos` binary) |
| `crates/innos-compositor` | The desktop's compositor (the `innos-desktop` binary) |
| `crates/innos-desktop` | The desktop's own `innos` service |
| `crates/innos-desktop-protocol`, `-diskd`, `-keyring`, `-portal` | The protocol between the compositor and desktop UI, and the desktop's system services (Linux) |
| `crates/innos-ui`, `-ui-client`, `-desktop-ui`, `-server-ui` | The GPUI desktop, its client for innos, and its native and browser front ends |
| `crates/innos-installer` | The installer app: makes USB installers, and installs next to Windows |
| `crates/innos-sdk`, `apps/` | The native app SDK (MIT) and built-in apps |
| `image/` | The live and installer ISO |
| `scripts/`, `patches/` | Build scripts and the gpui and smithay patches |
| `docker/`, `packaging/` | Build and test containers, release packaging |

There are three Cargo workspaces. The root one builds `innos-core` and `innos-server` by default. The GPUI crates have their own, rooted at `crates/innos-ui`: run cargo inside one, or pass `--manifest-path crates/innos-ui/Cargo.toml`. They need `.gpui`, which `just gpui` makes from the pinned gpui release plus the patches in `patches/gpui`. The compositor has its own too, in `crates/innos-compositor`. It needs `.smithay`, which `just smithay` makes from a smithay commit plus the patches in `patches/smithay`.

Each patch is one commit in `.gpui` or `.smithay`, so a change stays separate from the others. Commit your edits there, then run `just gpui-save` or `just smithay-save` to write every commit back as its own patch. Saving refuses uncommitted edits.

## Build

You need stable Rust.

```sh
cargo build --release --locked
```

This makes the server at `target/release/innos`. The desktop ISO's service comes from `cargo build -p innos-desktop --bin innos`, which has no clustering, services, deploys, file sharing or Cloud link, because a desktop never joins a cluster. `inn` is its own binary, built with `cargo build -p innos-cli`. It manages servers over ssh, deploys, builds native apps and reads secrets, and passes on-machine commands like `setup-code` to the local `innos`. Every release archive includes it, and the Mac release is only `inn`.

## Develop

```sh
mkdir -p dev
echo '{"listen":"127.0.0.1:8090","data_dir":"dev/data"}' > dev/config.json
cargo run --locked -p innos-server -- --config dev/config.json
```

Tests need `rustup target add wasm32-wasip2` for the example app in `crates/innos-sdk`. See [`DESIGN.md`](../crates/innos-sdk/DESIGN.md) for native apps.

`just server deploy user@server` builds this checkout, including the server's UI, and installs it over ssh. The UI is unsigned, so the server serves it as is and doesn't download updates for it. `inn os update` goes back to a release and its signed UI.

### In Docker

```sh
just server up        # on the real API
just server up dev    # on your local backend (just dev in the backend repo)
just server code
```

Open http://localhost:8090 and enter the code. Only ports 8080 to 8099 are published, so give test services those, and `just server reset real` or `dev` wipes a server's data. The container is privileged, so don't run a real server this way.

### The desktop

Servers show the same GPUI interface as the desktop, built for the browser from `crates/innos-server-ui`, including the setup screens. Each server release archive ships a signed build in `server-ui/`, which `install.sh` puts in `/usr/local/share/innos/server-ui`. The server also downloads newer signed builds for its update channel from `desktop_url` and serves whichever is newest. A server built from source has no bundled build, so it shows a waiting page until the first download finishes.

`just server up dev` builds the desktop from your checkout and serves it unsigned, without checking for updates. The local image does this by setting `INNOS_DESKTOP_LOCAL` to the folder with the build. To test a signed build from `just server ui-signed` instead, set `INNOS_DESKTOP_URL`.

## Desktop

| Command | For |
| --- | --- |
| `just desktop preview` | The desktop UI in a window on a Mac |
| `just desktop iso dev`, `just desktop vm`, `just desktop update` | The whole desktop in an arm64 VM |
| `just desktop iso-pc dev`, `just desktop usb`, `just desktop push` | A dev stick for a PC |

Builds use Font Awesome Pro when `FONTAWESOME_PACKAGE_TOKEN` is set. [The desktop README](desktop/README.md) has the rest.

## Installer app

`just installer` runs it. To check the Windows code from a Mac, use [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo xwin clippy --tests --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-installer --target x86_64-pc-windows-msvc
```

`just installer-dmg` builds the Mac DMG and `just installer-appimage` the Linux AppImage. `.github/workflows/installer.yml` builds all three and tests the Windows code on a real Windows machine. Each OS release runs it and attaches the builds with `innos-installer.json`, a list of their hashes signed with the OS key. Builds from a release check that list when they start, and replace themselves with a newer release's build after you click Update. CI signs and notarizes the DMG with the secrets in the `publish` environment. To do it locally, set `INNOS_SIGN_IDENTITY` and `INNOS_NOTARY_PROFILE` (see `scripts/installer-dmg.sh`). The Windows exe isn't signed yet, so Windows warns before opening it.

The icon is `crates/innos-installer/icons/AppIcon.icon`, which you can edit in Icon Composer, and Xcode compiles it so macOS 26 draws it in Liquid Glass. The DMG background is a page in `docs/marketing/dmg`. After changing either, run `just installer-icons` on a Mac to export the Windows and Linux icons and the background.

## Release

Versions are `year.week.n`, like `26.50.0`. `just next-version` prints the next one (`beta` for a pre-release).

When you create a GitHub release tagged `v26.50.0`, Actions builds, tests and attaches both architectures and bumps the version on `main`. A pre-release like `v26.50.0-beta.1` is built the same way but never becomes the latest or touches `main`, and you install it with `inn os update --version 26.50.0-beta.1`. A server that ran a pre-release may not start on an older version.

To withdraw a release, add it to `os` in the frontend repo's `revocations.json`.
