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

# Lint the shell scripts
shellcheck:
    shellcheck scripts/*
