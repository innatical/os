#!/bin/bash

check() {
    return 255
}

depends() {
    echo systemd systemd-ask-password systemd-pcrextend dm crypt tpm2-tss btrfs
}

installkernel() {
    hostonly="" instmods overlay squashfs loop btrfs dm_mod dm_crypt tpm_crb tpm_tis tpm_tis_spi tpm_ftpm_tee virtio_gpu evdev
}

install() {
    inst_multiple mount umount mkdir cat sed blkid blockdev dmsetup cryptsetup systemd-ask-password loadkeys kbd_mode
    inst_multiple /usr/share/innos/keymaps/*.map
    local tool found dir
    for tool in systemd-cryptsetup systemd-cryptenroll systemd-pcrextend; do
        found=
        for dir in /usr/bin /usr/lib/systemd; do
            if [ -x "$dir/$tool" ]; then
                inst_simple "$dir/$tool"
                found=1
                break
            fi
        done
        if [ -z "$found" ]; then
            dfatal "innos: $tool is missing"
            return 1
        fi
    done
    inst_simple /usr/local/bin/innos-diskd /usr/bin/innos-diskd
    inst_binary /usr/local/bin/innos-unlock /usr/bin/innos-unlock
    inst_simple /usr/share/innos/secure-boot.der
    inst_simple /usr/lib/innos/version
    inst_simple /usr/lib/innos/cmdline
    inst_simple "$moddir/innos-root.sh" /usr/bin/innos-root
    for unit in innos-unlock innos-root; do
        inst_simple "$moddir/$unit.service" "$systemdsystemunitdir/$unit.service"
    done
    mkdir -p "$initdir$systemdsystemunitdir/initrd-root-device.target.wants" "$initdir$systemdsystemunitdir/initrd-root-fs.target.wants"
    ln_r "$systemdsystemunitdir/innos-unlock.service" "$systemdsystemunitdir/initrd-root-device.target.wants/innos-unlock.service"
    ln_r "$systemdsystemunitdir/innos-root.service" "$systemdsystemunitdir/initrd-root-fs.target.wants/innos-root.service"
}
