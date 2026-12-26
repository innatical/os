# Disk encryption

The disk is always encrypted with LUKS2. What unlocks it depends on the computer.

| Computer | What unlocks the disk |
| --- | --- |
| TPM 2.0, with Secure Boot on | The computer does it by itself |
| No TPM, Secure Boot off, or a Mac | The sign-in password |

The first kind also needs an image signed with the PCR key, which every release is. Both kinds come with a recovery key, which is shown once during the install.

## With the TPM

The TPM should only give up the disk key to a system that hasn't been tampered with. That takes two things, which are a boot chain that can't be edited and a key sealed to exactly that chain.

### What starts

The firmware starts shim, shim starts systemd-boot, and systemd-boot starts a unified kernel image (UKI). The last two are signed with innatical's key. The installer asks shim to trust that key, and the person confirms it once on a blue MokManager screen the next time the computer starts.

The UKI has the kernel, the initramfs and a command line that's the same on every computer. Nothing about the boot is left outside the signature.

### What the key is sealed to

| PCR | Makes sure that |
| --- | --- |
| 7 | The right keys signed what started |
| 11 | This is one of our UKIs, and it's still in the initramfs |
| 12 and 13 | Nothing extra was loaded |

PCR 11 is checked through a policy signed in CI, so a new version unlocks the disk without sealing the key again. As soon as the disk is open, the initramfs extends PCR 11, and nothing that runs later can unseal the key. If it can't extend it, the start stops there.

### Sealing it from the stick

The stick doesn't start through the chain it's installing, so the installer has to predict what the TPM will measure on the real one.

- The firmware's part of PCR 7 is the same for both. Where shim logged the Debian key that verified the stick's GRUB, it will log innatical's MOK entry instead.
- PCR 12 and 13 only get the separator that systemd adds in the initramfs before the disk unlocks. PCR 7 ends with that separator too.
- If the stick's start loaded option ROMs that fast boot might skip, a second value for PCR 7 is added.

The key is sealed to those values and the signed policy, and there's never a weaker seal to fall back on. If the prediction is wrong, the TPM doesn't unlock the disk, and the first start asks for the recovery key.

Either way, the first start checks the firmware's event log. Once that passes, it replaces the install-time slots with one for the values it saw. Its journal says `the TPM unlocked the disk` or `the TPM didn't unlock the disk`.

### When the TPM won't unlock

This can happen after a firmware update. The initramfs asks for the recovery key, and it only seals the key again if the event log passes the same check. Typing the recovery key into a computer that was tampered with never gives the attacker a sealed key.

### Replacing a used recovery key

When the recovery key opens the disk, its `innos-recovery` token is marked `used`. Every start with a marked token writes `/run/innos/recovery-key-used`, and the desktop then offers a new key when an administrator signs in. Repairing from the stick marks it too.

The new key gets its own slot and a `pending` ID, and the old one keeps working until that ID is confirmed. If nobody confirms it, the next offer replaces it. `innos-recovery-key.service` does each step, as root.

## With a password

The installer asks for a password, typed on the keyboard layout chosen in the top right corner. At every start, the initramfs asks for it, unlocks the disk, and leaves it for innos to use once. The first start makes the first account with it. Later ones sign in whoever it belongs to, and if two people share a password, the sign-in screen asks which of them it is.

Each person has their own LUKS slot, marked with an `innos-password` token. `innos-disk-password.service` adds one when a person is added and removes it when they are. A disk has 32 slots, and the disk key and the recovery key take two of them. The recovery key works at the same prompt but doesn't sign anyone in. The screen only offers a separate field for it after five wrong passwords.

### The unlock screen

`innos-unlock` is a small program in the initramfs. No graphics driver or compositor is running that early, so it draws straight to `/dev/fb0`. It looks like the sign-in screen, works with a mouse, touchpad, touchscreen or only a keyboard, and passes what's typed to `innos-diskd`.

If it can't start or it crashes, `innos-diskd` uses the plain systemd prompt. Serial consoles always get a plain prompt.

You can see every state of it as pictures without starting a computer:

```sh
INNOS_PICTURES=/some/folder cargo test -p innos-unlock pictures -- --ignored
```

The keyboard layout is needed before the disk is open, so it's kept in the LUKS header. The image has a console keymap for each layout in `image/keyboards`. Choosing another one on the unlock screen only lasts for that start.

### What this doesn't do

A password protects the files on a computer that's lost or stolen. It can't tell you that someone changed the boot files, which is what the TPM and Secure Boot are for.

If Secure Boot is turned on later and the PC passes the event log check, its next start seals the disk to the TPM and stops asking for a password.

## The signing keys

CI needs `SECURE_BOOT_KEY` and `PCR_SIGNING_KEY`. Without them, the build isn't signed and only starts with Secure Boot off.

It builds in two steps to keep the keys away from as much as possible. The first is privileged and makes the image and initramfs, and only sees the Secure Boot key when it rebuilds the base for NVIDIA's modules. The second does the signing, without privileges or a network.

Never sign a local build with the real PCR key. `build.sh` refuses to sign a dev image with it.

### Local builds

`just desktop iso`, `iso-pc` and `update` sign with a dev key, made the first time you need it at `~/.config/innos/pcr-signing-dev.key`. That way dev installs on real hardware are encrypted too. A UKI signed with your dev key only unseals disks installed from your own builds.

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

`arm64` uses EDK2 built with Secure Boot and TPM support, and `arm64-debian` uses Debian's AAVMF. You need Docker, `brew install qemu swtpm`, and the desktop's binaries from `just desktop arm-bins` or `pc-bins`. `innos-diskd` and `innos-unlock` are rebuilt from your checkout.

Each run builds a dev ISO signed with throwaway keys, installs it with diskd, and checks that:

- the first start unlocks with the values predicted during the install,
- that start is counted as good, and the next one unlocks too,
- a boot credential next to the UKI makes it ask for the recovery key, without sealing to it,
- the next clean start unlocks again, and the used recovery key can be replaced,
- after the TPM is cleared, the recovery key seals the disk again and the next start unlocks.

`password` checks that passwords unlock the disk.

A full run takes a while, because EDK2 with Secure Boot stalls under HVF and everything has to be emulated. `--reuse-iso` skips building the ISO, and `--keep` leaves a failed VM running so you can ssh in. Keys, firmware, logs and VM state are in `image/out/vmtest`. The MOK is written straight into the firmware's variables, since MokManager wants someone at the keyboard.
