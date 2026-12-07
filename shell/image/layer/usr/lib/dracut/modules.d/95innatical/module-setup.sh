#!/bin/bash

check() {
    return 255
}

depends() {
    echo systemd btrfs
}

installkernel() {
    hostonly="" instmods overlay squashfs loop btrfs
}

install() {
    inst_multiple mount umount mkdir cat sed
    inst_simple "$moddir/innatical-root.sh" /usr/bin/innatical-root
    inst_simple "$moddir/innatical-root.service" "$systemdsystemunitdir/innatical-root.service"
    mkdir -p "$initdir$systemdsystemunitdir/initrd-root-fs.target.wants"
    ln_r "$systemdsystemunitdir/innatical-root.service" "$systemdsystemunitdir/initrd-root-fs.target.wants/innatical-root.service"
}
