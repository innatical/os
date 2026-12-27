# Disk encryption

The disk is always encrypted with LUKS2. What unlocks it depends on the computer.

| Computer | What unlocks the disk |
| --- | --- |
| TPM 2.0, with Secure Boot on | The computer does it by itself |
| No TPM, Secure Boot off, or a Mac | The sign-in password |

The first kind also needs an image signed with the PCR key, which every release is. Both kinds have a recovery key, shown once during the install.

## With the TPM

The TPM only gives up the disk key to a system that hasn't been tampered with. That takes a boot chain that can't be edited, and a key sealed to exactly that chain.

### What starts

1. The firmware starts shim.
2. shim starts systemd-boot, which is signed with innatical's key.
3. systemd-boot starts a unified kernel image (UKI), signed with the same key.

The installer asks shim to trust that key, and the person confirms it once on a blue MokManager screen at the next start.

The UKI has the kernel, the initramfs and a command line that's the same on every computer, so nothing about the boot is left outside the signature.

### What the key is sealed to

| PCR | Makes sure that |
| --- | --- |
| 7 | The right keys signed what started |
| 11 | This is one of our UKIs, and it's still in the initramfs |
| 12 and 13 | Nothing extra was loaded |

PCR 11 is checked through a policy signed in CI, so a new version unlocks the disk without sealing the key again.

As soon as the disk is open, the initramfs extends PCR 11 so nothing that runs later can unseal the key. If it can't, the start stops there.

### Sealing it from the stick

The stick doesn't start through the chain it's installing, so the installer predicts what the TPM will measure:

- **PCR 7** has the same firmware part. Where shim logged the Debian key that verified the stick's GRUB, it will log innatical's MOK entry instead.
- **PCR 12 and 13** only get the separator that systemd adds in the initramfs before the disk unlocks. PCR 7 ends with it too.
- **Option ROMs** that fast boot might skip add a second value for PCR 7.

There's never a weaker seal to fall back on. If the prediction is wrong, the first start asks for the recovery key.

Either way, the first start checks the firmware's event log. Once that passes, it replaces the install-time slots with one for the values it saw. Its journal says `the TPM unlocked the disk` or `the TPM didn't unlock the disk`.

### When the TPM won't unlock

This can happen after a firmware update. The initramfs asks for the recovery key, and only seals the key again if the event log passes the same check. Typing the recovery key into a tampered computer never gives the attacker a sealed key.

### Replacing a used recovery key

`innos-recovery-key.service` does each step as root:

1. When the recovery key opens the disk, or the stick repairs it, its `innos-recovery` token is marked `used`.
2. Every start with a marked token writes `/run/innos/recovery-key-used`, and the desktop offers a new key when an administrator signs in.
3. The new key gets its own slot and a `pending` ID. The old one works until that ID is confirmed.

If nobody confirms it, the next offer replaces it.

## With a password

The installer asks for a password, typed on the keyboard layout chosen in the top right corner. At every start, the initramfs asks for it, unlocks the disk, and leaves it for innos to use once.

- The first start makes the first account with it. Later ones sign in whoever it belongs to.
- If two people share a password, the sign-in screen asks which of them it is.
- The recovery key works at the same prompt but doesn't sign anyone in. A separate field for it only appears after five wrong passwords.

Each person has their own LUKS slot, marked with an `innos-password` token. `innos-disk-password.service` adds and removes them along with people. A disk has 32 slots, and the disk key and the recovery key take two.

### The unlock screen

`innos-unlock` is a small program in the initramfs that looks like the sign-in screen. No graphics driver runs that early, so it draws straight to `/dev/fb0`. It works with a mouse, touchpad, touchscreen or only a keyboard, and passes what's typed to `innos-diskd`.

If it can't start or crashes, `innos-diskd` uses the plain systemd prompt. Serial consoles always get that one.

To see every state of it as pictures:

```sh
INNOS_PICTURES=/some/folder cargo test -p innos-unlock pictures -- --ignored
```

The keyboard layout is kept in the LUKS header, because it's needed before the disk is open. The image has a console keymap for each layout in `image/keyboards`. Choosing another one on the unlock screen only lasts for that start.

### What this doesn't do

A password protects a lost or stolen computer. It can't tell you that someone changed the boot files, which is what the TPM and Secure Boot are for.

If Secure Boot is turned on later and the PC passes the event log check, its next start seals the disk to the TPM and stops asking for a password.

## The signing keys

CI needs `SECURE_BOOT_KEY` and `PCR_SIGNING_KEY`. Without them, the build isn't signed and only starts with Secure Boot off.

It builds in two steps, to keep the keys away from as much as possible:

1. A privileged step makes the image and initramfs. It only sees the Secure Boot key when it rebuilds the base for NVIDIA's modules.
2. A step without privileges or a network does the signing.

**Never sign a local build with the real PCR key.** `build.sh` refuses to sign a dev image with it.

### Local builds

`just desktop iso`, `iso-pc` and `update` sign with a dev key, made the first time you need it at `~/.config/innos/pcr-signing-dev.key`. Dev installs on real hardware are encrypted too, and your dev key only unseals disks installed from your own builds.

If you move an install between dev and release builds, it asks for the recovery key once and then seals to the new key.

### Changing the PCR key

Every UKI signed with the PCR key can unseal every disk that's sealed to it, so changing the key is how a release is revoked.

1. Set the old key as `PCR_SIGNING_KEY_PREVIOUS` and the new one as `PCR_SIGNING_KEY`. Releases are then signed with both, and each disk seals to the new key the next time it starts.
2. Once disks have had time to move, drop the old key. UKIs signed only with that one can't unseal them anymore.

## Testing it

```sh
just desktop vmtest             # everything
just desktop vmtest x86         # OVMF
just desktop vmtest password    # no TPM or Secure Boot
```

`arm64` uses EDK2 built with Secure Boot and TPM support, and `arm64-debian` uses Debian's AAVMF.

You need Docker, `brew install qemu swtpm`, and the desktop's binaries from `just desktop arm-bins` or `pc-bins`. `innos-diskd` and `innos-unlock` are rebuilt from your checkout.

Each run builds a dev ISO signed with throwaway keys, installs it with diskd, and checks that:

- the first start unlocks with the values predicted during the install,
- that start is counted as good, and the next one unlocks too,
- a boot credential next to the UKI makes it ask for the recovery key, without sealing to it,
- the next clean start unlocks again, and the used recovery key can be replaced,
- after the TPM is cleared, the recovery key seals the disk again and the next start unlocks.

`password` checks that passwords unlock the disk.

A full run is slow, because EDK2 with Secure Boot stalls under HVF and everything has to be emulated.

- `--reuse-iso` skips building the ISO.
- `--keep` leaves a failed VM running so you can ssh in.
- Keys, firmware, logs and VM state are in `image/out/vmtest`.
- The MOK is written straight into the firmware's variables, since MokManager wants someone at the keyboard.
