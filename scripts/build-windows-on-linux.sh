#!/usr/bin/env bash
# Cross-compiles lanes.exe on Ubuntu without rustup's Windows target (build-std from the
# distro's Rust sources). Only needed where rustup downloads are blocked; on Windows just run
# `cargo build --release`. See docs/BUILD.md.
set -euo pipefail
RUST_VER="${RUST_VER:-1.97}"
SRC="/usr/lib/rust-${RUST_VER}/lib/rustlib/src/rust/library"
PATCHED="${PATCHED_STD:-/opt/rustsrc/library}"

if [ ! -d "$PATCHED" ]; then
  # Debian strips std's Windows import shim from the dependency list; add it back in a private copy.
  mkdir -p "$(dirname "$PATCHED")"
  cp -r "$SRC" "$PATCHED"
  printf '\n[target.%s.dependencies.windows-link]\npath = "../windows_link"\n' "'cfg(windows)'" >> "$PATCHED/std/Cargo.toml"
fi

export PATH="/usr/lib/rust-${RUST_VER}/bin:$PATH" RUSTC_BOOTSTRAP=1 __CARGO_TESTS_ONLY_SRC_ROOT="$PATCHED"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
# openh264 is C++: compile with mingw and link libstdc++ statically (single .exe, no DLLs).
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar CXXSTDLIB_x86_64_pc_windows_gnu=static=stdc++
GCC_LIB="$(dirname "$(x86_64-w64-mingw32-g++ -print-libgcc-file-name)")"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L native=$GCC_LIB"
cd "$(dirname "$0")/.."
cargo build --release -p lanes -Zbuild-std=std,panic_abort --target x86_64-pc-windows-gnu "$@"
mkdir -p dist
cp target/x86_64-pc-windows-gnu/release/lanes.exe dist/
echo "dist/lanes.exe"
