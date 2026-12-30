#!/usr/bin/env bash
# Builds a package of the workspace for Linux amd64 and arm64, statically
# linked against musl, and checks that they are static. Run in the flake's
# `linux` dev shell (`scripts/linux-build.sh scripts/linux-binaries.sh ...`),
# by `just server-build`.
#
#   scripts/linux-binaries.sh <package> <directory>
#
# The binary has the package's name (speichr).
#
# The binaries go to <directory>/linux_<amd64|arm64>/<package>. They are built
# with `cargo auditable`, which embeds the crates and their versions, so
# scanners report vulnerable dependencies of the binary itself.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <package> <directory>" >&2; exit 2; }
package="$1"
directory="$2"

amd64=x86_64-unknown-linux-musl
arm64=aarch64-unknown-linux-musl

cargo auditable build --release --locked -p "$package" --target "$amd64" --target "$arm64"

for arch in amd64 arm64; do
    target="${!arch}"
    built="${CARGO_TARGET_DIR:-target}/$target/release/$package"
    description="$(file --brief "$built")"
    case "$description" in
        *"statically linked"* | *"static-pie linked"*) ;;
        *) echo "$built is not statically linked: $description" >&2; exit 1 ;;
    esac
    mkdir -p "$directory/linux_$arch"
    cp "$built" "$directory/linux_$arch/$package"
done
