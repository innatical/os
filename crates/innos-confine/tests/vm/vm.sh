#!/bin/bash
# Attacks innos-confine in a VM and checks that apps work in it. Docker's own kernel has no AppArmor. usage: vm.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=${CONFINE_VM:-$here/../../../../target/confine-vm} port=${CONFINE_VM_PORT:-2297} image=innos-confine-vm
. "$here/../lib.sh"
disk "$here"
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo zigbuild -q --locked --manifest-path "$repo/Cargo.toml" -p innos-confine --target aarch64-unknown-linux-musl
boot
scp "${to[@]}" -P "$port" "$repo/target/aarch64-unknown-linux-musl/debug/innos-confine" "$here"/*.py "$here"/{nearby,attack,use,publishers,appimage,apprun}.sh root@127.0.0.1:/usr/local/bin/
in_vm 'chmod 755 /usr/local/bin/*; appimage.sh /usr/local/bin/apprun.sh /home/sam/test.AppImage; nearby.sh; attack.sh; use.sh && publishers.sh'
