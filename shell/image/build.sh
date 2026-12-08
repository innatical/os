#!/bin/sh
set -eu

arch=$(dpkg --print-architecture)
case "$arch" in
    arm64) base=/out/base bin=/shell/image/bin ;;
    *) base="/out/base-$arch" bin="/shell/image/bin/$arch" ;;
esac
hash=$(cd /shell/image/base && find . -type f | sort | xargs sha256sum | sha256sum | cut -d' ' -f1)

only=${1:-}

if [ "$only" = layer ]; then
    :
elif [ ! -f "$base/base.iso" ] || [ "$(cat "$base/hash" 2>/dev/null)" != "$hash" ]; then
    echo "building the base image"
    mkdir -p /build "$base"
    cd /build
    lb clean --purge >/dev/null 2>&1 || true
    rm -rf config
    sh /shell/image/base/configure.sh "$arch"
    lb build
    cp "live-image-$arch.hybrid.iso" "$base/base.iso"
    echo "$hash" > "$base/hash"
else
    echo "reusing the base image"
fi

layer=$(mktemp -d)
cp -a /shell/image/layer/. "$layer/"
install -D -m 0755 "$bin/innos-shell" "$layer/usr/local/bin/innos-shell"
install -D -m 0755 "$bin/innos-shell-view" "$layer/usr/local/bin/innos-shell-view"
install -D -m 0755 "$bin/innos-shell-ui" "$layer/usr/local/bin/innos-shell-ui"
install -D -m 0755 "$bin/innos-keyring" "$layer/usr/local/bin/innos-keyring"
install -D -m 0755 "$bin/innos-installer" "$layer/usr/local/bin/innos-installer"
install -D -m 0755 "$bin/xwayland-satellite" "$layer/usr/local/bin/xwayland-satellite"
install -D -m 0755 "$bin/innos" "$layer/usr/local/bin/innos"
ln -s innos "$layer/usr/local/bin/inn"
install -D -m 0644 /shell/image/bin/innos.service "$layer/etc/systemd/system/innos.service"
install -D -m 0644 /shell/dev/test.html "$layer/usr/share/innos-shell/test.html"
install -d "$layer/usr/lib/innatical" "$layer/usr/share/innatical"
date -u +%Y%m%d.%H%M%S > "$layer/usr/lib/innatical/version"
cp -a /shell/image/boot "$layer/usr/share/innatical/grub-theme"
rm -f "$layer/usr/share/innatical/grub-theme/render.sh"
for unit in innos innos-first-boot innos-gpu; do
    install -d "$layer/etc/systemd/system/multi-user.target.wants"
    ln -sf "/etc/systemd/system/$unit.service" "$layer/etc/systemd/system/multi-user.target.wants/$unit.service"
done
install -d "$layer/etc/systemd/system/sockets.target.wants"
ln -sf /etc/systemd/system/innos-installer.socket "$layer/etc/systemd/system/sockets.target.wants/innos-installer.socket"
install -d "$layer/etc/systemd/system/graphical.target.wants"
ln -sf /etc/systemd/system/innos-shell.service "$layer/etc/systemd/system/graphical.target.wants/innos-shell.service"
desktop="$layer/var/lib/innos/desktop"
install -d -m 0700 "$layer/var/lib/innos" "$desktop/files"
cp /shell/image/desktop/manifest.json /shell/image/desktop/manifest.sig "$desktop/"
(cd /shell/image/desktop && find . -type f ! -name 'manifest.*' ! -name '*.map' -exec cp --parents {} "$desktop/files/" \;)
iso="innos-shell-$arch.iso"
if [ -f /keys/authorized_keys ]; then
    cp -a /shell/image/dev-layer/. "$layer/"
    install -d -m 0700 "$layer/root" "$layer/root/.ssh"
    install -m 0600 /keys/authorized_keys "$layer/root/.ssh/authorized_keys"
    ln -sf /usr/lib/systemd/system/ssh.service "$layer/etc/systemd/system/multi-user.target.wants/ssh.service"
    iso="innos-shell-$arch-dev.iso"
fi

mksquashfs "$layer" /tmp/zz-innos.squashfs -all-root -noappend -comp zstd -quiet
if [ "$only" = layer ]; then
    mkdir -p "/out/layer-$arch"
    cp /tmp/zz-innos.squashfs "/out/layer-$arch/zz-innos.squashfs"
    echo "built /out/layer-$arch/zz-innos.squashfs, version $(cat "$layer/usr/lib/innatical/version")"
    exit 0
fi
module=""
if xorriso -osirrox on -indev "$base/base.iso" -extract /live/filesystem.module /tmp/filesystem.module >/dev/null 2>&1; then
    echo zz-innos.squashfs >> /tmp/filesystem.module
    module="-map /tmp/filesystem.module /live/filesystem.module"
fi
boot=$(mktemp -d)
xorriso -osirrox on -indev "$base/base.iso" -extract /boot/grub/grub.cfg "$boot/base-grub.cfg" >/dev/null 2>&1
kernel=$(awk '$1 == "linux" { print $2; exit }' "$boot/base-grub.cfg")
initrd=$(awk '$1 == "initrd" { print $2; exit }' "$boot/base-grub.cfg")
args=$(awk '$1 == "linux" { $1 = ""; $2 = ""; print; exit }' "$boot/base-grub.cfg" |
    tr ' ' '\n' | grep -v -E '^(modprobe\.blacklist|module_blacklist|nvidia[^=]*)=|^$' | tr '\n' ' ')
args="$args systemd.show_status=false rd.udev.log_level=3 udev.log_level=3 vt.global_cursor_default=0"
[ "$arch" = amd64 ] && args="$args modprobe.blacklist=nouveau,nvidia,nvidia_drm,nvidia_modeset,nvidia_uvm"

entries() {
    entry "Install innatical OS" auto auto
    entry "Try innatical OS" try auto innos.live
    if [ "$arch" = amd64 ]; then
        entry "Install with NVIDIA's driver" nvidia nvidia
        entry "Install with open graphics drivers" open open
    fi
}

theme=/boot/grub/themes/innatical
entry() { printf 'menuentry "%s" --class innatical-%s {\n\tlinux %s %s innos.gpu=%s %s\n\tinitrd %s\n}\n' "$1" "$2" "$kernel" "$args" "$3" "${4:-}" "$initrd"; }
{
    cat <<GRUB
if [ "\${grub_platform}" = "efi" ]; then
	insmod efi_gop
else
	insmod all_video
fi
insmod gfxterm
insmod png
set gfxmode=1920x1080,auto
set gfxpayload=keep
terminal_output gfxterm
background_color "#f4f8ff"
background_image -m center $theme/splash.png
set theme=$theme/theme.txt
set default=0
set timeout_style=hidden
set timeout=2
insmod keystatus
if keystatus --shift; then
	set timeout_style=menu
	set timeout=-1
fi
GRUB
    entries
    printf 'if [ "${grub_platform}" = "efi" ]; then\n\tmenuentry "Firmware settings" --class innatical-firmware {\n\t\tfwsetup\n\t}\nfi\n'
} > "$boot/grub.cfg"
menus="-map $boot/grub.cfg /boot/grub/grub.cfg -map /shell/image/boot $theme"

if xorriso -osirrox on -indev "$base/base.iso" -extract /isolinux/live.cfg "$boot/base-live.cfg" >/dev/null 2>&1; then
    kernel=$(awk '$1 == "linux" { print $2; exit }' "$boot/base-live.cfg")
    initrd=$(awk '$1 == "initrd" { print $2; exit }' "$boot/base-live.cfg")
    plain=$(echo "$args" | sed 's/findiso=[^ ]*//')
    entry() { printf 'label %s\n\tmenu label %s\n\tlinux %s\n\tinitrd %s\n\tappend %s innos.gpu=%s %s\n' "$2" "$1" "$kernel" "$initrd" "$plain" "$3" "${4:-}"; }
    {
        cat <<'ISOLINUX'
default vesamenu.c32
prompt 0
timeout 20
menu hidden
menu background innatical.png
menu width 60
menu margin 12
menu rows 4
menu vshift 9
menu color screen 37;40 #00000000 #00000000 none
menu color border * #00000000 #00000000 none
menu color title * #ff1b2540 #00000000 none
menu color unsel * #ff1b2540 #00000000 none
menu color sel * #ffffffff #ff1e6feb none
menu color hotkey * #ff1b2540 #00000000 none
menu color hotsel * #ffffffff #ff1e6feb none
menu color timeout_msg * #ff5b6b8c #00000000 none
menu color timeout * #ff5b6b8c #00000000 none
menu color tabmsg * #ff8a97b3 #00000000 none
menu tabmsg Use the arrow keys to choose, then press Enter
ISOLINUX
        entries
    } > "$boot/isolinux.cfg"
    menus="$menus -map $boot/isolinux.cfg /isolinux/isolinux.cfg -map /shell/image/boot/isolinux.png /isolinux/innatical.png"
fi
rm -f "/out/.$iso.tmp"
xorriso -report_about WARNING -indev "$base/base.iso" -outdev "/out/.$iso.tmp" \
    -map /tmp/zz-innos.squashfs /live/zz-innos.squashfs $module $menus \
    -boot_image any replay
mv "/out/.$iso.tmp" "/out/$iso"
echo "built /out/$iso"
