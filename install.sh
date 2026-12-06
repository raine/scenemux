#!/bin/sh
# Installs the latest Scenemux release for this user:
#
#   curl -fsSL https://raw.githubusercontent.com/raine/scenemux/main/install.sh | sh
#
# Puts Scenemux.app in /Applications, or ~/Applications when /Applications
# isn't writable, after checking its Developer ID signature, and links the
# scenemux command into ~/.local/bin. Needs an Apple silicon Mac. Running it
# again updates Scenemux.
#
# SCENEMUX_VERSION picks a release instead of the latest,
# SCENEMUX_INSTALL_PREFIX replaces ~/.local, and SCENEMUX_APP_DIR picks the
# folder for Scenemux.app.
set -eu

releases="${SCENEMUX_RELEASES_URL:-https://github.com/raine/scenemux/releases}"
team=YG824X87Y2
bundle_id=dev.raine.scenemux

fail() {
  echo "scenemux install: $*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "$1 is required"
}

latest_version() {
  url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$releases/latest") ||
    fail "couldn't reach $releases"
  case $url in
    */tag/v*) echo "${url##*/tag/v}" ;;
    *) fail "no release found at $releases" ;;
  esac
}

# Downloads NAME and its checksum file CHECKSUM into the working directory
# and checks one against the other.
fetch() {
  curl -fsSL -o "$1" "$releases/download/v$version/$1" || fail "couldn't download $1"
  curl -fsSL -o "$2" "$releases/download/v$version/$2" || fail "couldn't download $2"
  expected=$(awk '{ print $1; exit }' "$2")
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$1" | awk '{ print $1 }')
  else
    actual=$(shasum -a 256 "$1" | awk '{ print $1 }')
  fi
  if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
    fail "checksum mismatch for $1"
  fi
}

install_macos() {
  [ "$(uname -m)" = arm64 ] || fail "Scenemux for macOS needs an Apple silicon Mac"
  need codesign
  dir="${SCENEMUX_APP_DIR:-/Applications}"
  if [ -z "${SCENEMUX_APP_DIR:-}" ] && [ ! -w "$dir" ]; then dir="$HOME/Applications"; fi
  target="$dir/Scenemux.app"
  bin="${SCENEMUX_INSTALL_PREFIX:-$HOME/.local}/bin"
  link="$bin/scenemux"
  # Only ever replace a previous Scenemux install, checked before anything
  # is written.
  if [ -L "$target" ]; then
    fail "refusing to replace $target, which isn't Scenemux"
  elif [ -e "$target" ]; then
    existing=$(defaults read "$target/Contents/Info" CFBundleIdentifier 2>/dev/null || true)
    [ "$existing" = "$bundle_id" ] || fail "refusing to replace $target, which isn't Scenemux"
  fi
  if [ -e "$link" ] || [ -L "$link" ]; then
    case $(readlink "$link" || true) in
      */Scenemux.app/Contents/MacOS/scenemux) ;;
      *) fail "refusing to replace $link, which isn't Scenemux's command" ;;
    esac
  fi

  name="Scenemux-$version-arm64-app"
  fetch "$name.tar.gz" "$name.sha256"
  mkdir extracted
  tar -xzf "$name.tar.gz" -C extracted
  app=extracted/Scenemux.app
  codesign --verify --deep --strict "$app" 2>/dev/null || fail "Scenemux.app's signature is invalid"
  codesign --verify -R="anchor apple generic and certificate leaf[subject.OU] = \"$team\"" \
    "$app" 2>/dev/null || fail "Scenemux.app isn't signed by Scenemux's developer"

  mkdir -p "$dir" "$bin"
  # Staged next to the target so the swap is a rename, and swapped in so a
  # failed copy or move leaves the installed app in place.
  staging=$(mktemp -d "$dir/.Scenemux-install.XXXXXX")
  ditto "$app" "$staging/Scenemux.app"
  if [ -e "$target" ]; then mv "$target" "$staging/Scenemux.app.old"; fi
  if ! mv "$staging/Scenemux.app" "$target"; then
    if [ -e "$staging/Scenemux.app.old" ]; then mv "$staging/Scenemux.app.old" "$target"; fi
    fail "couldn't move Scenemux.app into $dir"
  fi
  rm -rf "$staging"
  staging=

  if [ -e "$link" ] || [ -L "$link" ]; then rm "$link"; fi
  ln -s "$target/Contents/MacOS/scenemux" "$link"
  echo "Installed Scenemux $version in $dir and linked $link"
  case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo "Add $bin to your PATH to use the scenemux command." ;;
  esac
}

main() {
  need curl
  need tar
  version="${SCENEMUX_VERSION:-$(latest_version)}"
  version="${version#v}"
  staging=
  work=$(mktemp -d)
  trap 'rm -rf "$work" ${staging:+"$staging"}' EXIT
  trap 'exit 1' HUP INT TERM
  cd "$work"
  case $(uname -s) in
    Darwin) install_macos ;;
    *) fail "Scenemux runs on macOS only" ;;
  esac
}

# Runs only once the whole script has downloaded.
main
