# The bridge

How `innos-desktop-ui` and the compositor talk. The types are in `crates/innos-desktop-protocol`.

## Transport

One line of JSON per message, over a socket passed in `INNOS_DESKTOP_FD`.

- The UI sends `{ seq, view, body }`, where `body` is like `{ "type": "focus", "id": 3 }`. `view` is the sending window, if any.
- The compositor answers `{ seq, ok }` or `{ seq, error }`, and sends `{ event }`, `{ event, view }` and `{ command }` any time.

## Requests

| Area | Requests |
| --- | --- |
| Windows | `windows`, `open`, `ready`, `focus`, `close`, `minimize`, `maximize`, `restore`, `snap`, `move`, `resize`, `route`, `frame`, `chrome` |
| Layers | `open_layer`, `input`, `keyboard`, `dock_spots` |
| Linux apps | `apps`, `launch`, `default_apps`, `set_default_app` |
| Settings | `system`, `sound`, `set_sound`, `displays`, `set_display`, `pointer`, `set_pointer`, `keys`, `set_keys`, `keyboard_layout`, `wallpaper` |
| Clipboard | `clipboard`, `clipboard_use`, `clipboard_pin`, `clipboard_remove`, `clipboard_clear`, `clipboard_image` |
| Files | `pick_files`, `picked`, `open_file` |
| Permissions | `permit` |
| Other | `installer`, `ping` |

Leave out `id` to mean the sending window.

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

Commands ask the UI to `open` or `close` a window.

## The portal

`innos-portal` has its own connection in the same format. It can only send `pick_files` and `cancel_pick`, which are `PortalRequest` in the same crate, and anything else gets an error. The compositor sends it a `PortalState` with the look and whether HDR is on, at the start and whenever either changes.

## Versions

The compositor only runs UI builds from its own release line, the `YY.WW` of the version in their `build.json`, and otherwise falls back to an older or bundled one. Changing this crate means a new line (see [Release](../development.md#release)), so a UI is never paired with a compositor that speaks a different protocol.

