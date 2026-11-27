# Building

Rust workspace:

- `crates/lanes-core`: brand, settings, persistence, logging, display geometry
- `crates/lanes-proto`: wire protocol (control messages, video packetizer, FEC, reassembly)
- `crates/lanes-engine`: QUIC sessions, discovery, pairing/trust, H.264 codec, host and client loops (+ end-to-end tests)
- `crates/lanes`: `lanes.exe`: window (egui), controller, CLI; Windows capture, input, lane windows, tray

openh264 is compiled from source by its crate (needs a C/C++ compiler: MSVC Build Tools or mingw).

## On Windows (normal way)

```
winget install Rustlang.Rustup        # then: rustup default stable (MSVC needs VS Build Tools)
cargo test --workspace
cargo build --release                 # target\release\lanes.exe
```

No MSVC? `rustup default stable-x86_64-pc-windows-gnu` works too.

## Checks (same as CI)

```
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Versions

Never set by hand (`Cargo.toml` stays `0.0.0`). `build.rs` reads `LD_VERSION`:

- CI tag build `v1.2.0` → `1.2.0`; other CI builds → `<last tag>-ci.<run>+<hash>`
- local builds → `<last tag>-local+<hash>.<UTC timestamp>`

Release = push a tag `vX.Y.Z`; CI builds, tests and attaches the exe to a GitHub release.

The workflow is `.github/workflows/ci.yml` (Windows build and release, macOS app).
Every green push to `main` also refreshes the pre-release **Latest main build** (tag `latest`)
with `lanes.exe` and `Lanes-macOS.zip`.

## macOS

On a Mac (Apple Silicon, Xcode command line tools, Rust): `scripts/build-macos-app.sh` builds
`dist/Lanes.app` and `dist/Lanes-macOS.zip`. CI does the same on `macos-latest`.

Signing: macOS keeps Screen Recording / Accessibility / firewall decisions per signature. CI signs
with a self-signed code-signing certificate ("Lanes Code Signing") from two repository secrets,
`MACOS_CERT_P12` (the .p12, base64) and `MACOS_CERT_PASSWORD`; its designated requirement
(`identifier … and certificate leaf = …`) is the same for every build. The private key lives only in
those secrets and in a local backup outside the repo, never in git. Without the secrets the build is
ad-hoc signed and macOS asks again after every update. Locally: `MACOS_SIGN_IDENTITY=<name or SHA-1>`.

Building on the Mac you use Lanes on (no CI): `scripts/mac-build-local.sh` installs Rust if
needed, builds, signs with the "Lanes Code Signing" certificate from the login keychain and puts
the result into the Lanes.app in use, then starts it. The first time, pass the .p12 from the
local backup (`scripts/mac-build-local.sh path/to/lanes.p12`): it's imported into the login
keychain, never copied into the checkout. Local builds carry a `-local` version: they are never
offered as updates, and a Mac running one isn't updated from the PC (run the script again instead).

Without a Mac, the Mac code can still be type-checked from Linux: `cargo check -Zbuild-std
--target aarch64-apple-darwin` with the C/C++ compiler replaced by a stub (nothing gets linked).

## Try it without Windows

The window and the whole network stack run on Linux too (test pattern instead of screen capture).
Give each instance its own folder and port:

```
LANES_HOME=/tmp/a cargo run --release                                   # window ("This PC")
echo '{"host":{"port":47810,"name":"Studio-PC"}}' > /tmp/b/settings.json
LANES_HOME=/tmp/b cargo run --release -- host --synthetic --accept-new  # a second "PC"
```

Each instance serves its download page too (TCP, the host port or the next free one); `host` prints
the address. Put a `Lanes-macOS.zip` next to the binary to see the Mac offer.


Icons: `python3 tools/make_icons.py` regenerates `crates/lanes/assets/` (needs Pillow).

## Cross-compiling from Linux (sandbox/CI without rustup targets)

`scripts/build-windows-on-linux.sh` builds the Windows std from Ubuntu's `rust-1.97-src` and links with
mingw-w64, libstdc++ statically (`apt install rustc-1.97 cargo-1.97 rust-1.97-src mingw-w64`).
Output: `dist/lanes.exe` (single file with icon, only Windows system DLLs).
