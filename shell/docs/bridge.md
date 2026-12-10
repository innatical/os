# The bridge

How `innos-shell-ui` and the compositor talk. The types live in the `innos-shell-protocol` crate (`protocol/src/lib.rs`), which both sides build against.

## Transport

- The compositor starts the UI with one end of a Unix socket pair in `INNOS_SHELL_FD`.
- Each message is one line of JSON.
- The UI sends an `Envelope`: `{ seq, view, body }`. `body` is a `Request`, tagged by `type` in snake case, like `{ "type": "focus", "id": 3 }`. `view` says which window sent it; leave it out for the dock, bar or home screen.
- The compositor answers with `{ seq, ok }` or `{ seq, error }`, and sends events (`{ event }`, or `{ event, view }` for one window) and commands (`{ command }`) whenever it wants.

## Requests

| Area | Requests |
| --- | --- |
| Windows | `windows`, `open`, `ready`, `focus`, `close`, `minimize`, `maximize`, `restore`, `snap`, `move`, `resize`, `route`, `frame`, `chrome` |
| Layers | `open_layer`, `input`, `keyboard`, `dock_spots` |
| Linux apps | `apps`, `launch`, `default_apps`, `set_default_app` |
| Settings | `system`, `sound`, `set_sound`, `displays`, `set_display`, `pointer`, `set_pointer`, `keys`, `set_keys`, `keyboard_layout`, `wallpaper` |
| Clipboard | `clipboard`, `clipboard_use`, `clipboard_pin`, `clipboard_remove`, `clipboard_clear`, `clipboard_image` |
| Files | `pick_files`, `picked` |
| Other | `installer`, `ping` |

A window's requests leave out `id` to mean itself, and ask for `move` or `resize` when its header or edges are pressed.

## Events

| Event | Goes to | When |
| --- | --- | --- |
| `windows` | Home screen and layers | Any window changes |
| `state` | A window | It's maximized or restored |
| `route` | A window | Its route changes |
| `shortcut` | The dock | The search or clipboard shortcut is pressed |
| `layer` | The UI | A window it opened is accepted as the dock or bar |
| `look` | The UI | The accent or dark mode changes |
| `frame` | A frame | The framed app's title, maximized or focused state changes |
| `clipboard` | The UI | The clipboard history changes |
| `keys` | The UI | Keyboard settings change |

Commands are the compositor asking the UI to `open` or `close` a window view.

## Versions

`VERSION` and `OLDEST` in the crate set which protocol versions this compositor speaks. Each UI build ships a `build.json` with its `protocol`, and the compositor skips builds outside that range, or withdrawn ones, and falls back to an older build or the bundled one. Bump `VERSION` when you change the protocol in a way old UIs can't follow.

## The WebKit view

`innos-shell-view` still exists for sign-in flows and for development against a separate innos. Its pages reach the same requests through a thin script (`view/src/bridge.js`) that passes them to WebKit's message handler. Only a page's top frame gets it.
