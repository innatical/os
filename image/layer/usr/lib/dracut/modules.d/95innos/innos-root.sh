#!/bin/sh
set -e
version=$(cat /usr/lib/innos/version)
disk=/run/innos/disk
mkdir -p /run/innos
echo "$version" > /run/innos/image
image="$disk/@system/$version"
# A mount under a shared parent can't be moved.
mount --make-rprivate /
mkdir -p "$disk"
mount --move /sysroot "$disk"
[ -f "$image/layers" ] || { echo "innos: no image $version" >&2; exit 1; }
innos-diskd merge-state "$disk" "$version" || true
lower=""
n=0
for layer in $(cat "$image/layers"); do
    mkdir -p "/run/innos/layers/$n"
    mount -t squashfs -o ro,loop "$image/$layer" "/run/innos/layers/$n"
    lower="/run/innos/layers/$n${lower:+:$lower}"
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
