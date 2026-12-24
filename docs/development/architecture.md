# How the desktop fits together

## The programs

| Program | What it does |
| --- | --- |
| `innos-desktop` | The compositor, built on Smithay. It owns every window. |
| `innos-desktop-ui` | Draws the interface with GPUI, from the home screen and dock to the installer |
| `innos` | The desktop's service, which keeps accounts, settings and secrets |
| `innos-diskd` | A root service that [installs, updates and repairs](installer.md) the system |
| `innos-portal` | Gives Linux apps file pickers, the accent color and [the app API](../apps/app-api.md) over the session bus |
| `innos-keyring` | Stores Linux apps' secrets in innos, as `org.freedesktop.secrets` |
| `innos-confine` | Starts apps with only [what they're allowed to see](permissions.md) |
| `innos-unlock` | Asks for the password that [unlocks the disk](encryption.md#with-a-password), before anything else has started |

The compositor starts `innos-desktop-ui` twice, each time on a private connection. One copy draws the dock and bar (`INNOS_DESKTOP_NATIVE`) and the other draws the home screen and windows (`INNOS_DESKTOP_VIEW`). Nothing else is allowed to draw the desktop. If the UI crashes, it starts again in software rendering, in case the graphics driver was to blame.

`innos-portal` also gets a private connection, and is started again if it crashes.

## Windows

The compositor draws the wallpaper. The home screen sits above that and below every window, and the dock and bar sit above them all.

Where a window is, what's in front of it, and whether it's focused, minimized, maximized or snapped are all up to the compositor. The UI asks for changes over [the bridge](#the-bridge) and hears back when they happen.

Linux apps are found through their `.desktop` files. An app that lets the compositor decorate it gets a frame with a header drawn by the UI (route `?frame=<id>`), and the frame takes on the color along the top of the app (`tint.rs`). Other apps keep their own title bars.

## The bridge

The UI and the compositor talk in JSON, one message to a line, over a socket passed in `INNOS_DESKTOP_FD`. `crates/innos-desktop-protocol` has every message with what it does.

- The UI sends `{ seq, view, body }`, where `body` is like `{ "type": "focus", "id": 3 }`. `view` is the sending window, if any, and leaving out `id` means that window.
- The compositor answers `{ seq, ok }` or `{ seq, error }`. It can also send an event or a command at any time.

`innos-portal` has a connection of its own in the same format, but it can only send the few requests in `PortalRequest`. The bridge can unlock the screen and read the clipboard history, so nothing else ever gets a connection.

The compositor only runs UI builds from its own [release line](README.md#release), and otherwise falls back to an older or bundled one. Changing the protocol means a new line, so the two always speak the same version of it.

## Who can talk to innos

innos doesn't listen on the network on a desktop. Its sockets are in `/run/innos/seat/`, where only root can open them. systemd opens them and passes them along with `OpenFile=`, so a program was either given one or can't have one.

| Socket | Who gets it | What it allows |
| --- | --- | --- |
| `greeter.sock` | The sign-in screen | Starting a desktop, reading the setup code, making the first account |
| `session.sock` | One person's desktop | Acting as that person |
| The diskd socket | The sign-in screen of a live system | Driving `innos-diskd` |

`session.sock` only exists from the moment someone signs in until systemd connects it. That one connection is the session's only way in, so starting the desktop's programs by hand gets you nothing. A desktop also refuses a token that belongs to someone else. The session ends when the person signs out or innos stops.

Programs run as the same person as the desktop, so the compositor, the UI and `innos-portal` can't be dumped, and `ptrace_scope` is 1 to keep other programs out of their memory. Nothing secret is written to disk.

## Saved passwords

Each person's keyring opens with their sign-in password combined with a secret that only this computer's TPM can unseal. Someone with a copy of the disk can't take it elsewhere and guess the password.

Signing in unlocks the keyring, and its key stays in memory until the person signs out. `innos-keyring` uses it for apps during that time. The Secrets app asks for the password again every time it's opened.

The computer can also keep a copy of each vault key in the person's innaticalID account, sealed to a key that innatical doesn't have. On a new computer, or after the TPM is reset, that's the only way to get the keyring back.

## Displays

A display 2560 pixels or wider starts at 200% scale. People can change that for each display in Settings, and `INNOS_DESKTOP_SCALE` overrides all of them.

Displays start out left to right. The first one, which is usually the laptop's own, gets the home screen, bar and dock. `INNOS_DESKTOP_PRIMARY=HDMI-A-1` picks another. Displays can be plugged in and removed at any time.

## Where it can run

- **On a real system**, it uses DRM and libinput in a logind session. Ctrl+Alt+F1 to F12 switch terminals.
- **Under X11 or another Wayland compositor**, it opens as a window.
- **Without a working graphics driver**, it draws in software on the framebuffer the firmware left behind.
