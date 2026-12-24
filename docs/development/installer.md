# Installing, updating and repairing

The USB stick starts straight into the installer, and so does the setup partition the Windows app makes. The installer is the ordinary interface, and it asks `innos-diskd`, a root service on the live system, to do the work. [How the desktop fits together](architecture.md#who-can-talk-to-innos) explains why nothing else can ask.

## Where it can install

It needs 20 GB, and it can erase a disk, use free space on a GPT disk, or make room by shrinking an NTFS, ext4 or btrfs partition.

- A LUKS partition can be shrunk once you give its passphrase, which only goes to `cryptsetup`. LVM inside LUKS can't be shrunk.
- A BitLocker partition has to be shrunk from Windows, either by hand or with the installer app.
- If Windows was shut down with Fast Startup, its partition is still in use. Shut it down again with Shift held.

Next to another system, innaticalOS shares its EFI partition. The boot menu stays hidden, because **Restart into Windows** is on the sign-in screen and in the power menu. Hold Space while the computer starts to see the menu anyway.

## Without a USB stick

The installer app can install next to Windows with no stick at all. It works on Linux too, but that's experimental. It never erases anything.

1. It shrinks the Windows partition, with or without BitLocker. On Linux it can only shrink a btrfs root on a single device, with or without LUKS, and any other layout needs free space on the disk already.
2. It makes a FAT32 partition called `INNOS_SETUP`, copies the ISO's files onto it, and adds `innos.setup=<partition GUID>` to their boot lines.
3. It adds a boot entry, "innaticalOS setup", that is used once. If that fails, Windows starts as usual.
4. The installer goes straight to the space that was made and refuses to erase disks.
5. When the new system starts for the first time, `innos-reclaim.service` deletes the setup partition and grows into its space.

Every change is written down before it's made, so it can be undone. The record is `%ProgramData%\innos-installer\prepared.json` on Windows and `~/.local/state/innos-installer/prepared.json` on Linux. The Linux app restarts itself through `pkexec` to make the changes, so it asks for a password once.

It needs UEFI, a GPT disk, and an ISO with `# innos-installer 1` in its `grub.cfg`.

## The disk

| Partition | What's on it |
| --- | --- |
| `/efi` (ESP) | shim, systemd-boot and its settings, shared with other systems |
| `/boot`, 1 GB, FAT32 (XBOOTLDR) | One UKI for each version that's kept, in `/boot/EFI/Linux` |
| Root, btrfs, [encrypted](encryption.md) when it can be | The subvolumes below |

The ESP isn't mounted under `/boot`, because FAT ignores case and `/boot/EFI` would land inside it.

| Subvolume | What's in it |
| --- | --- |
| `@system/<version>` | The image, as squashfs layers |
| `@state` | Everything that's been written on top of it (`/etc`, `/var`) |
| `@home` | Home folders |
| `@containers` | `/var/lib/containers` |
| `@snapshots` | Copies of `@state` from before each update |

When the computer starts, a dracut module (`95innos`) unlocks the disk with `innos-diskd unlock` and mounts the layers read only, with `@state` on top. Since the system itself can't be changed, `apt` offers to run in a Debian distrobox, and `brew` installs into `/home/linuxbrew`.

### If a version won't start

systemd-boot lists every version that's kept. A new one gets three tries, and then the computer goes back to the one before. A start counts as good once the desktop is up, which is when `innos-bless.service` removes the try counter from the UKI's name.

Updates only rewrite boot files whose contents changed, so shim is left alone unless it's new.

## The first start

The welcome flow makes the first account and then offers to sign in with innaticalID. The person approves that on another device, so the new computer never needs a browser for it.

If they do, it can also [get their saved passwords back](architecture.md#saved-passwords) later.

## Updates

A desktop release has the image's squashfs layers next to the ISOs, stored by innship in chunks that releases share. **Settings > Updates** only downloads the layers that differ from the ones that are running, and builds those out of chunks the computer already has where it can. A small change to the base is a small download.

`innos-diskd apply-staged` then puts the new image next to the running one, links the layers that didn't change, and makes it the one that starts next. The update is finished by restarting, and the current version stays as the fallback.

### Bringing settings along

The first time a new image starts, it goes through `@state` before mounting it:

- Files that are exact copies of the old image's are dropped, so the new versions show through.
- Files that the person or innos changed are kept.
- System accounts that the new image added are merged into `/etc/passwd`, `/etc/group` and their shadow files.
- Anything under `/usr` is dropped. `/usr` is read only, so a copy there could only hide the image.

None of this breaks the old image, so it's always safe to go back.

### By hand

`innos-diskd apply <iso>` installs the image from an ISO, and `just desktop update` pushes the top layer of a dev build.

## Repairing

The stick can also update or repair a system that's already installed. It asks for the recovery key, or for a password on a disk that unlocks with one. It then copies its image in again and rewrites the boot files and boot entry. It can reset system settings too, and that keeps accounts, Wi-Fi and innos's own data.

A system from before the signed boot chain is moved over to it, and asks for the recovery key the first time it starts.
