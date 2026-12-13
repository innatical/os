#!/bin/sh
# Builds target/innos-installer-macos.dmg. Pass --universal for Intel and Apple silicon in one app.
# With INNOS_SIGN_IDENTITY set it's signed, and then notarized with either INNOS_NOTARY_PROFILE (a notarytool
# keychain profile) or INNOS_NOTARY_KEY, INNOS_NOTARY_KEY_ID and INNOS_NOTARY_ISSUER (an App Store Connect API key).
set -eu
cd "$(dirname "$0")/.."
./scripts/installer-app.sh "$@"
if [ ! -x target/dmgbuild/bin/dmgbuild ]; then
  python3 -m venv target/dmgbuild
  target/dmgbuild/bin/pip install -q --disable-pip-version-check dmgbuild==2.0.0
fi
app="target/innatical OS Installer.app"
rm -f target/innos-installer-macos.dmg
target/dmgbuild/bin/dmgbuild -s crates/innos-installer/macos/dmg.py \
  -D app="$app" -D icon="$app/Contents/Resources/AppIcon.icns" \
  -D background=crates/innos-installer/macos/dmg-background.png \
  "innatical OS Installer" target/innos-installer-macos.dmg
dmg=target/innos-installer-macos.dmg
if [ -n "${INNOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --timestamp --sign "$INNOS_SIGN_IDENTITY" "$dmg"
  if [ -n "${INNOS_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$dmg" --keychain-profile "$INNOS_NOTARY_PROFILE" --wait
  elif [ -n "${INNOS_NOTARY_KEY:-}" ]; then
    xcrun notarytool submit "$dmg" --key "$INNOS_NOTARY_KEY" --key-id "$INNOS_NOTARY_KEY_ID" --issuer "$INNOS_NOTARY_ISSUER" --wait
  fi
  if [ -n "${INNOS_NOTARY_PROFILE:-}${INNOS_NOTARY_KEY:-}" ]; then
    xcrun stapler staple "$dmg"
  fi
fi
echo "Built $dmg"
