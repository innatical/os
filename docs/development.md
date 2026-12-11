# Developing innatical OS

## Build

Needs stable Rust and Bun.

```sh
(cd ui && bun install --frozen-lockfile && bun run build)
cargo build --release --locked
```

You get a single binary at `target/release/innos` with the UI built in.

## Desktop on a server

On its own, without Cloud, the server downloads the innatical desktop from `desktop_url` and serves it once you've made your account. Every download must be signed by innatical's key, which is built into innatical OS, and every file must match the signed list, or the server keeps what it had. The desktop isn't open source and isn't part of this repository. Until one has been downloaded, and always at `/basic`, you get the basic page from this repository.

### Working on the desktop

Set `desktop_dev` in the config, or `INNOS_DESKTOP_DEV`, to the frontend's dev server, such as `https://innatical.test` from `bun run dev`. The page then loads the desktop's source from that server in your browser, with hot reload, instead of the signed download. That covers both the server's own address and its Cloud address. Only your browser needs to reach the dev server, so this works on a remote server too, as long as you open it from the machine running `bun run dev`.

This skips signing, so it only accepts `http://localhost` or an `https` address ending in `.test` or `.localhost`, and the server warns about it at startup. Remove it to go back to the signed desktop.

## Try it in Docker

```sh
docker compose up --build --detach
docker compose exec innos inn os setup-code
```

Works on macOS and Linux. Open http://localhost:8090 and enter the code. It runs its own Docker inside, so test apps don't mix with your containers. Only ports 8080 to 8099 are published, so use those for apps. To wipe everything, run `docker compose down --volumes`.

With [just](https://just.systems):

- `just up` runs it on the real API, and `just up dev` on the backend running on your machine at `https://api.innatical.test` (`just dev` in the backend repo). Each keeps its own data; `just reset real` or `just reset dev` wipes one.
- The container downloads the signed desktop from innatical Cloud. To work on the desktop, copy `.env.example` to `.env` and run `bun run dev` in the frontend repo:
  - `INNOS_DESKTOP_URL` uses the signed build from `just web-signed` in `shell/ui`, picked up within a minute.
  - `INNOS_DESKTOP_DEV` loads the unsigned build from `just web` in `shell/ui`, at the server's own address and its Cloud address. See [Working on the desktop](#working-on-the-desktop).
- The container resolves `innatical.test` and `api.innatical.test` to your machine. `just up` copies portless's certificate authority into `dev/` so it trusts them (`dev_ca`, or `INNOS_DEV_CA`).
- With `just up dev` it also reaches your local relay (`just relay` in the backend repo) at `host.docker.internal:8443` (`relay_connect`, or `INNOS_RELAY_CONNECT`), and trusts the backend's dev certificate authority for it.

The container is privileged, so don't run a real server this way.

## Develop

```sh
mkdir -p dev
echo '{"listen":"127.0.0.1:8090","data_dir":"dev/data"}' > dev/config.json
cargo run --locked -- --config dev/config.json
(cd ui && bun run dev)
```

To try this checkout on a real server, run `just deploy user@server`. It builds for the server's architecture in Docker, uploads the build over ssh and installs it, so it needs Docker and ssh access with sudo. Builds for the other architecture compile natively with Zig instead of under emulation. `inn version` on the server shows the commit it was built from. `inn os update` takes it back to a release.

The tests build the example native app in `sdk/`, which needs `rustup target add wasm32-wasip2`. Native apps are loaded from `native/<id>/` in the data folder. See [`sdk/DESIGN.md`](../sdk/DESIGN.md) for how they work.

## Desktop shell

The desktop edition runs innos under the shell in [`shell/`](../shell): a Wayland compositor plus `innos-shell-ui` in [`shell/ui/`](../shell/ui), which draws the desktop natively with GPUI. Run these from `shell/`:

| Command | For |
| --- | --- |
| `just run` | The compositor on a test page in Docker, at `vnc://localhost:5900` (password `innos`) |
| `just desktop` | The shell on the real desktop, with its own innos. Run `bun run dev` in the frontend first. |
| `just iso-pc dev`, then `just usb` | A dev USB stick for a PC |
| `just push` | Copies your checkout onto a PC booted from that stick |

To work on the UI, build it with `just linux` in `shell/ui/`; `just shell` and `just desktop` there run it under the compositor, and `just preview` runs it on a Mac. Builds use Font Awesome Pro icons when `FONTAWESOME_PACKAGE_TOKEN` is set and Font Awesome Free otherwise. See [the shell's README](../shell/README.md) for the rest.

## Release

Versions are `year.week.n`: the two-digit year, the ISO week, and a count from 0 for each release that week, like `26.50.0` then `26.50.1`. `just next-version` prints the next one, and `just next-version beta` the next pre-release.

Create a release in GitHub with a tag such as `v26.50.0`. GitHub Actions builds both architectures with that version, checks that each installs, adds them to the release, and updates `Cargo.toml` and `Cargo.lock` on `main`. The release stays a pre-release until the builds are ready.

To test something that isn't ready, create a pre-release with a tag such as `v26.50.0-beta.1`. It's built the same way, but never becomes the latest release or changes `main`. Install it on a test server with `inn os update --version 26.50.0-beta.1`, or with its own link:

```sh
curl -fsSL https://github.com/innatical/os/releases/download/v26.50.0-beta.1/install.sh | sudo sh
```

A server that has run a pre-release may not start on an older version, because its database has been migrated.

To withdraw a release, add its version to `os` in the frontend repo's `revocations.json`. innos stops offering it, refuses to install it, and tells servers running it to update.
