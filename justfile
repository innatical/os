set dotenv-load

# Test servers
mod server "just/server.just"

# Desktop edition
mod shell "just/shell.just"

[private]
default:
    @{{just_executable()}} --list --list-submodules

# Fetch and patch gpui
gpui:
    ./scripts/gpui.sh

# Save .gpui edits to the patch
gpui-save:
    ./scripts/gpui.sh save

# Generate Font Awesome icons
icons:
    ./scripts/icons.sh

# Run the setup app
setup: gpui icons
    cargo run --manifest-path crates/innos-ui/Cargo.toml -p innos-setup

# Build the setup app's macOS DMG
setup-dmg: gpui icons
    ./scripts/setup-dmg.sh

# Build the setup app's Linux AppImage
setup-appimage: gpui icons
    ./scripts/setup-appimage.sh

# Export the setup app's icons and DMG background
setup-icons:
    ./scripts/setup-icons.sh

# Print the next release version
next-version kind="":
    packaging/next-version.sh {{kind}}
