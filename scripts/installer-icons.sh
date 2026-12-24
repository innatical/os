#!/bin/sh
# Exports the Windows and Linux icons from AppIcon.icon, and the DMG background from ../assets/os/dmg if it's there.
# Needs Xcode's Icon Composer and Google Chrome, so run it on a Mac.
set -eu
cd "$(dirname "$0")/../crates/innos-installer/icons"
ictool="$(xcode-select -p)/../Applications/Icon Composer.app/Contents/Executables/ictool"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

render() {
  "$ictool" AppIcon.icon --export-image --output-file "$2" --platform macOS --rendition Default --width "$1" --height "$1" --scale 1 >/dev/null
}
for size in 16 24 32 48 64 128 256; do
  render $size "$work/$size.png"
done
magick "$work"/16.png "$work"/24.png "$work"/32.png "$work"/48.png "$work"/64.png "$work"/128.png "$work"/256.png icon.ico
render 512 icon.png

chrome="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
assets="${INNOS_ASSETS:-../../../../assets/os}/dmg"
[ -d "$assets" ] || { echo "no $assets, so the DMG background stays as it is" >&2; exit 0; }
page="file://$(cd "$assets" && pwd)/background.html"
"$chrome" --headless=new --hide-scrollbars --allow-file-access-from-files --force-device-scale-factor=1 \
  --window-size=640,400 --virtual-time-budget=3000 --screenshot="$PWD/../macos/dmg-background.png" "$page" 2>/dev/null
"$chrome" --headless=new --hide-scrollbars --allow-file-access-from-files --force-device-scale-factor=2 \
  --window-size=640,400 --virtual-time-budget=3000 --screenshot="$PWD/../macos/dmg-background@2x.png" "$page" 2>/dev/null
