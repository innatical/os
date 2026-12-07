# Native apps

How apps built for innatical OS work. This is the plan the SDK is built against; it changes as the first apps find gaps.

## The shape of an app

A native app is a WebAssembly component plus a manifest, and optionally a daemon.

- **The component** holds the app's logic and UI. The OS runs it with wasmtime and calls into it to draw screens and widgets, handle clicks, answer searches and react to timers. It can only reach what the OS hands it.
- **The manifest** (`innapp.toml`) names the app and declares what it needs.
- **The daemon** is an optional container for work that doesn't fit a component: heavy processing, long-running servers, existing software, anything that needs the full Linux toolbox.

The interface between the app and the OS is written in WIT (`wit/`), so any language with WebAssembly component tooling can build an app. Rust gets the `innatical-sdk` crate on top of the generated bindings.

Existing software from the store keeps running as plain Docker apps. Native is for apps that want to feel part of the OS.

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

`icon` is a square PNG or WebP, at least 256 pixels across, never SVG. `icon_style` says how it's drawn. With `"full"`, the default, it's the app's own artwork on a plain tile. With `"glyph"`, it's just the app's symbol and the desktop draws it on the same tiles as Files and Settings, the way themed icons work on Android and iOS. A glyph has no background or padding, since the desktop puts it over the middle 60% of its tile, and only its transparency is used: solid parts get the full tone and parts at about 40% opacity a softer one. It's coloured with the person's accent colour or, with colourful icons, with `hue`. Apps can still use SVG for pictures inside their own screens.

Apps get a fixed set of OS symbols for buttons, rows and menus, drawn from Font Awesome Free. Home screen icons are always the app's own.

Actions appear when someone right-clicks or long-presses the app's icon on the home screen, and open the app at that route. An app can have up to six.

Settings use the same kinds as store apps. Permissions are shown when someone installs the app and can't be widened by an update without asking again.

## What the OS gives an app

| Interface | What it does |
| --- | --- |
| `storage` | A private SQLite database, included in the app's backups |
| `identity` | Who is using the app |
| `settings` | Values from the manifest's settings |
| `notify` | Notifications, if allowed |
| `schedule` | Timers that call the app back, even when nobody has it open |
| `daemon` | Requests to the app's own daemon, starting it when needed |
| `log` | Lines in the app's log |
| `locale` | The person's time zone and 12- or 24-hour clock, from their device when known, otherwise the server's |
| `files` | Files in one folder of the person's home, named by `permissions.files`, like `~/Notes`. Deleting moves to their Trash. A write can say which version it expects, so two people editing don't silently overwrite each other |
| `wasi:http` outgoing | Web requests to the sites listed under `permissions.http` |

## What an app gives the OS

| Interface | What it does |
| --- | --- |
| `app.view`, `app.handle` | Draw a screen for a route, and answer clicks and form submissions with the next screen |
| `app.upgrade` | Create or migrate tables after install and each update |
| `widgets` | Draw home screen widgets and answer presses on them |
| `search` | Results for the desktop search |
| `events` | Timers firing and messages from the daemon |

## UI

Apps don't ship HTML or JavaScript. They return a tree of nodes (stacks, text, buttons, rows, stats, gauges, sparklines, form fields and so on, see `wit/ui.wit`) and the desktop draws it with the same components as the OS's own apps.

- Every app looks and behaves like the OS, whatever language it's written in.
- Widgets are the same trees, small, with a refresh interval.
- No app code runs on the desktop's address. The desktop holds the person's session with their server, so app JavaScript there could act as them.

Screens are stateless calls: the OS sends the route and the state the app returned last time, and the app returns the next tree. Richer pieces are OS components apps place in their tree, like `editor`: a Markdown editor that styles text as it's typed and sends it back a moment after typing stops, and before the window does anything else, without redrawing under the cursor.

Lists and layouts:

- `split` puts a list beside the item it opens, like mail or notes. Narrow windows show one pane and a back button.
- `section` gives a group of nodes a small heading, like "Today" in a list.
- `search` is a box that sends what's typed a moment after typing stops, without blocking the window.
- Rows can be `selected` and have a `menu`, shown on right-click, long press, and from a button on the row.
- Icons are an OS `symbol` (a fixed set drawn to match the desktop, like `trash` or `pin`) or an `image`. Buttons can show only their icon, with the label as their tooltip.
- Buttons can have a keyboard `shortcut`, like `mod+alt+n`, and a `menu` that opens instead of sending their action.
- `markdown` is drawn as formatted text. Links only open if they're web or mail addresses.
- The desktop search shows what each app's `search` export finds, under the app's name.
- `chrome.accent` colours a window's primary buttons, selection, cursor and focus rings. Sidebar items can show a `count`.

Each screen also returns `chrome`, the window around it, chosen per screen so a landing page and the pages under it can differ:

- `title-style`: a large title that shrinks into the header as the screen scrolls, or the small title from the start. Left out, it's large, or small when the screen has a toolbar.
- `tint`: a colour like `#3b82f6`, washed softly behind the large title.
- `toolbar-start` and `toolbar-end`: nodes from the screen's tree, usually buttons, shown in the window's toolbar. They sit beside the title when they fit and drop below it when the window is narrow.
- `sidebar`: items down the side of the window, each with a label, an optional icon, an action sent back like a button press, and whether it's the current one. On narrow windows it becomes a row of tabs.

## Daemons

A daemon is a container the OS runs for one native app.

- **Private channel.** The component reaches it with `daemon.call`, over a channel only that app can use. The daemon has no published ports.
- **Talking back.** The daemon can reach a small OS API on the same channel: send a message to its component (delivered to `events.on-daemon`), ask for a widget to refresh, or send a notification if the app may.
- **When it runs.** `run = "on-demand"` starts it on the first call and stops it after `idle_stop_minutes` without calls. `run = "always"` keeps it running in the background, which people approve at install.
- **Limits.** Memory and CPU limits come from the manifest. It has no network access unless `network` lists sites, or `["internet"]` for any.
- **Data.** Its volumes are backed up with the app.
- **SDK.** The `innatical-daemon` crate helps a Rust daemon serve the channel and call the OS, but any language that speaks HTTP over a Unix socket works.

## Versions

The WIT package is versioned (`innatical:os@0.1.0`). The OS keeps running apps built against older versions it still supports, and the manifest says which version an app targets.

## Building and installing

`inn os sdk`, part of the `inn` command-line tool that installs with innatical OS, sets up Rust, creates apps, builds them and installs them:

```sh
inn os sdk setup
inn os sdk new my-app
cd my-app
inn os sdk login https://adam.innatical.cloud
inn os sdk push
```

`inn os sdk build` packs an app into an `.inapp` file: a gzipped tar holding `innapp.toml`, `app.wasm` and the icon, with nothing else and no folders. The OS installs one from the desktop (Settings > Developer > Install from file) or from the tool. An install is unpacked into a new folder and only replaces the running version once it loads; if it doesn't, the previous version keeps running. The app's data in `native-data/` stays across updates.

The tool signs in with a developer token made in Settings > Developer. A token can only install and remove native apps, can't act as the owner, and works through the server's Cloud address or its address at home. When the server's certificate isn't from a public authority, the tool shows its fingerprint once and remembers it.

## Built-in apps

Apps that ship with innatical OS, like Notes, live in `apps/` and are built only with the SDK. `apps/build.sh` builds them into `builtin/`, which is embedded in `innos`. At startup the OS installs each one whose version differs from what's installed. They can't be removed.

## Distribution

The store catalog gains native entries: the component and manifest by URL with checksums, and the daemon image pinned by digest. Signing comes later.

## First steps

1. The host in the OS: load a component, give it `storage`, `log` and `settings`, and call `app` and `widgets`.
2. The Rust SDK, with builders for UI trees.
3. The desktop renderer for trees, app windows and a widget area on the home screen.
4. Notes, built only with the SDK (`apps/notes`).
5. Daemons, `schedule`, `notify` and outgoing HTTP.
