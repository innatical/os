# Boots the real desktop in a VM with sam signed in. Source it. `before` can hold commands to run first, as root. Needs the debug builds from Docker.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
work=$here/../../../../target/desktop-vm port=${PORT:-2298} image=innos-desktop-vm
. "$here/../lib.sh"
disk "$here"
stage=$work/stage-$port
rm -rf "$stage"; mkdir -p "$stage/bin" "$stage"/layer/{etc/systemd/system,etc/systemd/user,etc/pam.d,etc/innos,usr/local/bin,usr/share}
cd "$repo"
docker run --rm -v "$stage/bin":/out -v innos-desktop-target:/t -v innos-native-target:/n --entrypoint sh innos-desktop-dev -c \
    'for f in /t/debug/innos /t/debug/innos-desktop /t/debug/innos-portal /t/debug/innos-companion /n/debug/innos-desktop-ui; do strip -o /out/$(basename $f) $f; done'
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo zigbuild -q --locked -p innos-confine --target aarch64-unknown-linux-musl
cp target/aarch64-unknown-linux-musl/debug/innos-confine "$stage/bin/"
cp image/layer/etc/systemd/system/innos-desktop*.service image/bin/innos.service "$stage/layer/etc/systemd/system/"
cp image/layer/usr/local/bin/{innos-desktop-session,innos-brew-owner} "$stage/layer/usr/local/bin/"
cp -r image/layer/etc/systemd/user/* "$stage/layer/etc/systemd/user/"
cp -r image/layer/usr/share/{xdg-desktop-portal,polkit-1} "$stage/layer/usr/share/"
cp image/base/config/includes.chroot/etc/pam.d/innos-desktop "$stage/layer/etc/pam.d/"; cp image/layer/etc/innos/config.json "$stage/layer/etc/innos/"
# A socket's path can't be long, so it isn't kept with the rest.
qmp=/tmp/innos-vm-$$.qmp
boot -device virtio-gpu-pci,xres=1280,yres=800 -device virtio-tablet-pci -device virtio-keyboard-pci -qmp "unix:$qmp,server=on,wait=off"
in_vm mkdir /root/innos
scp -r "${to[@]}" -P "$port" "$stage/bin" "$stage/layer" "$here"/*.py "$here/install.sh" "$here/../vm/appimage.sh" root@127.0.0.1:/root/innos/
in_vm 'cd /root/innos; sh appimage.sh app.py /home/sam/Downloads/Acme.AppImage'
if [ -n "${before:-}" ]; then in_vm 'bash -se' <<<"$before"; fi
in_vm 'cd /root/innos; sh install.sh'

fails=0
is() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1"; echo "  wanted: $3"; echo "  got:    $2"; fails=$((fails + 1)); fi; }
screen() { python3 "$here/screen.py" "$qmp" "$@"; }
answers() { in_vm 'python3 /root/innos/answers.py'; }
windows() { in_vm 'journalctl -b --no-pager -o cat | grep -ac "asking for permission"' || true; }
running() { in_vm 'pgrep -fc "[/]AppRun"' || true; }
for _ in $(seq 40); do in_vm 'journalctl -b --no-pager -o cat | grep -aq "mapped layer dock"' && break; sleep 0.5; done
finish() {
    echo "$fails failed"
    if [ "${1:-}" = keep ]; then echo "QMP: $qmp"; wait; fi
    exit "$fails"
}
