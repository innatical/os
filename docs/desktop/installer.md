# Installing

The USB stick, or the setup partition on Windows, boots into the install flow. It talks to `innos-diskd`, a root service on the live system (see [Security](security.md)).

## Where it installs

It can erase a disk, use free space on a GPT disk, or shrink an NTFS, ext4 or btrfs partition. It needs 20 GB.

- Encrypted (LUKS) partitions ask for their passphrase, which only goes to `cryptsetup`. LVM inside LUKS can't be shrunk.
- BitLocker partitions have to be shrunk in Windows, or use the installer app.
- If Windows used Fast Startup, shut it down with Shift held.
- Next to another system, it shares the EFI partition. The boot menu stays hidden: "Restart into Windows" is on the sign-in screen and in the power menu, and holding Space while the computer starts shows the menu.

## Without a USB

On Windows, the installer app installs next to Windows without a stick. Linux support is experimental. It never erases anything.

1. Windows shrinks its partition, BitLocker or not. On Linux, only a single-device btrfs root can shrink, encrypted with LUKS or not. Other layouts need free space already on the disk.
2. A FAT32 partition, `INNOS_SETUP`, gets the ISO's files and `innos.setup=<partition GUID>` on its boot lines.
3. A boot entry, "innatical OS setup", starts it once. If that fails, Windows starts as usual.
4. The installer goes straight to that space and won't erase disks.
5. On first start, `innos-reclaim.service` deletes the setup partition and grows into its space.

Every change is saved to `%ProgramData%\innos-installer\prepared.json` (on Linux, `~/.local/state/innos-installer/prepared.json`) first, so it can be undone. On Linux, the app runs itself again through `pkexec` for the changes, so it asks for a password once. It needs UEFI, GPT and an ISO with `# innos-installer 1` in `grub.cfg`.

## Encryption

With TPM 2.0 and Secure Boot on, and an image signed with the PCR key, root is LUKS2 and unlocks by itself. A recovery key is shown once. Without a TPM or with Secure Boot off, it's unencrypted, because nothing could stop another system from unlocking it.

The computer boots shim, then systemd-boot and a unified kernel image (UKI), both signed with innatical's key. The installer asks shim to trust that key, which the person confirms once on a blue MokManager screen at the next start. The UKI holds the kernel, the initramfs and a command line that's the same on every computer, so nothing about the boot can be edited.

The disk key is sealed to PCR 7 (who signed what booted), PCR 12 and 13 (nothing extra loaded), and PCR 11 through a policy signed in CI that only matches inside the initramfs. Updates don't need resealing. Right after unlocking, the initramfs extends PCR 11 so nothing else that boot can unseal the key. If that extend fails, the start stops.

The USB isn't the installed boot chain, so the installer predicts the values the installed system will have. The firmware's part of PCR 7 is the same on both starts, and where shim logged the Debian key that verified the USB's GRUB, it will log innatical's MOK entry instead. PCR 12 and 13 stay empty on a normal start. The installer seals to those values plus the signed PCR 11 policy, adding a second PCR 7 value when the USB's start loaded option ROMs that fast boot might skip. There's no weaker seal at any point. If the prediction is wrong, the TPM simply doesn't unlock: the first start asks for the recovery key and reseals after the event-log check. The first start's journal shows which happened (`the TPM unlocked the disk` or `the TPM didn't unlock the disk`), and once the check passes it replaces the install-time slots with one for that start.

When the TPM won't unlock, for example after a firmware update, the initramfs asks for the recovery key and reseals only if the same check passes, so typing the key during a tampered start never hands the attacker a sealed key.

CI needs `SECURE_BOOT_KEY` and `PCR_SIGNING_KEY`. Without them, the build is unsigned and only boots with Secure Boot off. The build runs in two steps: a privileged one that builds the image and initramfs, which sees the Secure Boot key only when it rebuilds the base for NVIDIA's modules, and an unprivileged one without network that signs. Never sign a local build with the real keys; `build.sh` refuses to sign a dev image with the PCR key.

Every UKI signed with the PCR key can unseal every disk sealed to it, so the key is the way to revoke a release. To rotate it, set the old key as `PCR_SIGNING_KEY_PREVIOUS` and the new one as `PCR_SIGNING_KEY`. Releases are then signed with both, and each disk reseals to the new key at its next start. Once the old key is dropped, UKIs signed only with it stop unsealing disks that have moved.

## Disk layout

| Part | Holds |
| --- | --- |
| EFI | shim, systemd-boot and its settings, shared with other systems |
| `/boot`, 1 GB, FAT32 (XBOOTLDR) | One UKI per kept version in `/boot/EFI/Linux` |
| Root, btrfs | Subvolumes below |

| Subvolume | Holds |
| --- | --- |
| `@system/<version>` | The image's squashfs layers |
| `@state` | The writable overlay (`/etc`, `/var`) |
| `@home` | Home folders |
| `@containers` | `/var/lib/containers` |
| `@snapshots` | `@state` before updates |

At boot, a dracut module (`95innatical`) unlocks the disk with `innos-diskd unlock` and mounts the layers read only with `@state` on top. `apt` offers to run in a Debian distrobox instead, and `brew` installs into `/home/linuxbrew`. systemd-boot lists each kept version and falls back to the previous one if a new one fails to start three times. A start counts once the desktop is up, when `innos-bless.service` drops the try counter from the UKI's name. Updates only rewrite boot files whose contents changed, so shim isn't touched unless it's new.

## First start

The welcome flow makes the first account, then offers to sign in to an innatical account. The person approves the sign-in on another device, so the computer never needs a browser. The image runs the desktop build of innos, which leaves out the server features and never joins a cluster. Once signed in, the computer keeps a copy of each vault key in that account, sealed to the account's own key so innatical can't read it. If the computer later can't open a vault, for example after a firmware change, the person can unlock it again by approving the request from their account.

## Updates

```sh
innos-diskd apply <iso>
```

This installs a newer image next to the running one and boots it next, keeping the current version as a fallback. There's no update feed yet.

The USB can also update or repair an installed system. It asks for the recovery key, copies its image in again, rewrites the boot files and boot entry, and can reset system settings while keeping accounts, Wi-Fi and innos's own data. Repairing a system from before the signed boot chain moves it over, and its first start asks for the recovery key once.

## In a VM

`just desktop vm` adds a blank 40 GB disk and a TPM, and `just desktop vm no` boots from that disk after installing. Delete `image/out/disk.qcow2` and `image/out/vars.fd` to start over.
