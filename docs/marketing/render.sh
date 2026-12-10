#!/bin/sh
set -eu
cd "$(dirname "$0")"
chrome="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
for page in ${@:-*.html}; do
  name="${page%.html}"
  size=$(sed -n 's/.*--w: \([0-9]*\)px; --h: \([0-9]*\)px.*/\1,\2/p' "$page" | head -1)
  "$chrome" --headless=new --hide-scrollbars --allow-file-access-from-files \
    --force-device-scale-factor=2 --window-size="$size" --virtual-time-budget=3000 \
    --screenshot="$PWD/../images/$name.png" "file://$PWD/$page" 2>/dev/null
done
