#!/usr/bin/env bash
# Builds Lanes on this Mac from this checkout and installs it over the Lanes.app in use
# (/Applications or ~/Applications), then starts it. For when GitHub's builds aren't available.
#
#   scripts/mac-build-local.sh                      # every time
#   scripts/mac-build-local.sh path/to/lanes.p12    # once: imports the signing certificate
#
# The certificate ("Lanes Code Signing", the same one CI uses) keeps macOS's permissions for
# Lanes across builds, and lets updates from the PC pass the signature check. It goes into the
# login keychain, never into the repository. Without it the build is signed ad hoc and macOS asks
# for Screen Recording and Accessibility again.
set -euo pipefail
cd "$(dirname "$0")/.."

say() { printf '\n\033[1m%s\033[0m\n' "$*"; }

# Apple's command line tools (compiler, linker, SDK).
if ! xcode-select -p >/dev/null 2>&1; then
  say "Apple's command line tools are missing: run 'xcode-select --install', then this again."
  exit 1
fi

# Rust (rustup, in your home folder).
if ! command -v cargo >/dev/null 2>&1; then
  if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
    say "Installing Rust (rustup, into ~/.cargo)"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  fi
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

# The signing certificate, imported once.
if [ -n "${1:-}" ]; then
  say "Importing $1 into the login keychain"
  read -r -s -p "Password of $1: " pw
  echo
  security import "$1" -k "$HOME/Library/Keychains/login.keychain-db" -P "$pw" -T /usr/bin/codesign
  unset pw
fi
identity="$(security find-identity -p codesigning | awk '/"Lanes Code Signing"/ {print $2; exit}')"
if [ -n "$identity" ]; then
  export MACOS_SIGN_IDENTITY="$identity"
  echo "Signing with Lanes Code Signing ($identity). If macOS asks whether codesign may use the key: Always Allow."
else
  say "No 'Lanes Code Signing' certificate: signing ad hoc (macOS will ask for its permissions again)."
  echo "To keep them: copy lanes.p12 from the PC (C:\\Users\\<you>\\git\\lanes-signing) and run"
  echo "  scripts/mac-build-local.sh path/to/lanes.p12"
fi

say "Building"
./scripts/build-macos-app.sh

# Where the Lanes in use lives (else /Applications, or ~/Applications if that isn't writable).
target=""
for d in /Applications "$HOME/Applications"; do
  [ -d "$d/Lanes.app" ] && target="$d/Lanes.app" && break
done
if [ -z "$target" ]; then
  if [ -w /Applications ]; then target=/Applications/Lanes.app; else mkdir -p "$HOME/Applications"; target="$HOME/Applications/Lanes.app"; fi
fi

say "Installing to $target"
osascript -e 'tell application id "io.github.codingsemen.lanes" to quit' >/dev/null 2>&1 || true
for _ in 1 2 3 4 5 6 7 8 9 10; do pgrep -xq lanes || break; sleep 0.5; done
pkill -x lanes 2>/dev/null || true
if [ -d "$target" ]; then
  # Swap only the inside of the bundle: the app's place stays the same for macOS.
  rm -rf "$target/Contents"
  ditto dist/Lanes.app/Contents "$target/Contents"
else
  ditto dist/Lanes.app "$target"
fi
xattr -dr com.apple.quarantine "$target" 2>/dev/null || true
open "$target"
say "Lanes $("$target/Contents/MacOS/lanes" --version | awk '{print $2}') is running"
