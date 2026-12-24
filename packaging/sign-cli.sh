#!/bin/sh
# Signs Mac builds of the CLI: packaging/sign-cli.sh target/dist/innos-cli-macos-*
# Never change the identifier or team: the keychain only lets a program with the same ones read what inn saved.
set -eu
identity=${INNOS_SIGN_IDENTITY:-Developer ID Application: Innatical LLC (BB35NX5M25)}
for file in "$@"; do
    codesign --force --options runtime --timestamp --identifier com.innatical.innos-cli --sign "$identity" "$file"
    codesign --verify --strict -R "=anchor apple generic and identifier \"com.innatical.innos-cli\" and certificate leaf[subject.OU] = BB35NX5M25" "$file"
done
