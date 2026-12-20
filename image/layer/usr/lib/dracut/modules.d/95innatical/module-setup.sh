#!/bin/bash

check() {
    return 255
}

depends() {
    echo systemd systemd-ask-password systemd-pcrphase dm crypt tpm2-tss btrfs
}

installkernel() {
    hostonly="" instmods overlay squashfs loop btrfs dm_mod dm_crypt tpm_crb tpm_tis tpm_tis_spi tpm_ftpm_tee
}

install() {
    inst_multiple mount umount mkdir cat sed blkid blockdev dmsetup cryptsetup systemd-ask-password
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
            dfatal "innatical: $tool is missing"
            return 1
        fi
    done
    inst_simple /usr/local/bin/innos-diskd /usr/bin/innos-diskd
    inst_simple /usr/share/innatical/secure-boot.der
    inst_simple /usr/lib/innatical/version
    inst_simple /usr/lib/innatical/cmdline
    inst_simple "$moddir/innatical-root.sh" /usr/bin/innatical-root
    for unit in innos-unlock innatical-root; do
        inst_simple "$moddir/$unit.service" "$systemdsystemunitdir/$unit.service"
    done
    mkdir -p "$initdir$systemdsystemunitdir/initrd-root-device.target.wants" "$initdir$systemdsystemunitdir/initrd-root-fs.target.wants"
    ln_r "$systemdsystemunitdir/innos-unlock.service" "$systemdsystemunitdir/initrd-root-device.target.wants/innos-unlock.service"
    ln_r "$systemdsystemunitdir/innatical-root.service" "$systemdsystemunitdir/initrd-root-fs.target.wants/innatical-root.service"
}
