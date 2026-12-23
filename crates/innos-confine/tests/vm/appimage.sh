#!/bin/sh
# Makes an AppImage around the standard AppImage runtime. usage: appimage.sh <AppRun> <AppImage>
set -e
run=$(realpath "$1"); cd /root
curl -fsSL -o runtime https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-aarch64
echo "00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444  runtime" | sha256sum -c --quiet
rm -rf AppDir; mkdir AppDir; install -m 755 "$run" AppDir/AppRun
rm -f app.sqfs
mksquashfs AppDir app.sqfs -quiet -comp zstd -root-owned >/dev/null
cat runtime app.sqfs > "$2"
chmod 755 "$2"
