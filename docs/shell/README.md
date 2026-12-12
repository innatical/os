# innatical shell

The desktop edition: a Wayland compositor that shows the innatical desktop and runs Linux apps. innos still installs on any distribution without it.

## Try it

```sh
just shell iso dev
just shell vm        # vnc://localhost:5901, then install
just shell update    # after changing code
```

`just shell preview` runs just the desktop UI on a Mac.

## Commands

| Command | What it does |
| --- | --- |
| `just shell preview` | The desktop UI in a window on a Mac |
| `just shell build` / `ui` | Build the compositor / desktop UI for Linux |
| `just shell iso [dev]` | arm64 ISO for a VM |
| `just shell iso-pc [dev]` | x86_64 ISO for a PC; `dev` adds ssh |
| `just shell usb [iso]` | Write an ISO to a USB stick |
| `just shell push [host]` | Copy this checkout onto a PC running a dev stick |
| `just shell pc-logs [host]` | Follow that PC's journal |
| `just shell vm [no]` | Boot the ISO in QEMU; `no` boots the installed disk |
| `just shell update [target]` | Update a system installed from a dev ISO |

## Docs

- [How it works](architecture.md)
- [The bridge](bridge.md) between the UI and the compositor
- [Security](security.md)
- [Live ISO and PCs](image.md)
- [Installing](installer.md)
