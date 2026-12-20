#!/bin/sh
set -e
version=$(cat /usr/lib/innatical/version)
disk=/run/innatical/disk
mkdir -p /run/innatical
echo "$version" > /run/innatical/image
image="$disk/@system/$version"
# A mount under a shared parent can't be moved.
mount --make-rprivate /
mkdir -p "$disk"
mount --move /sysroot "$disk"
[ -f "$image/layers" ] || { echo "innatical: no image $version" >&2; exit 1; }
lower=""
n=0
for layer in $(cat "$image/layers"); do
    mkdir -p "/run/innatical/layers/$n"
    mount -t squashfs -o ro,loop "$image/$layer" "/run/innatical/layers/$n"
    lower="/run/innatical/layers/$n${lower:+:$lower}"
    n=$((n + 1))
done
mount -t overlay overlay -o "lowerdir=$lower,upperdir=$disk/@state/upper,workdir=$disk/@state/work" /sysroot
mount --bind /sysroot/usr /sysroot/usr
mount -o remount,bind,ro /sysroot/usr
mount --bind "$disk/@home" /sysroot/home
mkdir -p /sysroot/var/lib/containers
mount --bind "$disk/@containers" /sysroot/var/lib/containers
if [ -d "$disk/@flatpak" ]; then
    mkdir -p /sysroot/var/lib/flatpak
    mount --bind "$disk/@flatpak" /sysroot/var/lib/flatpak
fi
