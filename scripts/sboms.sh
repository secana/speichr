#!/usr/bin/env bash
# Writes the SBOM (CycloneDX) of each static server binary next to it. Run in
# the flake's `linux` dev shell by `just server-build`.
#
#   scripts/sboms.sh <directory> <version>
#
# The SBOM names what is in the binary, no more and no less, or the script
# fails. syft reads the crates from the binary and the npm packages in the
# embedded UI from speichr-ui.cdx.json in <directory> (ui/scripts/sbom.mjs).
# `cargo auditable` also records crates that are not built, such as those of
# the tests, so the crates are limited to the ones cargo builds for the binary.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <directory> <version>" >&2; exit 2; }
directory="$1"
version="$2"

declare -A targets=([amd64]=x86_64-unknown-linux-musl [arm64]=aarch64-unknown-linux-musl)

# jq: `<kind> <name>@<version>` of a crate or an npm package, else null
# shellcheck disable=SC2016
key='def key:
    "\(if (.group // "") == "" then "" else .group + "/" end)\(.name)@\(.version)" as $package
    | (.purl // "") | if startswith("pkg:cargo/") then "cargo \($package)"
      elif startswith("pkg:npm/") then "npm \($package)" else null end;'

temporary="$(mktemp -d)"
trap 'rm -rf "$temporary"' EXIT
scanned="$temporary/scanned"
mkdir "$scanned"
cp "$directory/speichr-ui.cdx.json" "$scanned/"

for arch in amd64 arm64; do
    sbom="$directory/speichr-$version-linux-$arch.cdx.json"
    cp "$directory/linux_$arch/speichr" "$scanned/speichr"
    syft scan "dir:$scanned" --quiet --select-catalogers +sbom-cataloger \
        --source-name speichr --source-version "$version" --output "cyclonedx-json=$temporary/all.json"

    # `<kind> <name>@<version>` of every package that belongs in the SBOM
    cargo tree --locked --package speichr --target "${targets[$arch]}" --edges normal,no-proc-macro \
        --prefix none --format '{p}' | awk '{ print "cargo " $1 "@" substr($2, 2) }' >"$temporary/expected"
    jq --raw-output "$key"' .components[] | key' "$directory/speichr-ui.cdx.json" >>"$temporary/expected"
    sort --unique --output "$temporary/expected" "$temporary/expected"

    # Without the scanned files themselves and the references to what is dropped
    jq --rawfile expected "$temporary/expected" "$key"'
        def set: map({key: ., value: true}) | from_entries;
        ($expected | split("\n") | set) as $wanted
        | def belongs: .type != "file" and (key as $key | $key == null or $wanted[$key]);
        ([.components[] | select(belongs | not) | ."bom-ref"] | set) as $dropped
        | .components |= map(select(belongs))
        | if .dependencies then
            .dependencies |= map(select($dropped[.ref] | not)
                | if .dependsOn then .dependsOn |= map(select($dropped[.] | not)) else . end)
          else . end' "$temporary/all.json" >"$sbom"

    jq --raw-output "$key"' .components[] | key // empty' "$sbom" | sort --unique >"$temporary/listed"
    missing="$(comm -23 "$temporary/expected" "$temporary/listed")"
    [ -z "$missing" ] || { printf '%s misses:\n%s\n' "$sbom" "$missing" >&2; exit 1; }
    echo "$sbom: $(grep --count '^cargo ' "$temporary/listed") crates, $(grep --count '^npm ' "$temporary/listed") npm packages"
done
