#!/usr/bin/env bash
# Builds Forma from this folder and runs it.
# Usage: ./run.sh [dev|prod] [arguments of forma]   without a flavour: dev
#   ./run.sh              start the default device with the dev flavour
#   ./run.sh prod         the same with the optimised prod flavour
#   ./run.sh app          open the window with devices, downloads and settings
#   ./run.sh prod list    any other command of forma
set -euo pipefail

flavour=dev
case ${1:-} in
    dev | prod) flavour=$1; shift ;;
esac
case $flavour in
    dev) build=(--features dev) ;;
    prod) build=(--release) ;;
esac
exec cargo run --quiet --manifest-path "$(dirname "$0")/Cargo.toml" "${build[@]}" -- "$@"
