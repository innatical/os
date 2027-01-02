# Developing innaticalOS

This repository has two products in it:

- **The server** is the `innos` binary on somebody's Linux machine. Its interface runs in the browser.
- **The desktop** is a whole system image with its own compositor. The same interface runs natively.

## Where things are

| Path | What's in it |
| --- | --- |
| `crates/innos-core` | Code the server and desktop share |
| `crates/innos-server` | The server, which builds the `innos` binary |
| `crates/innos-cli` | `inn`, the command-line tool for servers, desktops and Macs |
| `crates/innos-desktop` | The desktop's own `innos` service |
| `crates/innos-compositor` | The desktop's compositor, which builds `innos-desktop` |
| `crates/innos-desktop-protocol` | The messages between the compositor and the desktop UI |
| `crates/innos-diskd`, `-keyring`, `-portal`, `-unlock`, `-confine` | The desktop's system programs, all Linux only |
| `crates/innos-companion` | What [paired phones](architecture.md#phones) talk to on the desktop |
| `crates/innos-nearby` | The connection between them, which the iPhone app uses too |
| `crates/innos-ui` | The interface, written with GPUI |
| `crates/innos-ui-client` | The API client the interface and `inn` use |
| `crates/innos-desktop-ui`, `-server-ui` | The interface as a native program, and built for browsers |
| `crates/innos-installer` | The installer app, which makes USB sticks and installs next to Windows |
| `crates/innos-sdk`, `apps/` | The SDK for native apps (MIT), and the built-in ones |
| `docs/manual/` | The manuals, which are also compiled into the Manual app |
| `image/` | The live and installer ISO |
| `patches/`, `scripts/` | Our patches to smithay and base2histogram, and build scripts |
| `docker/`, `packaging/` | Build and test containers, and release packaging |

### Three workspaces

Cargo commands only see the workspace you're in, and there are three of them.

- **The root** builds `innos-core` and `innos-server` by default.
- **The interface** is rooted at `crates/innos-ui`. Run cargo inside one of its crates, or pass `--manifest-path crates/innos-ui/Cargo.toml`. It uses innui and our patched gpui from the [ui repo](https://github.com/innatical/ui), pinned by tag in that `Cargo.toml`.
- **The compositor** is on its own in `crates/innos-compositor`.

### Patched dependencies

Two dependencies are patched, and cargo can't build without the patched copies.

| Run | Makes | Needed by |
| --- | --- | --- |
| `just base2histogram` | `.base2histogram`, a library openraft uses | The root workspace |
| `just smithay` | `.smithay` | The compositor |

Run them once, and again when their patches change.

To change a patch, commit in that folder and run `just base2histogram-save` or `just smithay-save`. That writes each commit back to `patches/` as one patch, and refuses to run while there are uncommitted edits. The gpui patches work the same way in the ui repo.

## Building

You need stable Rust. Run `just base2histogram` first.

| Command | What it builds |
| --- | --- |
| `cargo build --release --locked` | The server, at `target/release/innos` |
| `cargo build -p innos-desktop --bin innos` | The desktop's version of the same service. It leaves out clustering, services, deploys, file sharing and the innaticalCloud link |
| `cargo build -p innos-cli` | `inn` |

`inn` talks to servers through their API, installs them over ssh, builds native apps, and passes commands like `setup` to the `innos` on the same machine. Every release archive includes it. Server releases also attach it to GitHub as `innos-cli-*`, which is what `inn add os` from [innatical/cli](https://github.com/innatical/cli) installs.

## Running a server

Straight from the checkout:

```sh
mkdir -p dev
echo '{"listen":"127.0.0.1:8090","data_dir":"dev/data"}' > dev/config.json
cargo run --locked -p innos-server -- --config dev/config.json
```

Or in Docker, which is closer to a real server:

```sh
just server up        # with the real innaticalCloud API
just server up dev    # with a local backend, and the interface from your checkout
just server code      # prints the setup code
```

Open http://localhost:8090 and enter the code.

- Only ports 8080 to 8099 are published, so give test services those.
- `just server reset real` or `dev` wipes that server's data.
- The container is privileged, so don't use it for a server you care about.

To try your checkout on a machine you already have, run `just server deploy user@server`. It installs the server and its interface over ssh. The interface isn't signed, so that server stops updating it until `inn os update` puts it back on a release.

To put your checkout on every server of a cluster without making a release, run `just server update root@one root@two root@three`, with the leader last. You can also list the servers in `dev/servers`, one per line, and leave them out.

- It updates one server at a time, and stops if one isn't healthy afterwards.
- It only builds committed changes, unless you add `--dirty`.
- The version counts up from what the servers run, so they still see the next release as an update.
- `--build` only builds, and `--install <version>` installs one of the last five builds, such as to go back.

To install a binary you've built by hand, run `sudo sh install.sh target/release/innos` there.

To use a different innaticalCloud API, set `api_url` in `/etc/innos/config.json`.

### Where a server gets its interface

A server serves whichever of these is newest:

- the signed build in the release archive's `server-ui/`, which `install.sh` puts in `/usr/local/share/innos/server-ui`
- newer signed builds for its channel, which it downloads from `cdn.innatical.com/releases/os/server-ui`.

A server you built yourself has neither at first, so it shows a waiting page until the download finishes. `just server up dev` avoids that by setting `INNOS_DESKTOP_LOCAL` to the folder with your own build.

## Running the desktop

You can work on most of the interface without leaving your computer, and use a VM or a dev stick for the rest. Adding `dev` to an ISO lets you in over ssh.

| Command | What you get |
| --- | --- |
| `just desktop demo` | An app that runs the whole desktop on made-up data at a fixed screen size, zoomed to fit the window. Its sidebar changes the size, look and open apps, and saves pictures. |
| `just desktop shot files@left secrets@right out.png` | The same desktop as a picture, without opening a window. Run it with nothing after it to see its options. |
| `just desktop preview` | The desktop UI in a window on a Mac |
| `just desktop app files` | One app in its own window. On a Mac, it shows the Mac's own files. |
| `just desktop app manual#backups` | The manual, open at a page |
| `just desktop store`, `just desktop store light` | The store with the live app catalog, without a server |
| `just desktop build`, `just desktop ui` | The compositor, or the UI, built for Linux |
| `just desktop iso [dev]` | The arm64 ISO for a VM |
| `just desktop iso-pc [dev]` | The x86_64 ISO for a PC |
| `just desktop iso-mac [dev]` | The ISO for Apple silicon Macs, on Asahi's kernel |
| `just desktop vm [no]` | That ISO in QEMU, or the installed disk with `no` |
| `just desktop update [target]` | Your changes on a system installed from a dev ISO |
| `just desktop usb [iso]` | A USB stick made from an ISO |
| `just desktop push [host]`, `just desktop pc-logs [host]` | Your checkout on a PC running a dev stick, and that PC's journal |
| `just desktop vmtest [names]` | Tests of the encrypted boot chain in QEMU |

### The demo

The demo stands in for the compositor, so what you see is close to a real computer. It uses the compositor's sizes but not its code, so check changes to the compositor itself on a VM or a PC.

**The store** is the real one, fetched once a day. If the [store's repo](https://github.com/innatical/apps) is checked out next to this one, its icons and downloaded apps show before they're published.

**The rest of its data** is in `crates/innos-demo/data`. If a page in a picture says it couldn't load, look at the end of the output, which lists the requests that had no data.

| Option | What it does |
| --- | --- |
| `--installed` | Chooses which store apps are installed. You can also do that in the sidebar |
| `--offline` | Uses a few made-up apps instead of the real store |
| `--data` | Uses your own answers from a JSON file |
| `--screen installer` | Shows the installer |
| `--click`, `--scroll`, `--type` | Use the desktop before the picture is taken |

[Icons and icon packs](icons.md) covers drawing icons for the interface. [Building images and testing on a PC](image.md) goes through the VM and the stick step by step.

## Writing the manual

The pages in `docs/manual/desktop` and `docs/manual/server` are what people read in the Manual app, so write them for someone using the computer and not for someone building it.

Keep it easy to scan:

- Start with what to do. Leave out why, unless it changes what the reader does.
- Keep paragraphs to about three short sentences, with one idea in each.
- Use numbered steps for anything done in order, a table for settings and choices, and a list for limits and exceptions.
- Put anything that can lose data, cost money or let someone in in bold.

To add a page, put the file in the right folder and list it in `crates/innos-ui/src/apps/manual/contents.rs`. The app understands headings, paragraphs, lists, tables, code blocks, pictures and links to other pages. The only HTML it knows is `<kbd>` for keys, like `<kbd>Ctrl</kbd> <kbd>C</kbd>`.

Show it whenever you can. A page about a screen should have a picture of that screen, and an idea with several parts is often easier to draw than to explain.

1. Save the picture in `docs/manual/images` as WebP, at twice the size it's shown at. A whole window is about 1400 pixels across. Keep it under 80 KB, because it's built into the app.
2. Add its name to `pictures.rs`.
3. Put it on a line of its own between paragraphs:

```md
![People in Settings, with the Add person button in the top right](../images/desktop-people.webp)
```

The text in brackets is for people who can't see the picture, so say what it shows. Only use example names and data in it.

The tests fail if a page isn't listed, a link goes nowhere, or a picture is missing, unused or has no description:

```sh
cargo test --manifest-path crates/innos-ui/Cargo.toml -p innos-ui manual
```

## Tests

`cargo test` in each workspace covers most things. The root one needs `rustup target add wasm32-wasip2` for the example app in `crates/innos-sdk`, which [`DESIGN.md`](../../crates/innos-sdk/DESIGN.md) explains.

### Real clusters

`e2e/` starts real clusters in Docker and tests them from the outside. Each suite runs on several layouts, from a single server to five, with and without a witness.

```sh
docker/drill.sh build                       # the server image, from your code
python3 e2e/run.py --list                   # every suite and layout
python3 e2e/run.py loss:five databases      # one layout, or every layout of a suite
python3 e2e/run.py updates:pair --only=rolling
python3 e2e/run.py --list changed           # what your changes since each suite last passed on GitHub affect
just e2e                                    # run those on GitHub, for the branch as pushed
just e2e loss engines:pair                  # run only these on GitHub
```

When a scenario fails, its logs go to `target/e2e-logs`. Set `INNOS_E2E_KEEP=1` to leave the servers running so you can look around.

| When | What runs on GitHub |
| --- | --- |
| Pull requests | The part of the short set that the changes affect |
| Every night | Everything |
| A full release of the server | Everything, and it isn't published until it passes |
| A beta | Nothing |

The run's page lists what failed, how long each suite took and the slowest tests. Every suite uploads its logs and timings.

- **When you add a file or a suite,** add a line to `e2e/changed.py`, which says which suites test which files. A change that could affect anything runs the short set.
- `AREAS` in `e2e/run.py` decides how suites are grouped on GitHub.
- Long suites are split into parts that run at the same time, such as `deploys-servers:three`. `deploys` and `deploys:three` still run every part.
- The `power` suite cuts the power for real, so anything a server hadn't flushed to its disk is lost.
- The `upgrade` suite starts a cluster on the last server release and updates it to your code, one server at a time. `python3 e2e/run.py --older` prints which version that is. To run it yourself, check that version out in another folder, build it there with `INNOS_DRILL_IMAGE=innos-older docker/drill.sh build`, and then build your own.

**On real servers.** The same suites can run on servers at DigitalOcean, where a power cut is a real one. Start **Real servers** under Actions on GitHub. It makes up to five servers, stops after 105 minutes and deletes everything it made.

- **It costs money while it runs.** The log shows the price an hour, and the total at the end.
- It needs `DIGITALOCEAN_TOKEN` in the `digitalocean` environment. The token may only need droplets, SSH keys, VPCs, firewalls and tags.
- You can also start it from your computer with `python3 e2e/run.py --on=digitalocean loss:pair`, with the token in `DIGITALOCEAN_TOKEN`. Both images must be built for x86, and the computer has to stay awake.
- If something is left over, `python3 e2e/real.py clean <run>` deletes it.
- Suites that change the test image, like `deploys` and `domains`, only run in Docker.

**`e2e/install.sh` tests `install.sh` on the machine you run it on**, so only use it on one you can throw away.

## The installer app

`just installer` runs it. You can check the Windows code from a Mac with [cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo xwin clippy --tests --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-installer --target x86_64-pc-windows-msvc
```

`just installer-dmg` builds the Mac DMG and `just installer-appimage` the Linux AppImage. `.github/workflows/installer.yml` builds all three and tests the Windows code on a real Windows machine.

An OS release that changes the installer publishes it to `cdn.innatical.com/releases/os/installer` and attaches it to the GitHub release. Released copies look for a newer one when they start, and replace themselves after you click Update.

**Signing.** CI signs and notarizes the DMG with the secrets in the `publish` environment. To sign one yourself, set `INNOS_SIGN_IDENTITY` (see `scripts/installer-dmg.sh`) and notarize it with `innship macos notarize`. The Windows exe isn't signed yet, so Windows warns people before opening it.

**The icon** is `crates/innos-installer/icons/AppIcon.icon`, which opens in Icon Composer. After changing it, run `just installer-icons` on a Mac to export the Windows and Linux versions. That also exports the DMG background if you have it in `../assets/os/dmg`, because it isn't in this repository.

## Release

Versions look like `26.50.2`, for the year, the week and a patch number. The year and week make a release line, and every part on a line works with every other part on it.

```sh
just release                 # everything that needs releasing
just release desktop ui      # a patch with only these parts
just release --beta          # a pre-release, or the next beta of one
just next-version            # only print the tag
```

`just release` pulls `main`, works out the tag, checks it, and pushes it after you confirm. The first release of a week starts that week's line, and later ones are patches on it.

**Pushing a tag is what releases.** Pushing to `main` only runs the tests. For a tag, Actions:

1. builds and tests both architectures and attaches them to the GitHub release,
2. signs everything with [innship](https://github.com/innatical/ship),
3. publishes it to `cdn.innatical.com/releases/os/<project>`,
4. bumps the versions on `main`.

Each part waits for your approval before it publishes. The interface comes first, because the server and desktop builds include it.

The projects are `server`, `desktop`, `installer`, `desktop-ui` and `server-ui`. Their settings are in `innship.toml`, and they share the signing key in `packaging/keys/release.pub`.

### Lines and parts

A `.0` tag starts a line and always releases everything. A patch can name parts, like `v26.50.2+ui` or `v26.50.2+desktop.installer`, and only the crates in those parts are bumped, along with `innos-core` for a server or desktop release.

A patch is refused if:

- it leaves out a part that changed since that part's last release, unless it's a pre-release, or
- `innos-desktop-protocol` or `innos-ui-client` changed since the line's `.0`.

Those two crates are how the interface talks to the desktop and the server. Machines only take interface updates from their own line, so a change there needs a new one. `just release` starts it for you.

### Pre-releases

A tag like `v26.50.0-beta.1` is built the same way but never becomes the latest. Install it with `inn os update --version 26.50.0-beta.1`. A server that ran a pre-release may not start on an older version afterwards.

### Taking one back

To delete a pre-release, or any release before you give the first approval:

```sh
just unrelease v26.50.0-beta.1
```

This stops the run and deletes the GitHub release and the tag. Parts that were already published are revoked and deleted from the CDN too. The version can then be released again, and stays revoked until it is.

Machines check for a new interface every 6 hours. **Wait that long before you release the same version again**, or a machine that installed the old one keeps it until the next version.

A full release that's already published can only be revoked:

```sh
just revoke 26.50.0 desktop-ui server-ui
```

This runs the **Revoke a release** workflow, which has the signing key. Clients stop offering the release, and channels that were on it go back to the newest one before it.
