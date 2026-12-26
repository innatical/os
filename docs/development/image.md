# Building images and testing on a PC

Dev images have no root password and leave a root shell on the serial port. Add `dev` to an ISO command and it also accepts ssh. Don't hand those images to anyone.

## In a VM, on arm64

```sh
just desktop iso
just desktop vm      # vnc://localhost:5901
```

The VM has a blank 40 GB disk and a TPM. After installing, `just desktop vm no` starts from that disk, and `just desktop update` sends it your changes. Delete `image/out/disk.qcow2` and `image/out/vars.fd` to start over.

**Try innaticalOS** in the boot menu skips the installer and opens a live desktop with no password.

To use UTM instead, make a Linux VM with Virtualize, turn Apple Virtualization off, and give it 4 GB of memory.

## On a PC, on x86_64

```sh
just desktop iso-pc
just desktop usb
```

`just desktop usb` only lists external drives, and asks before it erases one. Start the PC from the stick with its boot menu key, which is often F12 or Esc. A Windows PC can also use the [installer app](installer.md#without-a-usb-stick) and skip the stick.

The stick starts on both UEFI and BIOS computers. Hold Shift or Esc to see the boot menu, which gets its look from `image/boot`.

## Graphics drivers

| Card | Driver |
| --- | --- |
| NVIDIA RTX 20, GTX 16 and newer | NVIDIA's open modules, signed with innatical's key |
| Older NVIDIA cards, or if that one fails | nouveau, with NVK and Zink |
| Intel and AMD | Mesa |

With Secure Boot on, the firmware has to trust innatical's key before NVIDIA's driver can load. Choose **Install with NVIDIA's driver** once, restart, and confirm in the MOK manager with the password `inn`.

The private half of that key lives in `~/.config/innos/secure-boot.key`, and `just desktop secure-boot-key` makes one.

## Working on a PC

Rebuilding a stick for every change would take forever, so start the PC from a dev stick once and push changes to it over the network:

```sh
just desktop iso-pc dev
just desktop usb image/out/innos-desktop-amd64-dev.iso
just desktop push      # or: just desktop push 192.168.1.20
```

The dev image lets root in over ssh with your keys, at `innos.local`. What you push lasts until the PC restarts. `just desktop pc-logs` follows its journal.

## How an image is built

`image/base` is Debian, built with live-build. It only rebuilds when that folder changes, and the result is kept in `image/out/base`. Your fresh builds and `image/layer` go on top as a small squashfs, so most rebuilds take seconds.

## Where the packages come from

Packages in the image only change when someone commits newer ones:

| File | Pins |
| --- | --- |
| `image/base/snapshot` | Debian sid as it was at one moment, from [snapshot.debian.org](https://snapshot.debian.org) |
| `image/base/nvidia/versions` | NVIDIA's driver, from NVIDIA's repository |
| `image/base/mac/kernel` | The Mac kernel, from Debian's Apple silicon archive |

On the first of every month, the **Image packages** workflow moves all three to the newest versions, builds every image and opens a pull request that lists what changed. Security fixes only arrive when you merge it. To do it yourself, for example before a release:

```sh
just desktop packages
```

The build warns once the packages are over 45 days old. The Mac archive only keeps a kernel for a few months, so a Mac image can't be built from pins much older than that.

Every build also compares the packages in the image with `packaging/packages.json` and stops if one is blocked. Servers follow the same list. When a bad package turns up, add its exact versions there, because a range can also catch another distribution's fixed version.
