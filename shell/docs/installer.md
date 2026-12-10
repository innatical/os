# Installing

The USB stick is an installer. Its default entry opens the install flow (the home view at `?install`); "Try innatical OS" boots the live desktop.

The flow talks to `innos-installer`, a root service started from a socket only on the live system. See [Security](security.md) for how the flow reaches it.

## Where it installs

It lists disks other than the stick, with any systems os-prober finds, and offers to:

- erase a disk,
- use free space on a GPT disk, or
- shrink an NTFS, ext4 or btrfs partition.

A LUKS-encrypted partition (e.g. Bazzite or Fedora with encryption) asks for its passphrase or recovery key. `unlock` opens it read-only to measure the file system inside, and the install reopens it to shrink the file system, then the LUKS mapping (`cryptsetup resize`), then the partition. The passphrase is only passed to `cryptsetup` on stdin and never logged. LVM inside LUKS can't be shrunk.

When a partition can't be shrunk it says why: BitLocker (shrink it in Windows first), Windows not fully shut down because of Fast Startup or hibernation (hold Shift while choosing Shut down), or not enough free space.

It needs 20 GB. Next to another system it reuses that disk's EFI partition and shows the boot menu, with a Windows entry when there is one. On an erased disk the menu stays hidden unless Shift is held.

## Encryption

- **With TPM 2.0:** root is LUKS2, sealed to the TPM (PCR 7, the Secure Boot state), and unlocks by itself. A recovery key is shown once, as text and a QR code.
- **Without:** unencrypted.

## Disk layout

| Part | Holds |
| --- | --- |
| EFI partition | Shared with other systems when there are any |
| `/boot`, 1 GB | Each version's kernel and initramfs in `/boot/innatical/<version>`, kernel arguments in `/boot/innatical/settings` |
| Root, btrfs (zstd) | Subvolumes below |

| Subvolume | Holds |
| --- | --- |
| `@system/<version>` | The image's squashfs layers, copied as is |
| `@state` | The writable overlay, in practice `/etc` and `/var` |
| `@home` | Home folders |
| `@containers` | `/var/lib/containers` |
| `@snapshots` | Snapshots of `@state` before updates |

At boot a dracut module (`image/layer/usr/lib/dracut/modules.d/95innatical`) mounts the layers read only with `@state` on top, and makes `/usr` read only.

- There's no apt. Software comes with the image; distrobox (with podman) gives a regular Linux environment.
- The installer writes the boot menu itself, not `update-grub`: one entry per kept version, themed like the stick's.
- The version is the build time, in `/usr/lib/innatical/version`.
- Each install gets fresh ssh host keys and machine ID, and root's password is locked.

## First start

An installed system opens the welcome flow instead of the sign-in screen. It never asks for a setup code: only the sign-in screen's seat may make the first account, so the flow makes it directly, then offers to link innatical Cloud, which can be skipped. Only the USB makes the `demo` account.

## Updates

```sh
innos-installer apply <iso>
```

On an installed system, this installs a newer image next to the running one. It copies the layers, snapshots `@state` into `@snapshots`, builds the initramfs, and makes it the default boot entry. The running version stays as "innatical OS, previous version"; older ones are removed. There's no update feed yet.

## Trying it in a VM

`just vm` gives the VM a blank 40 GB disk (`image/out/disk.qcow2`), a software TPM and saved UEFI variables. After installing, `just vm no` boots from the disk. Delete `image/out/disk.qcow2` and `image/out/vars.fd` to start over.
