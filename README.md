# innatical OS

Install and manage Docker Compose apps on your own server from a web page on your network.

No account needed. You can link it to innatical Cloud for remote access, but nothing is sent there until you do.

## Build

Needs stable Rust and Bun.

```sh
(cd ui && bun install --frozen-lockfile && bun run build)
cargo build --release --locked
```

You get a single binary at `target/release/innos` with the UI built in.

## Install

```sh
curl -fsSL https://innatical.cloud/install | sudo sh
sudo inn os setup-code
```

To install your own build, run `sudo sh install.sh target/release/innos` instead.

This installs Docker and the Compose plugin if they're missing, and leaves a working Docker alone. Docker can be installed on Debian, Ubuntu, Fedora, RHEL, CentOS Stream, Rocky, AlmaLinux, Oracle Linux, Arch, openSUSE and most distributions based on Debian, Ubuntu or Arch. Anywhere else with systemd, install Docker with the Compose plugin first.

Open `http://<your server>:8090` from the same network and enter the code. Then either:

- Link innatical Cloud. You get your own address and sign in with your innatical ID. There's no local password, and plain HTTP is turned off.
- Run it on your own. It switches to HTTPS with a self-signed certificate, which you can check against `sudo inn os fingerprint` before creating your account.

If Cloud is ever unreachable, `sudo inn os use-local` switches you back to local HTTPS. `sudo inn os use-cloud` switches back to Cloud, or, if the server isn't linked yet, starts setup again so you can link it.

### From your computer

If you can reach the server over ssh, you can install and set it up without opening any ports. On macOS or Linux, get `inn` for your computer and point it at the server:

```sh
curl -fsSL https://innatical.cloud/install | sh -s -- --client
inn os install user@server
```

On a Mac, `--client` isn't needed. The server can be anything ssh accepts, including a Host from `~/.ssh/config`. If the server can't download releases itself, add `--archive innos-linux-x86_64.tar.gz` to upload one from your computer.

It asks for your sudo password once if it needs it, runs the installer, then opens setup in your browser through an ssh tunnel with the setup code filled in. If you set it up on your own, it checks the server's certificate before opening the HTTPS page.

Later, `inn os connect user@server` opens the same tunnel to a server that's already installed. Keep it running while you use the page. The tunnel needs `AllowTcpForwarding` in the server's sshd, which is on by default.

## Update

```sh
sudo inn os update            # on the server
inn os update user@server     # from your computer, over ssh
```

Either way installs the newest release. Add `--beta` to include pre-releases, or `--version 26.50.0-beta.1` to pick one. `inn os versions` lists releases, and `inn os versions --beta` includes pre-releases. It won't install a version older than the one running, because an older version may not start on a database a newer one has changed. Add `--force` to do it anyway, or to reinstall the same version. Versions innatical has withdrawn can't be installed at all.

If the new version doesn't start, the installer puts the previous one back.

## Configure

Optional, in `/etc/innos/config.json`:

```json
{
  "listen": "0.0.0.0:8090",
  "data_dir": "/var/lib/innos",
  "docker_socket": "/var/run/docker.sock",
  "api_url": "https://api.innatical.com",
  "desktop_url": "https://cloud.innatical.com/desktop",
  "listen_local": "0.0.0.0:443",
  "lan_ip": null,
  "files_root": "/"
}
```

Set `listen` to `null` to stop listening on the network. With `desktop_user` set, innos also answers root on `/run/innos/admin.sock` (`admin_socket`) and the desktop shell on root-only sockets in `/run/innos/seat` (`seat_dir`), which systemd connects to for it.

## Desktop

On its own, without Cloud, the server downloads the innatical desktop from `desktop_url` and serves it once you've made your account. Every download must be signed by innatical's key, which is built into innatical OS, and every file must match the signed list, or the server keeps what it had. The desktop isn't open source and isn't part of this repository. Until one has been downloaded, and always at `/basic`, you get the basic page from this repository.

### Working on the desktop

Set `desktop_dev` in the config, or `INNOS_DESKTOP_DEV`, to the frontend's dev server, such as `https://innatical.test` from `bun run dev`. The page then loads the desktop's source from that server in your browser, with hot reload, instead of the signed download. That covers both the server's own address and its Cloud address. Only your browser needs to reach the dev server, so this works on a remote server too, as long as you open it from the machine running `bun run dev`.

This skips signing, so it only accepts `http://localhost` or an `https` address ending in `.test` or `.localhost`, and the server warns about it at startup. Remove it to go back to the signed desktop.

## Files

The Files app shows the whole server, starting at `files_root`. When that's `/`, admins can freely use their home folder and drives, but have to confirm before opening anything else, like system folders or other people's homes. Over WebDAV those stay closed. Deleted items go to a trash in the data folder for 30 days. New files and folders get the owner of the folder they're made in.

To open them from your computer, make a password for it in the Files app, then connect over WebDAV to `https://<your address>/files`:

- Mac: in Finder, choose Go > Connect to Server.
- Windows: in File Explorer, choose Map network drive.
- Linux: open `davs://<your address>/files` in your file manager.

The user name is your innatical ID email, or your account name if you run the server on your own. Each password works until you remove it, and can change any file on the server, so treat it like the admin account. Over innatical Cloud, transfers are speed limited and videos over 16 MB don't open; at home, use `local.<your address>` instead.

## Security

Anyone who can administer innatical OS can run any container, so treat that account like root. Claiming a new server takes the setup code, which only root can read. Until you pick one of the options above, the page is on plain HTTP, but only to private addresses, and it never carries a password.

If you use Cloud:

- The link key stays on the server. Linking needs your approval in Cloud and again on the server.
- Remote access is one outgoing connection to our relay, which only passes encrypted traffic. The TLS key is made on the server and never leaves it.
- App ports are closed to your network unless you allow an app on it. Apps using host networking need that.
- Remote apps are private until you open them up. The dashboard is only for the linked account and asks for a recent sign-in.
- Over Cloud, the page at your address loads its code from innatical Cloud and calls this server's API as you, so using it means trusting Cloud's code. The page built into this repo is for setup and for your home network.
- Cloud traffic is speed limited and doesn't carry video. `local.<your address>` goes straight to the server at home over HTTPS without either limit. It's off by default because it puts your server's home network address in public DNS.

## Try it in Docker

```sh
docker compose up --build --detach
docker compose exec innos inn os setup-code
```

Works on macOS and Linux. Open http://localhost:8090 and enter the code. It runs its own Docker inside, so test apps don't mix with your containers. Only ports 8080 to 8099 are published, so use those for apps. To wipe everything, run `docker compose down --volumes`.

With [just](https://just.systems), `just up` runs it on the real API and `just up dev` on the one running on your machine at `https://api.innatical.test` (`just dev` in the backend repo). Each keeps its own data. `just reset real` or `just reset dev` wipes one.

The container downloads the signed desktop from innatical Cloud. If you work on the desktop, copy `.env.example` to `.env` to load it from the frontend's dev server instead (`bun run dev` in the frontend repo). `INNOS_DESKTOP_URL` uses the signed build it makes as you edit, picked up within a minute, and `INNOS_DESKTOP_DEV` loads its source with hot reload, at the server's own address and its Cloud address. The container resolves `innatical.test` and `api.innatical.test` to your machine, and `just up` copies portless's certificate authority into `dev/` so it trusts them (`dev_ca` in the config, or `INNOS_DEV_CA`). With `just up dev`, it also reaches your local relay (`just relay` in the backend repo) through `host.docker.internal:8443` (`relay_connect`, or `INNOS_RELAY_CONNECT`), and trusts the backend's dev certificate authority for it.

See [Working on the desktop](#working-on-the-desktop).

The container is privileged, so don't run a real server this way.

## Develop

```sh
mkdir -p dev
echo '{"listen":"127.0.0.1:8090","data_dir":"dev/data"}' > dev/config.json
cargo run --locked -- --config dev/config.json
(cd ui && bun run dev)
```

To try this checkout on a real server, run `just deploy user@server`. It builds for the server's architecture in Docker, uploads the build over ssh and installs it, so it needs Docker and ssh access with sudo. Builds for the other architecture compile natively with Zig instead of under emulation. `inn version` on the server shows the commit it was built from. `inn os update` takes it back to a release.

The tests build the example native app in `sdk/`, which needs `rustup target add wasm32-wasip2`. Native apps are loaded from `native/<id>/` in the data folder. See [`sdk/DESIGN.md`](sdk/DESIGN.md) for how they work.

## Release

Versions are `year.week.n`: the two-digit year, the ISO week, and a count from 0 for each release that week, like `26.50.0` then `26.50.1`. `just next-version` prints the next one, and `just next-version beta` the next pre-release.

Create a release in GitHub with a tag such as `v26.50.0`. GitHub Actions builds both architectures with that version, checks that each installs, adds them to the release, and updates `Cargo.toml` and `Cargo.lock` on `main`. The release stays a pre-release until the builds are ready.

To test something that isn't ready, create a pre-release with a tag such as `v26.50.0-beta.1`. It's built the same way, but never becomes the latest release or changes `main`. Install it on a test server with `inn os update --version 26.50.0-beta.1`, or with its own link:

```sh
curl -fsSL https://github.com/innatical/os/releases/download/v26.50.0-beta.1/install.sh | sudo sh
```

A server that has run a pre-release may not start on an older version, because its database has been migrated.

To withdraw a release, add its version to `os` in the frontend repo's `revocations.json`. innos stops offering it, refuses to install it, and tells servers running it to update.

## License

[AGPL-3.0](LICENSE), except [`sdk/`](sdk), which is [MIT](sdk/LICENSE) so apps built on it can use any license. Copyright Innatical, LLC. The innatical name and logo aren't covered. Allo and Inter are under the SIL Open Font License.
