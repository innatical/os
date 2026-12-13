#!/bin/sh
# Builds target/innatical OS Installer.app, with the Liquid Glass icon compiled from AppIcon.icon.
# Pass --universal for Intel and Apple silicon in one app. Set INNOS_SIGN_IDENTITY to sign it with a
# Developer ID, such as "Developer ID Application: Innatical LLC (BB35NX5M25)".
set -eu
cd "$(dirname "$0")/.."
build() {
  cargo build --release --locked --manifest-path crates/innos-ui/Cargo.toml -p innos-installer "$@"
}
version=${INNOS_INSTALLER_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' crates/innos-installer/Cargo.toml | head -n 1)}
version=${version#v}
app="target/innatical OS Installer.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
if [ "${1:-}" = --universal ]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  build --target aarch64-apple-darwin
  build --target x86_64-apple-darwin
  lipo -create -output "$app/Contents/MacOS/innos-installer" \
    crates/innos-ui/target/aarch64-apple-darwin/release/innos-installer crates/innos-ui/target/x86_64-apple-darwin/release/innos-installer
else
  build
  cp crates/innos-ui/target/release/innos-installer "$app/Contents/MacOS/"
fi
xcrun actool crates/innos-installer/icons/AppIcon.icon --compile "$app/Contents/Resources" \
  --output-partial-info-plist "$(mktemp)" --app-icon AppIcon --include-all-app-icons \
  --enable-on-demand-resources NO --development-region en --target-device mac \
  --minimum-deployment-target 13.0 --platform macosx >/dev/null
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key><string>innos-installer</string>
	<key>CFBundleIdentifier</key><string>com.innatical.innos-installer</string>
	<key>CFBundleName</key><string>innatical OS Installer</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>$version</string>
	<key>CFBundleVersion</key><string>$version</string>
	<key>CFBundleIconFile</key><string>AppIcon</string>
	<key>CFBundleIconName</key><string>AppIcon</string>
	<key>LSMinimumSystemVersion</key><string>13.0</string>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
if [ -n "${INNOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$INNOS_SIGN_IDENTITY" "$app"
else
  codesign --force --sign - "$app"
fi
echo "Built $app"
