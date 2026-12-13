# Installing

The USB stick, or the setup partition on Windows, boots into the install flow. It talks to `innos-diskd`, a root service on the live system (see [Security](security.md)).

## Where it installs

It can erase a disk, use free space on a GPT disk, or shrink an NTFS, ext4 or btrfs partition. It needs 20 GB.

- Encrypted (LUKS) partitions ask for their passphrase, which only goes to `cryptsetup`. LVM inside LUKS can't be shrunk.
- BitLocker partitions have to be shrunk in Windows, or use the installer app.
- If Windows used Fast Startup, shut it down with Shift held.
- Next to another system, it shares the EFI partition and shows a boot menu.

## Without a USB

On Windows, the installer app installs next to Windows without a stick. Linux support is experimental. It never erases anything.

1. Windows shrinks its partition, BitLocker or not. On Linux, only a single-device btrfs root can shrink, encrypted with LUKS or not. Other layouts need free space already on the disk.
2. A FAT32 partition, `INNOS_SETUP`, gets the ISO's files and `innos.setup=<partition GUID>` on its boot lines.
3. A boot entry, "innatical OS setup", starts it once. If that fails, Windows starts as usual.
4. The installer goes straight to that space and won't erase disks.
5. On first start, `innos-reclaim.service` deletes the setup partition and grows into its space.

Every change is saved to `%ProgramData%\innos-installer\prepared.json` (on Linux, `~/.local/state/innos-installer/prepared.json`) first, so it can be undone. On Linux, the app runs itself again through `pkexec` for the changes, so it asks for a password once. It needs UEFI, GPT and an ISO with `# innos-installer 1` in `grub.cfg`.

## Encryption

With TPM 2.0, root is LUKS2 sealed to PCR 7 and unlocks by itself. A recovery key is shown once. Without a TPM, it's unencrypted.

## Disk layout

| Part | Holds |
| --- | --- |
| EFI | Shared with other systems |
| `/boot`, 1 GB | Kernels in `/boot/innatical/<version>` |
| Root, btrfs | Subvolumes below |

| Subvolume | Holds |
| --- | --- |
| `@system/<version>` | The image's squashfs layers |
| `@state` | The writable overlay (`/etc`, `/var`) |
| `@home` | Home folders |
| `@containers` | `/var/lib/containers` |
| `@snapshots` | `@state` before updates |

At boot, a dracut module (`95innatical`) mounts the layers read only with `@state` on top. There's no apt, so use distrobox for other software. The installer writes its own boot menu with one entry per kept version.

## First start

The welcome flow makes the first account, then offers to sign in to an innatical account. The person approves the sign-in on another device, so the computer never needs a browser. The image runs the desktop build of innos, which leaves out the server features and never joins a cluster. Once signed in, the computer keeps a copy of each vault key in that account, sealed to the account's own key so innatical can't read it. If the computer later can't open a vault, for example after a firmware change, the person can unlock it again by approving the request from their account.

## Updates

```sh
innos-diskd apply <iso>
```

This installs a newer image next to the running one and boots it next, keeping the current version as a fallback. There's no update feed yet.

## In a VM

`just desktop vm` adds a blank 40 GB disk and a TPM, and `just desktop vm no` boots from that disk after installing. Delete `image/out/disk.qcow2` and `image/out/vars.fd` to start over.
