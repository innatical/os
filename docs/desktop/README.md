# innos desktop

The desktop edition: a Wayland compositor that shows the innaticalOS desktop and runs Linux apps. innos still installs on any distribution without it.

## Try it

```sh
just desktop iso dev
just desktop vm        # vnc://localhost:5901, then install
just desktop update    # after changing code
```

`just desktop preview` runs just the desktop UI on a Mac.

## Commands

| Command | What it does |
| --- | --- |
| `just desktop preview` | The desktop UI in a window on a Mac |
| `just desktop app files` | One app in its own window, on a Mac showing the Mac's own files |
| `just desktop build` / `ui` | Build the compositor / desktop UI for Linux |
| `just desktop iso [dev]` | arm64 ISO for a VM |
| `just desktop iso-pc [dev]` | x86_64 ISO for a PC; `dev` adds ssh |
| `just desktop usb [iso]` | Write an ISO to a USB stick |
| `just desktop push [host]` | Copy this checkout onto a PC running a dev stick |
| `just desktop pc-logs [host]` | Follow that PC's journal |
| `just desktop vm [no]` | Boot the ISO in QEMU; `no` boots the installed disk |
| `just desktop update [target]` | Update a system installed from a dev ISO |

## Docs

- [How it works](architecture.md)
- [The bridge](bridge.md) between the UI and the compositor
- [The app API](app-api.md), a design for features Linux apps can use
- [App permissions](permissions.md), a design with a working prototype
- [Verified apps](verified-apps.md), for developers who want innaticalOS to know their app is theirs
- [Security](security.md)
- [Live ISO and PCs](image.md)
- [Installing](installer.md)
