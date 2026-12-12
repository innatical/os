# Installing

The USB stick, or the setup partition on Windows, boots into the install flow. It talks to `innos-installer`, a root service on the live system (see [Security](security.md)).

## Where it installs

It can erase a disk, use free space on a GPT disk, or shrink an NTFS, ext4 or btrfs partition. It needs 20 GB.

- Encrypted (LUKS) partitions ask for their passphrase, which only goes to `cryptsetup`. LVM inside LUKS can't be shrunk.
- BitLocker partitions have to be shrunk in Windows, or use the setup app.
- If Windows used Fast Startup, shut it down with Shift held.
- Next to another system, it shares the EFI partition and shows a boot menu.

## Without a USB

On Windows, the setup app installs next to Windows without a stick. It never erases anything.

1. Windows shrinks its partition, BitLocker or not.
2. A FAT32 partition, `INNOS_SETUP`, gets the ISO's files and `innos.setup=<partition GUID>` on its boot lines.
3. A boot entry, "innatical OS setup", starts it once. If that fails, Windows starts as usual.
4. The installer goes straight to that space and won't erase disks.
5. On first start, `innos-reclaim.service` deletes the setup partition and grows into its space.

Every change is saved to `%ProgramData%\innos-setup\prepared.json` first, so it can be undone. It needs UEFI, GPT and an ISO with `# innos-setup 1` in `grub.cfg`.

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

The welcome flow makes the first account, then offers to link Cloud.

## Updates

```sh
innos-installer apply <iso>
```

This installs a newer image next to the running one and boots it next, keeping the current version as a fallback. There's no update feed yet.

## In a VM

`just shell vm` adds a blank 40 GB disk and a TPM, and `just shell vm no` boots from that disk after installing. Delete `image/out/disk.qcow2` and `image/out/vars.fd` to start over.
