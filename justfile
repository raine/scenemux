set positional-arguments
set shell := ["bash", "-euo", "pipefail", "-c"]

# List available commands
default:
    @just --list

# Build target/release/Scenemux.app, ad-hoc signed
app:
    scripts/bundle

# Build target/debug/Scenemux.app, ad-hoc signed
app-debug:
    scripts/bundle --debug

# Build and install Scenemux.app in /Applications and link ~/.local/bin/scenemux
install-app *ARGS:
    scripts/install "$@"

# Run the engine, CLI and app tests (the WebKit ones need a GUI login session)
test:
    cargo test -p engine -p scenemux -p app -j 4

# Tag and push a release (patch, minor, major or current) for CI to publish
release BUMP="patch" *ARGS:
    cargo-release --skip-publish -p scenemux "$@"

# Build a signed, notarized release disk image (needs Apple credentials)
release-macos:
    scripts/release-macos

# Print the Homebrew cask for a release disk image
homebrew-cask VERSION CHECKSUM_FILE URL HOMEPAGE:
    scripts/homebrew-cask "$@"

# Regenerate macos/dmg from background.svg (needs rsvg-convert and uv)
dmg-layout:
    scripts/generate-macos-dmg-layout

# Test the build, install and release scripts without cargo or credentials
test-scripts:
    scripts/test-assemble-macos-app
    scripts/test-install-sh
    scripts/test-create-macos-dmg
    scripts/test-verify-macos-release
    scripts/test-homebrew-cask
    scripts/test-release-credentials

# Lint the shell scripts
shellcheck:
    shellcheck install.sh scripts/*
