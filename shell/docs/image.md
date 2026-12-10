# Live ISO and PCs

The image is for development: root has no password and there's a root shell on the serial port.

## arm64, for a VM

```sh
just iso
```

Builds `image/out/innos-shell-arm64.iso`. It sets innos up and opens the installer. "Try innatical OS" in the boot menu starts the desktop instead, signed in as `demo` / `innatical-demo`.

- The desktop comes from the frontend checkout next to this repo, signed with your desktop signing key. innos comes from the `innos-dev` image that `just up` builds.
- Store apps that need Docker don't work yet; the image has no Docker.
- **UTM on Apple silicon:** new VM, Virtualize, Linux, Apple Virtualization off, the ISO as boot image, 4 GB of memory, default display.
- **QEMU:** `just vm`, at `vnc://localhost:5901`.

## x86_64, for a PC

```sh
just iso-pc
just usb
```

Builds `image/out/innos-shell-amd64.iso` and writes it to a stick. `just usb` only lists external drives, asks you to type the one to erase, refuses drives over 256 GB without `--force`, and ejects when done. Boot the PC from the stick from its boot menu (usually F12, F11, F8 or Esc).

- Boots on UEFI and BIOS, with firmware for Intel, AMD and NVIDIA graphics and common Wi-Fi and Ethernet.
- Goes straight to the logo. Hold Shift or press Esc for the boot menu, themed from `image/boot` (applied at packaging, so it doesn't rebuild the base).

## Graphics drivers

The default entry picks one with `innos-gpu`:

| Card | Driver |
| --- | --- |
| NVIDIA RTX 20, GTX 16 and newer | NVIDIA's open kernel modules (DKMS, signed with innatical's key) |
| Older NVIDIA, or if NVIDIA's can't load | nouveau with Mesa's NVK and Zink |
| Intel and AMD | Mesa |

- The boot menu can force either NVIDIA option ("Install with NVIDIA's driver", "Install with open graphics drivers").
- **Secure Boot:** the PC doesn't trust innatical's key until it's enrolled, so the default falls back to nouveau. Picking the NVIDIA entry once explains the step: restart, confirm in the blue MOK manager with the password `innatical`.
- The certificate is `image/base/secure-boot.der`. The private key stays in `~/.config/innatical/secure-boot.key` (`just secure-boot-key`) and never goes in the image.

## The PC dev loop

```sh
just iso-pc dev
just usb image/out/innos-shell-amd64-dev.iso
just push
```

- The dev image runs sshd for root with the keys in `~/.ssh` and your ssh agent (no passwords), at `innos.local` on wired networks.
- `just push` builds innos, the shell, the desktop and `image/layer`, copies them over and restarts innos and the shell. `just push 192.168.1.20` if `innos.local` doesn't resolve.
- Pushed changes last until the PC restarts.
- `just pc-logs` follows its journal.
- Changes to `image/base` (packages, kernel, drivers) need a new stick.
- Don't hand out a dev image.

## How the image is built

Two layers:

- `image/base`: Debian with everything installed, built with live-build only when that folder changes, kept in `image/out/base`. Delete it to rebuild from scratch.
- On top, a small squashfs with `image/layer` and freshly built innos, shell and desktop. Most rebuilds take seconds after compiling.

If the VM's GPU can't allocate buffers, `innos-shell-view` hides it from WebKit, which then draws in software.
