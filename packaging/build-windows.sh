#!/usr/bin/env bash
# Builds the installer for Windows on Linux.
# Usage: packaging/build-windows.sh   The result is in target/packages.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ ${1:-} != --inside ]]; then
    mkdir -p target/packages target/package-cache-windows
    docker build -q -t forma-build-windows - < packaging/Dockerfile.windows > /dev/null
    exec docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/target \
        -v "$PWD:/src:ro" -v "$PWD/target/packages:/out" -v "$PWD/target/package-cache-windows:/cache" -w /src \
        forma-build-windows packaging/build-windows.sh --inside
fi

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
target=x86_64-pc-windows-gnu
cargo build --release --locked --target $target --bins --features launcher
makensis -V2 -DVERSION="$version" -DBUILD="$CARGO_TARGET_DIR/$target/release" -DOUT="/out/Forma-$version-setup.exe" packaging/forma.nsi
