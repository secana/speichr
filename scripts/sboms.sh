#!/usr/bin/env bash
# Writes the SBOM (CycloneDX) of each static server binary next to it. Run in
# the flake's `linux` dev shell by `just server-build`.
#
#   scripts/sboms.sh <directory> <version>
#
# syft reads the crates from the binary (`cargo auditable`) and the npm packages
# in the embedded UI, which the binary does not name, from speichr-ui.cdx.json in
# <directory> (ui/scripts/sbom.mjs). An SBOM without the crates or without all of
# these packages is an error.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <directory> <version>" >&2; exit 2; }
directory="$1"
version="$2"

scanned="$(mktemp -d)"
trap 'rm -rf "$scanned"' EXIT
cp "$directory/speichr-ui.cdx.json" "$scanned/"

npm_expected="$(jq '.components | length' "$directory/speichr-ui.cdx.json")"
# Packages of a kind, without the UI itself, which syft counts as one
count() { jq --arg prefix "$2" '[.components[]? | select(.purl // "" | startswith($prefix) and (startswith("pkg:npm/speichr-ui@") | not))] | length' "$1"; }

for arch in amd64 arm64; do
    sbom="$directory/speichr-$version-linux-$arch.cdx.json"
    cp "$directory/linux_$arch/speichr" "$scanned/speichr"
    syft scan "dir:$scanned" --quiet --select-catalogers +sbom-cataloger \
        --source-name speichr --source-version "$version" --output "cyclonedx-json=$sbom"
    crates="$(count "$sbom" pkg:cargo/)"
    npm="$(count "$sbom" pkg:npm/)"
    echo "$sbom: $crates crates, $npm npm packages"
    if [ "$crates" -eq 0 ] || [ "$npm" -eq 0 ] || [ "$npm" -ne "$npm_expected" ]; then
        echo "$sbom misses crates or npm packages (expected $npm_expected of npm)" >&2
        exit 1
    fi
done
