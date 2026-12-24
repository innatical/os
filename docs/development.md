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
| `scripts/`, `patches/` | Build scripts, and the smithay and base2histogram patches |
| `docker/`, `packaging/` | Build and test containers, release packaging |

There are three Cargo workspaces. The root one builds `innos-core` and `innos-server` by default. The GPUI crates have their own, rooted at `crates/innos-ui`: run cargo inside one, or pass `--manifest-path crates/innos-ui/Cargo.toml`. They build on innui and our patched gpui from the [ui repo](https://github.com/innatical/ui), pinned by tag in `crates/innos-ui/Cargo.toml`. The compositor has its own too, in `crates/innos-compositor`. It needs `.smithay`, which `just smithay` makes from a smithay commit plus the patches in `patches/smithay`.

Each smithay patch is one commit in `.smithay`, so a change stays separate from the others. Commit your edits there, then run `just smithay-save` to write every commit back as its own patch. Saving refuses uncommitted edits. The gpui patches work the same way in the ui repo.

The root workspace needs a patched `base2histogram`, a library openraft uses, in `.base2histogram`. Run `just base2histogram` once before using cargo there, and again when its patches change. It works like smithay, and `just base2histogram-save` saves your edits.

## Build

You need stable Rust.

```sh
just base2histogram
cargo build --release --locked
```

This makes the server at `target/release/innos`. The desktop ISO's service comes from `cargo build -p innos-desktop --bin innos`, which has no clustering, services, deploys, file sharing or Cloud link, because a desktop never joins a cluster. `inn` is its own binary, built with `cargo build -p innos-cli`. It manages servers through their API with `innos-ui-client`, the client the desktop uses, installs them over ssh, builds native apps, and passes on-machine commands like `setup` to the local `innos`. Every release archive includes it. Server releases also put it on GitHub as `innos-cli-*`, which is what `inn add os` from [innatical/cli](https://github.com/innatical/cli) installs.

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

Servers show the same GPUI interface as the desktop, built for the browser from `crates/innos-server-ui`, including the setup screens. Each server release archive ships a signed build in `server-ui/`, which `install.sh` puts in `/usr/local/share/innos/server-ui`. The server also downloads newer signed builds for its update channel from `cdn.innatical.com/releases/os/server-ui` and serves whichever is newest. A server built from source has no bundled build, so it shows a waiting page until the first download finishes.

`just server up dev` builds the desktop from your checkout and serves it unsigned, without checking for updates. The local image does this by setting `INNOS_DESKTOP_LOCAL` to the folder with the build.

## End-to-end tests

`e2e/` runs real clusters in Docker and tests them from the outside. Each suite runs on several layouts, from a standalone server to five servers, with and without a witness.

```sh
docker/drill.sh build                       # the server image, from your code
python3 e2e/run.py --list                   # every suite and layout
python3 e2e/run.py loss:five databases      # one layout, or every layout of a suite
python3 e2e/run.py deploys:pair --only=rolling
```

Set `INNOS_E2E_KEEP=1` to leave the servers up. When a scenario fails, its logs go to `target/e2e-logs`. All of them run every night and before a full release of the server, which isn't published unless they pass. Betas skip them, and a pull request runs a shorter set (`.github/workflows/e2e.yml`).

`e2e/install.sh` tests `install.sh` on the machine it runs on, so only run it on a throwaway one.

## Desktop

| Command | For |
| --- | --- |
| `just desktop preview` | The desktop UI in a window on a Mac |
| `just desktop app files` | One app in its own window, on a Mac showing the Mac's own files |
| `just desktop iso dev`, `just desktop vm`, `just desktop update` | The whole desktop in an arm64 VM |
| `just desktop iso-pc dev`, `just desktop usb`, `just desktop push` | A dev stick for a PC |

Builds use Font Awesome Pro when `FONTAWESOME_PACKAGE_TOKEN` is set. [The desktop README](desktop/README.md) has the rest.

## Installer app

`just installer` runs it. To check the Windows code from a Mac, use [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo xwin clippy --tests --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-installer --target x86_64-pc-windows-msvc
```

`just installer-dmg` builds the Mac DMG and `just installer-appimage` the Linux AppImage. `.github/workflows/installer.yml` builds all three and tests the Windows code on a real Windows machine. Each OS release that changes it publishes the builds with [innship](https://github.com/innatical/ship) to `cdn.innatical.com/releases/os/installer` and attaches them to the GitHub release. Builds from a release check for a newer one when they start, and replace themselves with it after you click Update. CI signs and notarizes the DMG with the secrets in the `publish` environment. To sign one locally, set `INNOS_SIGN_IDENTITY` (see `scripts/installer-dmg.sh`) and notarize it with `innship macos notarize`. The Windows exe isn't signed yet, so Windows warns before opening it.

The icon is `crates/innos-installer/icons/AppIcon.icon`, which you can edit in Icon Composer, and Xcode compiles it so macOS 26 draws it in Liquid Glass. After changing it, run `just installer-icons` on a Mac to export the Windows and Linux icons. The DMG background's source isn't in this repo. If it's in `../assets/os/dmg`, the same command exports it too.

## Release

Versions are `YY.WW.N`. The `YY.WW` part is a release line, which starts at the week the line was cut, and every part on a line works with every other part on it.

`just release` pulls `main`, works out the next tag, checks it and pushes it after you confirm. The first release in a new week starts that week's line, and later ones in the same week are patches. `just release desktop ui` patches only those parts on the newest line, and `--beta` makes a pre-release, or the next beta of one. `just next-version` takes the same options and only prints the tag.

When you push a tag like `v26.50.0`, Actions creates the GitHub release, builds, tests and attaches both architectures, and bumps the versions on `main`. A `.0` tag starts a new line, so it always releases everything: the server, desktop, installer and both UIs. A patch like `v26.50.2+ui` or `v26.50.2+desktop.installer` can release only some parts. It fails if it leaves out a part that changed since that part's last release, or if `innos-desktop-protocol` or `innos-ui-client` changed since the line's `.0`. Those crates are how the UIs talk to the desktop and server, so changing them needs a new line, and `just release` starts one. Only the released parts' crates are bumped, along with `innos-core` for a server or desktop release.

Desktops and servers only take UI updates from their own line, so a breaking change never reaches an older line. A pre-release like `v26.50.0-beta.1` is built the same way and bumps `main` to `26.50.0`, but never becomes the latest. You install it with `inn os update --version 26.50.0-beta.1`. A server that ran a pre-release may not start on an older version.

Every release is signed and published with [innship](https://github.com/innatical/ship) to `cdn.innatical.com/releases/os/<project>`, where the project is `server`, `desktop`, `installer`, `desktop-ui` or `server-ui`. Their settings are in `innship.toml`, and they all share the signing key in `packaging/keys/release.pub`. Pushing to `main` only runs the tests. Releases build both UIs from the tag.

To withdraw a release, run `innship --project <project> revoke <version>` with `INNSHIP_SIGNING_KEY` and the CDN's keys set. Clients drop it, and channels on it move back to the newest earlier release.
