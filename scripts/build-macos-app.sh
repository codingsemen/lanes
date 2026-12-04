#!/usr/bin/env bash
# Builds dist/Lanes.app and dist/Lanes-macOS.zip on a Mac (Apple Silicon; CI or by hand).
# Signed with MACOS_SIGN_IDENTITY when set (keeps macOS permissions across builds), else ad-hoc.
# Not notarized: a browser download needs `xattr -dr com.apple.quarantine`. See docs/BUILD.md.
set -euo pipefail
cd "$(dirname "$0")/.."
# LANES_TARGET: build for another architecture (CI's Intel Macs build the Apple Silicon app).
if [ -n "${LANES_TARGET:-}" ]; then
  cargo build --release -p lanes --target "$LANES_TARGET"
  bin="target/$LANES_TARGET/release/lanes"
else
  cargo build --release -p lanes
  bin=target/release/lanes
fi
# The binary can't run here when it's for another architecture: CI's version then.
version="${LD_VERSION:-$("$bin" --version | awk '{print $2}')}"

app=dist/Lanes.app
rm -rf "$app" dist/Lanes-macOS.zip
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/lanes"
sed "s/__VERSION__/${version%%+*}/" packaging/macos/Info.plist > "$app/Contents/Info.plist"

# Icon from the 512 px logo.
iconset="$(mktemp -d)/Lanes.iconset"
mkdir -p "$iconset"
for s in 16 32 128 256 512; do
  sips -z $s $s crates/lanes/assets/logo-512.png --out "$iconset/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2)); [ $d -le 512 ] && sips -z $d $d crates/lanes/assets/logo-512.png --out "$iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Lanes.icns"

# MACOS_SIGN_IDENTITY: a code-signing certificate (CI imports it from repo secrets). Its
# designated requirement stays the same across builds, so macOS keeps Lanes' permissions.
# Without it the signature is ad-hoc and new with every build.
if [ -n "${MACOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --sign "$MACOS_SIGN_IDENTITY" ${MACOS_SIGN_KEYCHAIN:+--keychain "$MACOS_SIGN_KEYCHAIN"} \
    --identifier io.github.codingsemen.lanes "$app"
else
  codesign --force --sign - --identifier io.github.codingsemen.lanes "$app"
fi
codesign --verify --verbose "$app"
codesign --display --requirements - "$app"
ditto -c -k --keepParent "$app" dist/Lanes-macOS.zip
echo "dist/Lanes-macOS.zip ($version)"
