#!/bin/sh
# Builds target/innos-installer-macos.dmg. Pass --universal for Intel and Apple silicon in one app.
# With INNOS_SIGN_IDENTITY set it's signed; notarize it afterwards with `innship macos notarize`.
set -eu
cd "$(dirname "$0")/.."
./scripts/installer-app.sh "$@"
if [ ! -x target/dmgbuild/bin/dmgbuild ]; then
  python3 -m venv target/dmgbuild
  target/dmgbuild/bin/pip install -q --disable-pip-version-check dmgbuild==2.0.0
fi
app="target/innaticalOS Installer.app"
rm -f target/innos-installer-macos.dmg
target/dmgbuild/bin/dmgbuild -s crates/innos-installer/macos/dmg.py \
  -D app="$app" -D icon="$app/Contents/Resources/AppIcon.icns" \
  -D background=crates/innos-installer/macos/dmg-background.png \
  "innaticalOS Installer" target/innos-installer-macos.dmg
dmg=target/innos-installer-macos.dmg
if [ -n "${INNOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --timestamp --sign "$INNOS_SIGN_IDENTITY" "$dmg"
fi
echo "Built $dmg"
