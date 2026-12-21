set dotenv-load

# Test servers
mod server "just/server.just"

# Desktop edition
mod desktop "just/desktop.just"

[private]
default:
    @{{just_executable()}} --list --list-submodules

# Fetch and patch gpui
gpui:
    ./scripts/gpui.sh

# Save .gpui commits to patches/gpui
gpui-save:
    ./scripts/gpui.sh save

# Fetch and patch smithay
smithay:
    ./scripts/smithay.sh

# Save .smithay commits to patches/smithay
smithay-save:
    ./scripts/smithay.sh save

# Generate Font Awesome icons
icons:
    ./scripts/icons.sh

# Run the installer app
installer: gpui icons
    cargo run --manifest-path crates/innos-ui/Cargo.toml -p innos-installer

# Build the installer app's macOS DMG
installer-dmg: gpui icons
    ./scripts/installer-dmg.sh

# Build the installer app's Linux AppImage
installer-appimage: gpui icons
    ./scripts/installer-appimage.sh

# Export the installer app's icons and DMG background
installer-icons:
    ./scripts/installer-icons.sh

# Print the next release version
next-version kind="":
    packaging/next-version.sh {{kind}}
