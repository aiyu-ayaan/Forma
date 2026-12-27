#!/usr/bin/env bash
# Builds the installer for Windows, on Windows: a program that was built on Linux with MinGW crashed at its start there.
# Needs Rust with Microsoft's tools and NSIS. Run it in Git Bash. The result is in target/packages.
# Usage: packaging/build-windows.sh
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
mkdir -p target/packages
# With the C library inside, no other installer is needed first.
RUSTFLAGS="-C target-feature=+crt-static" cargo build --release --locked --bins --features launcher
nsis=$(command -v makensis || echo "/c/Program Files (x86)/NSIS/makensis.exe")
"$nsis" -V2 -DVERSION="$version" -DBUILD="$(cygpath -w "$PWD/target/release")" \
    -DOUT="$(cygpath -w "$PWD/target/packages/Forma-$version-setup.exe")" packaging/forma.nsi
