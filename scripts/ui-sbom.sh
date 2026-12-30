#!/usr/bin/env bash
# Prints the SBOM (CycloneDX) of the npm packages that the UI depends on, in
# the versions of ui/package-lock.json.
#
# `npm sbom --omit dev` is no use here: it also leaves out the packages that a
# development tool shares with the UI, Vue among them. So npm gets a package
# without development dependencies.
set -euo pipefail

ui="$(cd "$(dirname "$0")/../ui" && pwd)"
temporary="$(mktemp -d)"
trap 'rm -rf "$temporary"' EXIT
# npm names the SBOM after the directory
package="$temporary/speichr-ui"
mkdir "$package"

jq 'del(.devDependencies)' "$ui/package.json" >"$package/package.json"
cp "$ui/package-lock.json" "$package/"
cd "$package"
npm install --package-lock-only --ignore-scripts --no-audit --no-fund >&2
npm sbom --package-lock-only --sbom-format cyclonedx
