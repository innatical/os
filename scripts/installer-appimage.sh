#!/bin/sh
# Builds target/innos-installer-linux-<arch>.AppImage for this machine's architecture.
set -eu
cd "$(dirname "$0")/.."
arch=$(uname -m)
case "$arch" in
  x86_64) tool_sum=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 runtime_sum=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
  aarch64) tool_sum=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158 runtime_sum=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
  *) echo "no AppImage tools for $arch" >&2; exit 1 ;;
esac

tools=target/appimage
mkdir -p "$tools"
fetch() {
  if [ ! -f "$tools/$1" ] || ! echo "$3  $tools/$1" | sha256sum -c --quiet - 2>/dev/null; then
    curl -fsSL -o "$tools/$1" "$2"
    echo "$3  $tools/$1" | sha256sum -c --quiet -
  fi
  chmod +x "$tools/$1"
}
fetch appimagetool "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-$arch.AppImage" "$tool_sum"
fetch runtime "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch" "$runtime_sum"

cargo build --release --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-installer
dir="$tools/AppDir"
rm -rf "$dir"
mkdir -p "$dir/usr/bin" "$dir/usr/share/applications" "$dir/usr/share/icons/hicolor/512x512/apps"
cp "${CARGO_TARGET_DIR:-crates/innos-ui/target}/release/innos-installer" "$dir/usr/bin/"
cp crates/innos-installer/linux/innos-installer.desktop "$dir/"
cp crates/innos-installer/linux/innos-installer.desktop "$dir/usr/share/applications/"
cp crates/innos-installer/icons/icon.png "$dir/innos-installer.png"
cp crates/innos-installer/icons/icon.png "$dir/usr/share/icons/hicolor/512x512/apps/innos-installer.png"
ln -s innos-installer.png "$dir/.DirIcon"
ln -s usr/bin/innos-installer "$dir/AppRun"
APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$arch" "$tools/appimagetool" --no-appstream --runtime-file "$tools/runtime" \
  "$dir" "target/innos-installer-linux-$arch.AppImage"
echo "Built target/innos-installer-linux-$arch.AppImage"
