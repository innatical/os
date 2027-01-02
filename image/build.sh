#!/bin/sh
set -eu

arch=$(dpkg --print-architecture)
variant=${INNOS_VARIANT:-}
name="$arch${variant:+-$variant}"
case "$name" in
    arm64) base=/out/base bin=/os/image/bin ;;
    arm64-mac) base=/out/base-arm64-mac bin=/os/image/bin ;;
    amd64) base=/out/base-amd64 bin=/os/image/bin/amd64 ;;
    *) echo "there's no $name image" >&2; exit 2 ;;
esac
hash=$(cd /os/image/base && find . -type f | sort | xargs sha256sum | sha256sum | cut -d' ' -f1)
stage="/out/stage-$name"
layer="$stage/layer"

mode=${1:-all}
only=${2:-}
if [ "$mode" = layer ]; then
    mode=all only=layer
fi

build_base() {
taken=$(cut -c1-8 /os/image/base/snapshot)
if [ $(($(date +%s) - $(date -d "$taken" +%s))) -gt $((45 * 86400)) ]; then
    echo "::warning::the image's packages are from $taken, so it's missing newer security fixes; run just desktop packages" >&2
fi
dpkg-query -W | python3 -I /os/image/blocked.py /os/packaging/packages.json
if [ "$only" = layer ]; then
    :
elif [ ! -f "$base/base.iso" ] || [ "$(cat "$base/hash" 2>/dev/null)" != "$hash" ]; then
    echo "building the base image"
    mkdir -p /build "$base"
    cd /build
    lb clean --purge >/dev/null 2>&1 || true
    rm -rf config
    sh /os/image/base/configure.sh "$arch" "$variant"
    lb build
    cp "live-image-$arch.hybrid.iso" "$base/base.iso"
    echo "$hash" > "$base/hash"
else
    echo "reusing the base image"
fi
[ -f "$base/base.iso" ] || { echo "there's no $base/base.iso yet, so build the whole image first" >&2; exit 1; }
rm -f "$base/packages"
xorriso -osirrox on -indev "$base/base.iso" -extract /live/filesystem.packages "$base/packages" >/dev/null 2>&1
python3 -I /os/image/blocked.py /os/packaging/packages.json < "$base/packages"
}

prepare() {
build_base
rm -rf "$stage"
mkdir -p "$layer"
cp -a /os/image/layer/. "$layer/"
install -d "$layer/etc"
ln -sfn ../run/systemd/resolve/stub-resolv.conf "$layer/etc/resolv.conf"
install -D -m 0755 "$bin/innos-desktop" "$layer/usr/local/bin/innos-desktop"
install -D -m 0755 "$bin/innos-desktop-ui" "$layer/usr/local/bin/innos-desktop-ui"
install -D -m 0755 "$bin/innos-keyring" "$layer/usr/local/bin/innos-keyring"
install -D -m 0755 "$bin/innos-portal" "$layer/usr/local/bin/innos-portal"
install -D -m 0755 "$bin/innos-companion" "$layer/usr/local/bin/innos-companion"
install -D -m 0755 "$bin/innos-diskd" "$layer/usr/local/bin/innos-diskd"
install -D -m 0755 "$bin/innos-unlock" "$layer/usr/local/bin/innos-unlock"
install -D -m 0755 "$bin/innos-confine" "$layer/usr/local/bin/innos-confine"
install -D -m 0755 "$bin/xwayland-satellite" "$layer/usr/local/bin/xwayland-satellite"
install -D -m 0755 "$bin/innos" "$layer/usr/local/bin/innos"
install -D -m 0755 "$bin/inn" "$layer/usr/local/bin/inn"
install -D -m 0644 /os/image/bin/innos.service "$layer/etc/systemd/system/innos.service"
install -d "$layer/usr/lib/innos" "$layer/usr/share/innos"
date -u +%Y%m%d.%H%M%S > "$layer/usr/lib/innos/version"
echo "$name" > "$layer/usr/lib/innos/image"
install -m 0644 /os/image/base/secure-boot.der "$layer/usr/share/innos/secure-boot.der"
install -d "$layer/usr/share/innos/keymaps"
while read -r layout _; do
    ckbcomp -layout "$layout" > "$layer/usr/share/innos/keymaps/$layout.map"
    [ -s "$layer/usr/share/innos/keymaps/$layout.map" ] || { echo "there's no console keymap for $layout" >&2; exit 1; }
done < /os/image/keyboards
for unit in innos innos-gpu innos-reclaim; do
    install -d "$layer/etc/systemd/system/multi-user.target.wants"
    ln -sf "/etc/systemd/system/$unit.service" "$layer/etc/systemd/system/multi-user.target.wants/$unit.service"
done
install -d "$layer/etc/systemd/system/sockets.target.wants"
ln -sf /etc/systemd/system/innos-diskd.socket "$layer/etc/systemd/system/sockets.target.wants/innos-diskd.socket"
install -d "$layer/etc/systemd/system/graphical.target.wants"
ln -sf /etc/systemd/system/innos-desktop.service "$layer/etc/systemd/system/graphical.target.wants/innos-desktop.service"
ln -sf /etc/systemd/system/innos-bless.service "$layer/etc/systemd/system/graphical.target.wants/innos-bless.service"
install -d -m 0700 "$layer/var/lib/innos"
iso="innos-desktop-$name.iso"
if [ -f /keys/authorized_keys ]; then
    cp -a /os/image/dev-layer/. "$layer/"
    install -d -m 0700 "$layer/root" "$layer/root/.ssh"
    install -m 0600 /keys/authorized_keys "$layer/root/.ssh/authorized_keys"
    ln -sf /usr/lib/systemd/system/ssh.service "$layer/etc/systemd/system/multi-user.target.wants/ssh.service"
    iso="innos-desktop-$name-dev.iso"
fi
echo "$iso" > "$stage/iso"

# Any console= stops systemd-stub appending its own, which would make /proc/cmdline differ from this.
cmdline="root=/dev/mapper/innos-root rootfstype=btrfs rootflags=compress=zstd rw innos.installed rd.luks=0 rd.shell=0 rd.emergency=reboot console=tty0"
# Otherwise dracut restarts the computer after three minutes at the unlock screen.
cmdline="$cmdline rd.retry=86400"
cmdline="$cmdline quiet loglevel=3 systemd.show_status=false rd.udev.log_level=3 udev.log_level=3 vt.global_cursor_default=0"
[ "$arch" = amd64 ] && cmdline="$cmdline modprobe.blacklist=nouveau,nvidia,nvidia_drm,nvidia_modeset,nvidia_uvm"
printf '%s\n' "$cmdline" > "$layer/usr/lib/innos/cmdline"

case "$arch" in arm64) efi=aa64 ;; *) efi=x64 ;; esac
root=$(mktemp -d)
live=$(mktemp -d)
xorriso -osirrox on -indev "$base/base.iso" -extract /live "$live" >/dev/null 2>&1
chmod -R u+w "$live"
for fs in $(cat "$live/filesystem.module" 2>/dev/null || (cd "$live" && ls *.squashfs)); do
    unsquashfs -f -q -d "$root" "$live/$fs" >/dev/null
done
cp -a "$layer/." "$root/"
kver=$(ls "$root/lib/modules" | sort -V | tail -n 1)
for dir in proc sys dev; do mount --bind "/$dir" "$root/$dir"; done
chroot "$root" dracut --force --no-hostonly --kver "$kver" /tmp/initrd.img
contents=$(chroot "$root" lsinitrd /tmp/initrd.img)
for dir in dev sys proc; do umount "$root/$dir"; done
for need in systemd-pcrosseparator.service systemd-pcrextend systemd-cryptenroll systemd-cryptsetup innos-diskd bin/innos-unlock evdev.ko usr/lib/innos/cmdline loadkeys kbd_mode innos/keymaps/fr.map; do
    echo "$contents" | grep -q "$need" || { echo "the initrd is missing $need" >&2; exit 1; }
done
mv "$root/tmp/initrd.img" "$stage/initrd.img"
cp "$root/boot/vmlinuz-$kver" "$stage/vmlinuz"
if [ "$variant" = mac ]; then
    install -d "$layer/usr/lib/innos/boot" "$layer/usr/lib/firmware/vendor"
    cat "$root/usr/lib/modules/$kver"/dtb/apple/t6*.dtb "$root/usr/lib/modules/$kver"/dtb/apple/t81*.dtb > "$layer/usr/lib/innos/boot/devicetrees.bin"
    for need in load-asahi-firmware install-asahi-firmware nvme-apple apple-dart vfat bin/cp bin/cpio; do
        echo "$contents" | grep -q "$need" || { echo "the initrd is missing $need" >&2; exit 1; }
    done
fi
cp "$root/usr/lib/systemd/boot/efi/linux$efi.efi.stub" "$stage/stub.efi"
cp "$root/usr/lib/systemd/boot/efi/systemd-boot$efi.efi" "$stage/systemd-boot.efi"
echo "$kver" > "$stage/kver"
printf '%s\n' "$cmdline" > "$stage/cmdline"
rm -rf "$root" "$live"
}

sign() {
version=$(cat "$layer/usr/lib/innos/version")
printf 'NAME="innaticalOS"\nID=innos\nPRETTY_NAME="innaticalOS"\nVERSION_ID=%s\nIMAGE_VERSION=%s\n' "$version" "$version" > "$stage/os-release"
sign=""
if [ -f /keys/secure-boot.key ]; then
    openssl x509 -inform der -in /os/image/base/secure-boot.der -out "$stage/secure-boot.pem"
    sign="--secureboot-private-key=/keys/secure-boot.key --secureboot-certificate=$stage/secure-boot.pem --signtool=sbsign"
else
    echo "warning: no Secure Boot key, the boot loader and UKI are unsigned and only start with Secure Boot off" >&2
fi
pcr=""
key=""
if [ -f /keys/pcr-signing.key ]; then
    if [ -d "$layer/root/.ssh" ]; then
        echo "refusing to sign a dev image with the release PCR key; it would unlock every encrypted install" >&2
        exit 1
    fi
    key=/keys/pcr-signing.key
elif [ -f /keys/pcr-signing-dev.key ]; then
    key=/keys/pcr-signing-dev.key
fi
if [ -n "$key" ]; then
    openssl pkey -in "$key" -pubout -out "$stage/pcr-signing.pem"
    install -m 0644 "$stage/pcr-signing.pem" "$layer/usr/share/innos/pcr-signing.pem"
    pcr="--pcrpkey=$stage/pcr-signing.pem --pcr-banks=sha256"
    pcr="$pcr --pcr-private-key=$key --pcr-public-key=$stage/pcr-signing.pem --phases=enter-initrd"
    if [ -f /keys/pcr-signing-previous.key ]; then
        openssl pkey -in /keys/pcr-signing-previous.key -pubout -out "$stage/pcr-signing-previous.pem"
        pcr="$pcr --pcr-private-key=/keys/pcr-signing-previous.key --pcr-public-key=$stage/pcr-signing-previous.pem --phases=enter-initrd"
    fi
else
    echo "warning: no PCR signing key, installs from this image ask for a password to unlock the disk" >&2
fi
mkdir -p "$layer/usr/lib/innos/boot"
# shellcheck disable=SC2086
ukify build --linux="$stage/vmlinuz" --initrd="$stage/initrd.img" --uname="$(cat "$stage/kver")" \
    --cmdline="$(cat "$stage/cmdline")" --os-release=@"$stage/os-release" \
    --stub="$stage/stub.efi" $sign $pcr \
    --output="$layer/usr/lib/innos/boot/innos.efi"
if [ -n "$sign" ]; then
    sbsign --key /keys/secure-boot.key --cert "$stage/secure-boot.pem" --output "$layer/usr/lib/innos/boot/systemd-boot.efi" "$stage/systemd-boot.efi"
else
    cp "$stage/systemd-boot.efi" "$layer/usr/lib/innos/boot/systemd-boot.efi"
fi
}

finish() {
[ -d "$layer" ] || { echo "run the prepare step first" >&2; exit 1; }
sign
iso=$(cat "$stage/iso")
mksquashfs "$layer" /tmp/zz-innos.squashfs -all-root -noappend -comp zstd -quiet
if [ "$only" = layer ]; then
    mkdir -p "/out/layer-$name"
    cp /tmp/zz-innos.squashfs "/out/layer-$name/zz-innos.squashfs"
    echo "built /out/layer-$name/zz-innos.squashfs, version $(cat "$layer/usr/lib/innos/version")"
    rm -rf "$stage"
    return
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
    entry "Install innaticalOS" auto auto
    entry "Try innaticalOS" try auto innos.live
    if [ "$arch" = amd64 ]; then
        entry "Install with NVIDIA's driver" nvidia nvidia
        entry "Install with open graphics drivers" open open
    fi
}

theme=/boot/grub/themes/innos
entry() { printf 'menuentry "%s" --class innos-%s {\n\tlinux %s %s innos.gpu=%s %s\n\tinitrd %s\n}\n' "$1" "$2" "$kernel" "$args" "$3" "${4:-}" "$initrd"; }
{
    echo '# innos-installer 1'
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
    printf 'if [ "${grub_platform}" = "efi" ]; then\n\tmenuentry "Firmware settings" --class innos-firmware {\n\t\tfwsetup\n\t}\nfi\n'
} > "$boot/grub.cfg"
menus="-map $boot/grub.cfg /boot/grub/grub.cfg -map /os/image/boot $theme"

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
menu background innos.png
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
    menus="$menus -map $boot/isolinux.cfg /isolinux/isolinux.cfg -map /os/image/boot/isolinux.png /isolinux/innos.png"
fi
rm -f "/out/.$iso.tmp"
xorriso -report_about WARNING -indev "$base/base.iso" -outdev "/out/.$iso.tmp" \
    -map /tmp/zz-innos.squashfs /live/zz-innos.squashfs $module $menus \
    -boot_image any replay
mv "/out/.$iso.tmp" "/out/$iso"
rm -rf "$stage"
echo "built /out/$iso"
}

case "$mode" in
    base) build_base ;;
    prepare) prepare ;;
    finish) finish ;;
    all)
        prepare
        finish
        ;;
    *) echo "usage: build-image [base|prepare|finish|layer] [layer]" >&2; exit 2 ;;
esac
