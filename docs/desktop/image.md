# Live ISO and PCs

Dev images have no root password and a root shell on the serial port.

## arm64, for a VM

```sh
just desktop iso
just desktop vm      # vnc://localhost:5901
```

"Try innatical OS" in the boot menu skips the installer, signed in as `demo` / `innatical-demo`. The desktop comes from the frontend checkout next to this repo. There's no Docker yet.

In UTM, make a Linux VM with Virtualize, turn Apple Virtualization off and give it 4 GB of memory.

## x86_64, for a PC

```sh
just desktop iso-pc
just desktop usb
```

`just desktop usb` only lists external drives and asks before erasing. Boot from the stick with the PC's boot menu key (often F12 or Esc). Windows PCs can also use the [installer app](installer.md#without-a-usb).

It boots on UEFI and BIOS. Hold Shift or Esc for the boot menu, themed from `image/boot`.

## Graphics drivers

| Card | Driver |
| --- | --- |
| NVIDIA RTX 20, GTX 16 and newer | NVIDIA's open modules, signed with innatical's key |
| Older NVIDIA, or if that fails | nouveau with NVK and Zink |
| Intel and AMD | Mesa |

With Secure Boot, NVIDIA's driver needs innatical's key enrolled. Pick "Install with NVIDIA's driver" once, restart, and confirm in the MOK manager with the password `innatical`. The private key is in `~/.config/innatical/secure-boot.key` (`just desktop secure-boot-key`).

## The PC dev loop

```sh
just desktop iso-pc dev
just desktop usb image/out/innos-desktop-amd64-dev.iso
just desktop push      # or: just desktop push 192.168.1.20
```

The dev image lets root in over ssh with your keys at `innos.local`, so don't hand it out. `push` copies your build over until the next restart, and `just desktop pc-logs` follows the journal.

## How it's built

`image/base` is Debian built with live-build, only when that folder changes (cached in `image/out/base`). On top goes a small squashfs with `image/layer` and fresh builds, so most rebuilds take seconds.
