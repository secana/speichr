# Recipes in three groups, in the order of a change:
#
#   develop   local only: build, run
#   check     before a commit and in CI
#   build     the release artifacts into dist/

# The workspace version, which is the tag `v<version>` of a release
version := `awk -F'"' '/^\[workspace.package\]/ {in_section = 1; next} /^\[/ {in_section = 0} in_section && /^version *=/ {print $2; exit}' Cargo.toml`

[private]
default:
    @just --list --unsorted

# --- develop: local only -----------------------------------------------------

# Build all crates (debug)
[group("develop (local)")]
build:
    cargo build --workspace

# Build the UI, then run the server; arguments go to `speichr`
[group("develop (local)")]
run *args: npm-build
    cargo run -p speichr -- {{args}}

# Format the Rust code
[group("develop (local)")]
fmt:
    cargo fmt --all

# Build the UI and copy it into the server crate for embedding
[group("develop (local)")]
npm-build: npm-deps
    cd ui && npm run build
    rm -rf crates/embedded-resources/static
    mkdir -p crates/embedded-resources/static
    cp -R ui/dist/. crates/embedded-resources/static/

# The locked UI dependencies, installed only when the lock file changed since
# (npm writes node_modules/.package-lock.json)
[private]
npm-deps:
    cd ui && if [ ! node_modules/.package-lock.json -nt package-lock.json ]; then npm ci --no-audit --no-fund; fi

# Line coverage of the Rust tests: the totals are printed, the report is in target/coverage/
[group("develop (local)")]
coverage:
    mkdir -p target/coverage
    cargo llvm-cov nextest --workspace --summary-only > target/coverage/rust.txt
    tail -n 3 target/coverage/rust.txt

# Build the server image for this machine's platform from locally built
# binaries (`just server-build`), without pushing it. Tagged `speichr:local`.
[group("develop (local)")]
[doc("Build the server image from local binaries, tagged speichr:local (no push)")]
image: server-build
    #!/usr/bin/env bash
    set -euo pipefail
    arch="$(docker version --format '{{{{.Server.Arch}}')"
    ca="$(nix build --no-link --print-out-paths .#cacert)/etc/ssl/certs"
    docker buildx build --platform "linux/$arch" --build-context ca="$ca" --build-context binaries=dist/server --tag speichr:local --load .

# --- check: before a commit and in CI ----------------------------------------

# Check the formatting of the Rust code
[group("check (before a commit and in CI)")]
fmt-check:
    cargo fmt --all --check

# Lint Rust and the UI
[group("check (before a commit and in CI)")]
lint: clippy lint-ui

# Lint Rust: pedantic clippy, warnings are errors
[group("check (before a commit and in CI)")]
clippy:
    cargo clippy --workspace --all-targets -- --deny warnings

# Lint and type-check the UI (eslint, vue-tsc)
[group("check (before a commit and in CI)")]
lint-ui: npm-deps
    cd ui && npm run lint && npm run type-check

# Rust tests, every test in its own process (cargo nextest)
[group("check (before a commit and in CI)")]
test:
    cargo nextest run --workspace

# Fail unless the tag is `v<workspace version>`
[group("check (before a commit and in CI)")]
check-tag $tag:
    @test "$tag" = "v{{version}}" || { echo "the tag $tag is not v{{version}}, the version in Cargo.toml" >&2; exit 1; }

# UI tests: page and format tests (vitest) and the asset paths of the build
[group("check (before a commit and in CI)")]
test-ui: npm-deps
    cd ui && npm test

# The agent's NixOS module (the flake check nixos-module-system) booted in a
# Docker container next to a speichr server: the hook queues a path, the
# daemon uploads it under its hardening, the server serves it. Linux with Nix
# and Docker.
[group("check (before a commit and in CI)")]
nixos-module-test:
    #!/bin/sh
    set -eu
    if [ "$(uname -s)" != Linux ]; then
        echo "nixos-module-test builds a NixOS system and needs Linux with Nix" >&2
        exit 1
    fi
    system=$(nix eval --raw --impure --expr builtins.currentSystem)
    # Links as GC roots, so a garbage collection keeps what the containers run
    roots=$(mktemp -d)
    trap 'rm -rf "$roots"' EXIT
    result=$(nix build --out-link "$roots/system" --print-out-paths ".#checks.$system.nixos-module-system")
    speichr=$(nix build --out-link "$roots/speichr" --print-out-paths .#speichr)
    scripts/nixos-module-test.sh "$result" "$speichr"

# --- build: release artifacts into dist/ -------------------------------------

# Build the server binary for Linux (amd64, arm64), static with musl, into
# dist/server/speichr-<version>-linux-<arch>, each with its SBOM (.cdx.json).
# The UI is built here first: the binary embeds it. Cargo runs in the flake's
# `linux` shell, on a Mac in a container (scripts/linux-build.sh).
[group("build (release artifacts)")]
[doc("Build the static server binaries for Linux amd64 and arm64 into dist/server/")]
server-build: npm-build
    rm -rf dist/server
    scripts/linux-build.sh scripts/linux-binaries.sh speichr dist/server
    node ui/scripts/sbom.mjs > dist/server/speichr-ui.cdx.json
    scripts/linux-build.sh scripts/sboms.sh dist/server {{version}}
    cp dist/server/linux_amd64/speichr dist/server/speichr-{{version}}-linux-amd64
    cp dist/server/linux_arm64/speichr dist/server/speichr-{{version}}-linux-arm64
