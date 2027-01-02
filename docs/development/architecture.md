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

The compositor starts `innos-desktop-ui` twice, each time on a private connection:

- `INNOS_DESKTOP_NATIVE` draws the dock and bar.
- `INNOS_DESKTOP_VIEW` draws the home screen and windows.

Nothing else is allowed to draw the desktop. If the UI crashes, it starts again in software rendering, in case the graphics driver was to blame.

`innos-portal` and `innos-companion` also get private connections, and are started again if they crash.

## Windows

From back to front, the screen has the wallpaper, the home screen, windows, and then the dock and bar. The compositor draws the wallpaper.

The compositor decides where a window is, what's in front of it, and whether it's focused, minimized, maximized or snapped. The UI asks for changes over [the bridge](#the-bridge) and hears back when they happen.

Linux apps are found through their `.desktop` files. An app that lets the compositor decorate it gets a frame with a header drawn by the UI (route `?frame=<id>`), in the color along the top of the app (`tint.rs`). Other apps keep their own title bars.

## The bridge

The UI and the compositor talk in JSON, one message to a line, over a socket passed in `INNOS_DESKTOP_FD`. `crates/innos-desktop-protocol` has every message with what it does.

- The UI sends `{ seq, view, body }`, where `body` is like `{ "type": "focus", "id": 3 }`. `view` is the sending window, if any, and leaving out `id` means that window.
- The compositor answers `{ seq, ok }` or `{ seq, error }`. It can also send an event or a command at any time.

`innos-portal` has a connection of its own in the same format, but can only send the few requests in `PortalRequest`. `innos-companion` has one too, for those in `CompanionRequest`. **Nothing else ever gets a connection**, because the bridge can unlock the screen and read the clipboard history.

The compositor only runs UI builds from its own [release line](README.md#release), and otherwise falls back to an older or bundled one. Changing the protocol means a new line, so the two always speak the same version of it.

## Who can talk to innos

On a desktop, innos doesn't listen on the network. Its sockets are in `/run/innos/seat/`, where only root can open them. systemd opens them and passes them along with `OpenFile=`, so a program was either given one or can't have one.

| Socket | Who gets it | What it allows |
| --- | --- | --- |
| `greeter.sock` | The sign-in screen | Starting a desktop, reading the setup code, making the first account |
| `session.sock` | One person's desktop | Acting as that person |
| The diskd socket | The sign-in screen of a live system | Driving `innos-diskd` |

- `session.sock` only exists from sign-in until systemd connects it. That connection is the session's only way in, so starting the desktop's programs by hand gets you nothing.
- A desktop refuses a token that belongs to someone else.
- The session ends when the person signs out or innos stops.

Programs run as the same person as the desktop. To keep them out of its memory, the compositor, the UI, `innos-portal` and `innos-companion` can't be dumped, and `ptrace_scope` is 1. Nothing secret is written where those programs can read it.

## Phones

`innos-companion` lets paired phones lock the computer, exchange copied text and send files to Downloads. The compositor starts it when someone signs in. It's the only desktop program that listens on the network, and it only does that while a phone is paired or being paired, or the person is signed in to an innaticalID.

- **Connections** are TLS 1.3 with a post-quantum key exchange, directly between the two on the local network. There are no certificates. Each side is known by its Ed25519 key, and refuses any other.
- **Pairing** is scanning a QR code with the computer's key, its addresses and a secret that works once, for five minutes. A phone without that secret can't do anything. The compositor only shows the code after the person gave their password in the desktop's [own prompt](../apps/app-api.md#confirm), which Settings never sees.
- **Pairing by innaticalID** needs no code. The computer and the phone each give innatical their name and public key, and get those of the person's other devices. innatical never has a private key or a local address, but the computer does trust it to say which phones belong to the person. The phone therefore gives a new computer nothing until the person confirms that it's theirs. A phone that signs out is removed the next time the computer asks. If innatical can't be reached, the phones that are already paired keep working for seven days, and then wait until the computer could ask again.
- **Reading the clipboard** takes the person's approval on the computer, once for each phone that paired by innaticalID. A phone that paired with a code has it from the start. The computer shows every time a phone reads it.
- **Only the local network** can reach it. Both sides refuse any address that isn't a private one, even if the computer has a public address and no firewall. Devices that aren't paired get a few short connections, so they can't keep a paired phone out.
- **Finding it again** works through DNS-SD as `_innos._tcp`, under a name made from the computer's key. It doesn't say whose computer it is.
- **While the screen is locked**, a phone can't read or change the clipboard.

innos keeps the computer's key and the paired phones in `/var/lib/innos/companion`, and only gives them to that person's desktop. Otherwise any program they run could add a phone of its own.

`crates/innos-nearby` has the connection and every message. `cargo run -p innos-companion --example computer` stands in for a desktop, so you can work on the phone app without one.

## Saved passwords

Each person's keyring opens with their sign-in password combined with a secret that only this computer's TPM can unseal. Someone with a copy of the disk can't take it elsewhere and guess the password.

- Signing in unlocks the keyring, and its key stays in memory until the person signs out. `innos-keyring` uses it for apps during that time.
- The Secrets app asks for the password again every time it's opened.
- The computer can keep a copy of each vault key in the person's innaticalID account, sealed to a key that innatical doesn't have. On a new computer, or after the TPM is reset, that's the only way to get the keyring back.

## Displays

- A display 2560 pixels or wider starts at 200% scale. People can change that for each display in Settings, and `INNOS_DESKTOP_SCALE` overrides all of them.
- Displays start out left to right, and can be plugged in and removed at any time.
- The first one, usually the laptop's own, gets the home screen, bar and dock. `INNOS_DESKTOP_PRIMARY=HDMI-A-1` picks another.

## Where it can run

- **On a real system**, it uses DRM and libinput in a logind session. Ctrl+Alt+F1 to F12 switch terminals.
- **Under X11 or another Wayland compositor**, it opens as a window.
- **Without a working graphics driver**, it draws in software on the framebuffer the firmware left behind.
