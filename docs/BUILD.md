# Building

Rust workspace:

- `lanes-core`: settings, storage, logging, display geometry
- `lanes-proto`: wire protocol (messages, video packets, error correction)
- `lanes-engine`: QUIC sessions, discovery, pairing, codecs, host and client (+ end-to-end tests)
- `lanes`: the app: window (egui), controller, CLI, Windows and Mac platform code

## Windows

```
winget install Rustlang.Rustup     # MSVC Build Tools, or: rustup default stable-x86_64-pc-windows-gnu
cargo build --release              # target\release\lanes.exe
```

Checks (as in CI): `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace`.

From Linux: `scripts/build-windows-on-linux.sh` (mingw-w64, `rust-1.97-src`) → `dist/lanes.exe`.

## Mac (Apple Silicon)

`scripts/mac-build-local.sh` builds, signs and replaces the installed Lanes.app, then starts it.
The first time, pass the signing certificate: `scripts/mac-build-local.sh path/to/lanes.p12`
(imported into the login keychain, never copied into the repo). `scripts/build-macos-app.sh`
builds `dist/Lanes.app` and `dist/Lanes-macOS.zip` (as CI does).

Signing keeps macOS permissions across builds: always the same self-signed certificate, from the
repo secrets `MACOS_CERT_P12` / `MACOS_CERT_PASSWORD` in CI. The private key is never in git.
Without it (forks, pull requests) builds are signed ad hoc and macOS asks for permissions again.

Your own certificate (OpenSSL 3, e.g. `brew install openssl@3`):

```
openssl req -x509 -newkey rsa:2048 -keyout key.pem -out cert.pem -days 3650 -nodes \
  -subj "/CN=Lanes Code Signing" -addext "keyUsage=critical,digitalSignature" \
  -addext "extendedKeyUsage=critical,codeSigning" -addext "basicConstraints=critical,CA:false"
openssl pkcs12 -export -legacy -inkey key.pem -in cert.pem -name "Lanes Code Signing" -out lanes.p12
```

Keep `lanes.p12` and its password outside the repo.

## Versions

Never set by hand (`Cargo.toml` stays `0.0.0`). Tag `vX.Y.Z` → release `X.Y.Z`; other CI builds →
`<tag>-ci.<run>+<hash>`; local builds → `<tag>-local+<hash>.<time>` (never offered as updates).
Green pushes to `main` refresh the **Latest main build** pre-release.

## Try it on one machine

The window and the network stack run on Linux too (test pattern instead of screen capture):

```
LANES_HOME=/tmp/a cargo run --release                                  # the window
LANES_HOME=/tmp/b cargo run --release -- host --synthetic --accept-new # a second "PC"
```

Give the second one another port in `/tmp/b/settings.json` (`{"host":{"port":47810}}`).
Icons: `python3 tools/make_icons.py`.
