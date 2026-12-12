#!/bin/bash
set -euo pipefail

iso=${1:?usage: usb.sh <iso> [--force]}
force=${2:-}
limit=$((256 * 1000 * 1000 * 1000))

[ -f "$iso" ] || { echo "no such image: $iso" >&2; exit 1; }

info() { diskutil info -plist "$1" | plutil -extract "$2" raw -o - - 2>/dev/null || true; }

disks=()
for disk in $(diskutil list external physical | awk '/^\/dev\/disk[0-9]+/ {print $1}'); do
    [ "$(info "$disk" Internal)" = "false" ] || continue
    [ "$(info "$disk" RemovableMediaOrExternalDevice)" = "true" ] || continue
    disks+=("$disk")
done

if [ ${#disks[@]} -eq 0 ]; then
    echo "No USB drives found. Plug one in and try again." >&2
    exit 1
fi

echo "USB drives:"
for disk in "${disks[@]}"; do
    size=$(info "$disk" TotalSize)
    printf "  %-12s %-32s %6s GB\n" "${disk#/dev/}" "$(info "$disk" MediaName)" "$((size / 1000000000))"
done
echo
read -r -p "Type the disk to erase and write $(basename "$iso") to (e.g. ${disks[0]#/dev/}): " choice
target="/dev/${choice#/dev/}"

match=""
for disk in "${disks[@]}"; do
    [ "$disk" = "$target" ] && match=$disk
done
[ -n "$match" ] || { echo "$choice isn't one of the USB drives above, stopping." >&2; exit 1; }

size=$(info "$target" TotalSize)
if [ "$size" -gt "$limit" ] && [ "$force" != "--force" ]; then
    echo "${target#/dev/} is $((size / 1000000000)) GB, which looks more like a backup drive than a USB stick." >&2
    echo "Run again with --force if you're sure." >&2
    exit 1
fi

echo "Everything on ${target#/dev/} ($(info "$target" MediaName)) will be erased."
gone() {
    if ! diskutil info "$target" >/dev/null 2>&1; then
        echo "${target#/dev/} disconnected partway through. Plug it straight into the Mac, not through a hub, and try again. If it keeps happening, try another stick." >&2
        exit 1
    fi
}
diskutil unmountDisk "$target" >/dev/null
sudo dd if="$iso" of="${target/disk/rdisk}" bs=4m status=progress || { gone; echo "Writing to ${target#/dev/} failed." >&2; exit 1; }
sync
echo "Checking what was written..."
sudo cmp -n "$(stat -f %z "$iso")" "$iso" "${target/disk/rdisk}" || { gone; echo "${target#/dev/} doesn't match the image. Try again, or use another stick." >&2; exit 1; }
diskutil eject "$target" >/dev/null
echo "Done. You can unplug ${target#/dev/}."
