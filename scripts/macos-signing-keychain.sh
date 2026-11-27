#!/usr/bin/env bash
# Imports a code-signing .p12 into a temporary keychain and prints the lines CI appends to
# $GITHUB_ENV (MACOS_SIGN_IDENTITY, MACOS_SIGN_KEYCHAIN) for scripts/build-macos-app.sh.
# Usage: macos-signing-keychain.sh <file.p12> <password> <keychain path>
set -euo pipefail
p12="$1" password="$2" kc="$3"
security create-keychain -p ci "$kc" >&2
security set-keychain-settings -lut 3600 "$kc" >&2
security unlock-keychain -p ci "$kc" >&2
security import "$p12" -k "$kc" -P "$password" -T /usr/bin/codesign >&2
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k ci "$kc" >/dev/null
security list-keychains -d user -s "$kc" $(security list-keychains -d user | tr -d '"')
# No trust settings: marking it trusted would wait for an authorization dialog. codesign signs
# with an untrusted self-signed identity; macOS's permissions only check the requirement.
security find-identity -p codesigning "$kc" >&2 || true
id="$(security find-identity -p codesigning "$kc" | awk '/"Lanes Code Signing"/ {print $2; exit}')"
[ -n "$id" ] || { echo "no 'Lanes Code Signing' identity in $p12" >&2; exit 1; }
echo "MACOS_SIGN_IDENTITY=$id"
echo "MACOS_SIGN_KEYCHAIN=$kc"
