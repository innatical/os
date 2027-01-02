# Native apps

This is the plan the SDK follows, and it changes as apps find gaps in it.

## How an app is built

| Part | What it is |
| --- | --- |
| Component | The app itself, a WebAssembly component that the OS runs with wasmtime. It can only reach what the OS gives it |
| Manifest | `innapp.toml`, with its name, permissions, settings, widgets and actions |
| Daemon | An optional container, for work a component can't do, like heavy processing or existing Linux software |

The OS calls into the component to draw screens and widgets, handle input, keep search up to date and run timers.

The interface is written in WIT (`wit/`), so any language with component tooling works. Rust gets the `innos-sdk` crate on top. Store apps that are plain Docker apps keep working as they are.

## Manifest

```toml
id = "notes"
name = "Notes"
version = "1.0.0"
icon = "icon.png"
icon_style = "glyph"
hue = "#f59e0b"
component = "notes.wasm"

[permissions]
notifications = true
http = ["api.github.com"]
files = "Notes"
search = true

[[settings]]
id = "SORT"
name = "Sort notes by"
kind = "choice"
choices = [["edited", "Last edited"], ["title", "Title"]]
default = "edited"

[[widgets]]
name = "recent"
title = "Recent notes"
sizes = ["small", "medium"]

[[actions]]
title = "New note"
route = "/new"

[daemon]
image = "ghcr.io/example/notes-indexer:1.0.0"
run = "on-demand"
idle_stop_minutes = 10
memory_mb = 512
network = []
```

- `icon` is a square PNG or WebP of at least 256 pixels.
- `icon_style = "full"`, the default, shows the artwork on a plain tile.
- `icon_style = "glyph"` draws the icon's transparency as a symbol over the middle 60% of a system tile, tinted with the person's accent or `hue`. Leave out the background and padding.
- `actions`, up to six, appear when someone right-clicks or long-presses the icon.
- `permissions` are shown at install, and an update can't widen them without asking again.

## What the OS gives an app

| Interface | What it does |
| --- | --- |
| `storage` | A private SQLite database, backed up with the app |
| `identity` | Who is using the app |
| `settings` | Values from the manifest's settings |
| `notify` | Notifications, if allowed |
| `schedule` | Timers that call the app back |
| `daemon` | Requests to the app's own daemon, starting it when needed |
| `log` | Lines in the app's log |
| `locale` | The person's time zone and clock format |
| `files` | One folder in the person's home, like `~/Notes`, with writes that can check the version they expect |
| `search` | Items the person can find from the desktop's search, with `permissions.search` |
| `wasi:http` outgoing | Web requests to the sites listed under `permissions.http` |

## What an app gives the OS

| Interface | What it does |
| --- | --- |
| `app.view`, `app.handle` | Draw a screen for a route and answer input with the next one |
| `app.upgrade` | Create or migrate tables after install and updates |
| `widgets` | Draw home screen widgets and answer presses |
| `events` | Timers, messages from the daemon, and catching up when search opens |

## Search

Apps add items to search ahead of time, so they never see what someone types. When search opens, the OS calls `events.on-search`, and the app compares `search.added` with what it has now, then adds and removes what changed. Each item has a title, a route to open, and optionally text to find it by.

Items belong to the person using the app. They're cleared when the app's version changes or it's uninstalled, and people can turn an app off in **Settings > Search**. `apps/notes/src/finding.rs` is a complete example.

## UI

Apps return a tree of nodes instead of HTML (see `wit/ui.wit`), and the desktop draws it with its own components. Every app looks like part of the OS, and no app code runs on the desktop's address.

Screens are stateless. The OS sends the route and the app's last state, and gets the next tree back. Widgets are smaller trees with a refresh interval.

Some nodes are worth knowing about:

- `split` shows a list beside the open item, and narrow windows show one pane at a time.
- `editor` is a Markdown editor that sends text back after a pause in typing.
- `search` sends what's typed after a pause, without blocking the window.
- Rows can be `selected` and have a `menu`, and buttons can have a `shortcut` like `mod+alt+n`.
- Icons are either an OS `symbol` from Font Awesome Free or an `image`.
- `markdown` only opens web and mail links.

Each screen also returns `chrome` for its window:

| Field | What it does |
| --- | --- |
| `layout` | `page` puts the screen straight on the window, which scrolls as a whole. `fixed` puts it on a card that keeps to the window's height and scrolls inside, which suits lists and editors |
| `title-style` | Picks a large title that shrinks on scroll, or a small one |
| `tint` | Colors the area behind the large title |
| `accent` | Colors buttons, selection and focus rings |
| `toolbar-start`, `toolbar-end` | Hold buttons |
| `sidebar` | Lists items that turn into tabs on narrow windows |

## Daemons

The component calls its daemon with `daemon.call` over a private channel. On the same channel, the daemon can message the component (`events.on-daemon`), refresh widgets and send notifications.

- **Running:** `run = "on-demand"` stops it after `idle_stop_minutes` without calls. `"always"` keeps it running and needs approval at install.
- **Network:** it has none unless `network` lists sites or `["internet"]`, and it never has published ports.
- **Data:** its volumes are backed up with the app.

The `innos-daemon` crate helps in Rust, though anything that speaks HTTP over a Unix socket works.

## Versions

The WIT package is versioned (`innos:os@0.1.0`), and the OS keeps running apps built against older versions it still supports.

## Building and installing

```sh
inn os sdk setup
inn os sdk new my-app
cd my-app
inn os sdk login https://adam.innatical.cloud
inn os sdk push
```

Make the token for `login` in Settings > Developer. It can only install and remove native apps.

`inn os sdk build` makes an `.inapp` file, a gzipped tar of `innapp.toml`, `app.wasm` and the icon. You can install one from Settings > Developer too.

A new version replaces the old one only once it loads. The data in `native-data/` survives updates.

## Built-in apps

Apps that ship with innaticalOS, like Notes, live in `apps/`. `apps/build.sh` builds them into `builtin/`, which is embedded in `innos`, and the OS installs any whose version changed at startup. They can't be removed.

## Distribution

The store will list native apps by URL with checksums, and pin daemon images by digest. Signing comes later.
