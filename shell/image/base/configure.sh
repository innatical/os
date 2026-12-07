#!/bin/sh
set -eu
arch=${1:-arm64}
case "$arch" in
    amd64)
        bootloaders="grub-efi,syslinux"
        secure_boot=enable
        areas="main contrib non-free non-free-firmware"
        console="console=tty0"
        bootstrap="--include=ca-certificates"
        ;;
    *)
        bootloaders="grub-efi"
        secure_boot=disable
        areas="main contrib non-free-firmware"
        console="console=tty0 console=ttyAMA0,115200"
        bootstrap=""
        ;;
esac
lb config \
    --distribution sid \
    --architecture "$arch" \
    --archive-areas "$areas" \
    --debootstrap-options "$bootstrap" \
    --binary-image iso-hybrid \
    --bootloaders "$bootloaders" \
    --uefi-secure-boot "$secure_boot" \
    --debian-installer none \
    --firmware-binary false \
    --firmware-chroot false \
    --linux-flavours "$arch" \
    --memtest none \
    --apt-recommends false \
    --security false \
    --updates false \
    --iso-volume INNOS_SHELL \
    --bootappend-live "boot=live quiet loglevel=3 $console"
cp -r /shell/image/base/config/. config/
printf 'grub-efi-%s-bin\ngrub-efi-%s-signed\n' "$arch" "$arch" > config/package-lists/installer.list.chroot
if [ "$arch" = amd64 ]; then
    cat > config/package-lists/hardware.list.chroot <<'LIST'
firmware-linux-free
firmware-misc-nonfree
firmware-nvidia-graphics
firmware-amd-graphics
firmware-intel-graphics
firmware-realtek
firmware-iwlwifi
intel-microcode
amd64-microcode
linux-headers-amd64
dkms
mokutil
nvidia-open
firmware-nvidia-gsp
libnvidia-egl-gbm1
libnvidia-egl-wayland1
LIST
    mkdir -p config/archives
    echo "deb https://developer.download.nvidia.com/compute/cuda/repos/debian13/x86_64/ /" > config/archives/nvidia.list.chroot
    cp /shell/image/base/nvidia/cuda-archive-keyring.gpg config/archives/nvidia.key.chroot
    cat > config/archives/nvidia.pref.chroot <<'PREF'
Package: *
Pin: origin developer.download.nvidia.com
Pin-Priority: 100

Package: *nvidia* libcuda* libnvcuvid* libnvoptix* libxnvctrl* xserver-xorg-video-nvidia firmware-nvidia-gsp
Pin: origin developer.download.nvidia.com
Pin-Priority: 1001
PREF
    install -D -m 0644 /shell/image/base/secure-boot.der config/includes.chroot/usr/share/innatical/secure-boot.der
    if [ -f /keys/secure-boot.key ]; then
        install -D -m 0600 /keys/secure-boot.key config/includes.chroot_before_packages/var/lib/dkms/mok.key
        install -D -m 0644 /shell/image/base/secure-boot.der config/includes.chroot_before_packages/var/lib/dkms/mok.pub
    else
        echo "warning: no Secure Boot signing key, NVIDIA's driver will need Secure Boot off" >&2
    fi
    cat > config/hooks/normal/9100-nvidia.hook.chroot <<'HOOK'
#!/bin/sh
set -e
grep -Rl nouveau /etc/modprobe.d /etc/nvidia /lib/modprobe.d /usr/lib/modprobe.d 2>/dev/null | xargs -r sed -i '/nouveau/d'
module=$(find /lib/modules -name 'nvidia.ko*' | head -n 1)
[ -n "$module" ]
if [ -f /var/lib/dkms/mok.pub ] && cmp -s /var/lib/dkms/mok.pub /usr/share/innatical/secure-boot.der; then
    modinfo -F signer "$module" | grep -q innatical
fi
rm -f /var/lib/dkms/mok.key
HOOK
fi
mkdir -p config/bootloaders
cp -r /usr/share/live/build/bootloaders/grub-pc config/bootloaders/
sed -i '/^insmod play$/d; /^play /d' config/bootloaders/grub-pc/config.cfg
echo 'set timeout=3' >> config/bootloaders/grub-pc/config.cfg
if [ "$arch" = amd64 ]; then
    open="modprobe.blacklist=nvidia,nvidia_drm,nvidia_modeset,nvidia_uvm,nvidia_current,nvidia_current_drm,nvidia_current_modeset,nvidia_current_uvm"
    nvidia="modprobe.blacklist=nouveau nvidia-drm.modeset=1 nvidia-drm.fbdev=1 nvidia-current-drm.modeset=1 nvidia-current-drm.fbdev=1"
    cat > /tmp/entries <<ENTRIES
menuentry "innatical OS" {
	linux @KERNEL_LIVE@ @APPEND_LIVE@ $open
	initrd @INITRD_LIVE@
}
menuentry "innatical OS (NVIDIA driver)" {
	linux @KERNEL_LIVE@ @APPEND_LIVE@ $nvidia
	initrd @INITRD_LIVE@
}
ENTRIES
    sed -i -e '/^@LINUX_LIVE@$/{r /tmp/entries' -e 'd}' config/bootloaders/grub-pc/grub.cfg
    cp -r /usr/share/live/build/bootloaders/isolinux /usr/share/live/build/bootloaders/syslinux_common config/bootloaders/
    cat > config/bootloaders/syslinux_common/live.cfg.in <<LIVE
label live-@FLAVOUR@
	menu label ^innatical OS
	menu default
	linux @LINUX@
	initrd @INITRD@
	append @APPEND_LIVE@ $open

label live-@FLAVOUR@-nvidia
	menu label innatical OS (^NVIDIA driver)
	linux @LINUX@
	initrd @INITRD@
	append @APPEND_LIVE@ $nvidia
LIVE
    find config/bootloaders -name '*.cfg' -exec sed -i 's/^timeout .*/timeout 30/' {} +
fi
