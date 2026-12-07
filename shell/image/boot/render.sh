#!/bin/bash
# GRUB can't load font files under Secure Boot, so every piece of menu text is a pre-rendered image.
set -euo pipefail

fonts=${1:?usage: render.sh <folder with Inter-Regular.otf and Inter-Medium.otf>}
logo_svg=${2:-$(dirname "$0")/../../../../frontend/public/innatical.svg}
cd "$(dirname "$0")"

ink="#1b2540"
accent="#1e6feb"
wall="#f4f8ff"
soft="#d9e6fc"
hint="#7d8bab"

sed "s/currentColor/$accent/g" "$logo_svg" > /tmp/innos-logo.svg
magick -background none -density 600 /tmp/innos-logo.svg -resize x112 PNG32:logo.png
magick -size 480x480 "xc:$wall" logo.png -gravity center -composite PNG24:splash.png
magick -size 640x480 "xc:$wall" \( logo.png -resize x72 \) -gravity north -geometry +0+64 -composite PNG24:isolinux.png

magick -size 20x20 xc:none -fill "$soft" -draw 'roundrectangle 0,0 19,19 10,10' /tmp/innos-pill.png
magick /tmp/innos-pill.png -crop 10x10+0+0 +repage PNG32:select_nw.png
magick /tmp/innos-pill.png -crop 10x10+10+0 +repage PNG32:select_ne.png
magick /tmp/innos-pill.png -crop 10x10+0+10 +repage PNG32:select_sw.png
magick /tmp/innos-pill.png -crop 10x10+10+10 +repage PNG32:select_se.png
magick -size 1x10 "xc:$soft" PNG32:select_n.png
magick -size 1x10 "xc:$soft" PNG32:select_s.png
magick -size 10x1 "xc:$soft" PNG32:select_w.png
magick -size 10x1 "xc:$soft" PNG32:select_e.png
magick -size 1x1 "xc:$soft" PNG32:select_c.png

mkdir -p icons
label() {
    magick -background none -fill "$ink" -font "$fonts/Inter-Medium.otf" -pointsize 22 "label:$2" \
        -gravity west -extent 440x32 PNG32:"icons/$1.png"
}
label innatical-auto "Install innatical OS"
label innatical-try "Try innatical OS"
label innatical-nvidia "Install with NVIDIA's driver"
label innatical-open "Install with open graphics drivers"
label innatical-firmware "Firmware settings"
label innatical-os "innatical OS"
label innatical-previous "innatical OS, previous version"
label innatical-windows "Windows"

magick -background none -fill "$hint" -font "$fonts/Inter-Regular.otf" -pointsize 16 \
    "label:Use the arrow keys to choose, then press Enter" -gravity center -extent 480x24 PNG32:hint.png
