# innatical shell

The desktop edition's shell: a Wayland compositor that shows the innatical desktop full screen and runs real Linux apps in its windows. It's separate from `innos`, which still installs on any distribution without it.

## Try it

Needs Docker and [just](https://just.systems).

```sh
just run
```

Open `vnc://localhost:5900` (Finder: Go > Connect to Server) with the password `innos`. You get a test page and a terminal. Drag and snap windows, open a test view, and press ping to check the bridge.

To run it on the real desktop, start `bun run dev` in the frontend repo, then:

```sh
just desktop
```

It starts its own innos (account `shell` / `shell-test-password`), and desktop edits hot reload. Everything renders in software in the container, so it isn't representative of speed.

## Commands

| Command | What it does |
| --- | --- |
| `just run [url] [app]` | Shell on a test page in Docker, at `vnc://localhost:5900` |
| `just desktop [apps]` | Shell on the real desktop from `just innos` |
| `just shot` / `logs` / `stop` | Screenshot to `shot.png`, follow logs, stop the container |
| `just iso` | arm64 live ISO for UTM or `just vm` |
| `just iso-pc [dev]` | x86_64 live ISO for a PC; `dev` adds ssh for `just push` |
| `just usb [iso]` | Write an ISO to a USB stick, asking before it erases anything |
| `just push [host]` | Copy this checkout onto a PC booted from a dev stick |
| `just pc-logs [host]` | Follow that PC's journal |
| `just vm [no]` | Boot the ISO in QEMU with a blank disk and TPM; `no` boots from the disk |
| `just update [target]` | Install this checkout on a system installed from a dev ISO |

## Docs

- [How it works](docs/architecture.md): the compositor, views, native UI, windows and screens
- [The bridge](docs/bridge.md): what views can ask the compositor
- [Security](docs/security.md): seats, sockets and what a session can reach
- [Live ISO and PCs](docs/image.md): building images, USB sticks, graphics drivers and the PC dev loop
- [Installing](docs/installer.md): the installer, the disk layout and updates
