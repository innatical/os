set dotenv-load

# Test servers
mod server "just/server.just"

# Desktop edition
mod desktop "just/desktop.just"

[private]
default:
    @{{just_executable()}} --list --list-submodules

# Fetch and patch smithay
smithay:
    ./scripts/smithay.sh

# Save .smithay commits to patches/smithay
smithay-save:
    ./scripts/smithay.sh save

# Fetch and patch base2histogram, which every root cargo command needs
base2histogram:
    ./scripts/base2histogram.sh

# Save .base2histogram commits to patches/base2histogram
base2histogram-save:
    ./scripts/base2histogram.sh save

# Use the latest innatical/ui, ship and cli libraries
shared-update:
    cargo update -p innship-update -p innship-core -p innterm
    cargo update --manifest-path crates/innos-ui/Cargo.toml -p innui -p innship-update -p innship-core

# Run the installer app
installer:
    cargo run --manifest-path crates/innos-ui/Cargo.toml -p innos-installer

# Build the installer app's macOS DMG
installer-dmg:
    ./scripts/installer-dmg.sh

# Build the installer app's Linux AppImage
installer-appimage:
    ./scripts/installer-appimage.sh

# Export the installer app's icons and DMG background
installer-icons:
    ./scripts/installer-icons.sh

# Run end-to-end tests on GitHub for this branch, as pushed: "changed", "all" or suites like loss:five
e2e *suites="changed":
    gh workflow run e2e.yml --ref "$(git branch --show-current)" -f suites="{{suites}}"

# Print the next release tag: [--beta] [server] [desktop] [installer] [ui]
next-version *args:
    packaging/next-version.sh {{args}}

# Pull main and push the next release tag: [--beta] [server] [desktop] [installer] [ui]
release *args:
    packaging/tag-release.sh {{args}}

# Stop a release that hasn't published anything, and delete its GitHub release and tag
unrelease tag:
    packaging/unrelease.sh "{{tag}}"

# Revoke parts of a published version on GitHub: server, desktop, installer, desktop-ui or server-ui
revoke version +projects:
    gh workflow run revoke.yml --ref main -f version="{{version}}" -f projects="{{projects}}"
