#!/usr/bin/env bash
# Runs a command in the flake's `linux` dev shell, which holds the static
# musl cross toolchains of the Linux release binaries:
#
#   scripts/linux-build.sh <command>...
#
# On Linux it runs in the dev shell directly. Elsewhere (a Mac has no Linux
# builder) it runs in a `nixos/nix` container of the machine's own platform,
# so nothing is emulated and the toolchains for both targets cross-compile.
# The repository is mounted at /src; named volumes keep the Nix store, Cargo's
# registry and the target directory, so the next build is incremental.
#
# Cargo's output goes to CARGO_TARGET_DIR (the container's /target volume
# outside Linux). Files the command writes into the repository, such as
# dist/, are on the host.
#
# Optional environment: LINUX_BUILD_NIX_SUBSTITUTER and LINUX_BUILD_NIX_PUBLIC_KEY,
# a binary cache and its public key, for the toolchains Hydra does not cache.
# LINUX_BUILD_NIX_NETRC is a netrc file with a read token for that cache, for a
# cache that refuses anonymous reads. Only the container uses it; on Linux the
# Nix daemon substitutes with the machine's own netrc file.
set -euo pipefail

[ $# -ge 1 ] || { echo "usage: $0 <command>..." >&2; exit 2; }

# The image is pinned by the index digest (amd64 and arm64). The version is in
# the name of the Nix volume: a volume is seeded from the image once, and
# keeps its Nix after a bump of the image.
image=nixos/nix:2.36.0@sha256:746280551ddc1c72177d1a597c05eacac86dfaa18d5d649bf86411278bcd5470
version="${image#*:}"
nix_volume="speichr-linux-build-nix-${version%@*}"

# Appended to the caller's NIX_CONFIG
nix_config() {
    echo "extra-experimental-features = nix-command flakes"
    if [ -n "${LINUX_BUILD_NIX_SUBSTITUTER:-}" ]; then
        echo "extra-substituters = $LINUX_BUILD_NIX_SUBSTITUTER"
        echo "extra-trusted-public-keys = ${LINUX_BUILD_NIX_PUBLIC_KEY:?LINUX_BUILD_NIX_PUBLIC_KEY is not set}"
    fi
    if [ -n "${LINUX_BUILD_CONTAINER_NETRC:-}" ]; then
        echo "netrc-file = $LINUX_BUILD_CONTAINER_NETRC"
    fi
}

if [ "$(uname -s)" != Linux ]; then
    case "$(uname -m)" in
        arm64 | aarch64) platform=linux/arm64 ;;
        x86_64) platform=linux/amd64 ;;
        *) echo "unsupported machine $(uname -m)" >&2; exit 1 ;;
    esac
    root="$(cd "$(dirname "$0")/.." && pwd)"
    netrc_args=()
    if [ -n "${LINUX_BUILD_NIX_NETRC:-}" ]; then
        [ -r "$LINUX_BUILD_NIX_NETRC" ] || {
            echo "LINUX_BUILD_NIX_NETRC: cannot read $LINUX_BUILD_NIX_NETRC" >&2
            exit 1
        }
        # A private copy in the temporary directory: Docker Desktop does not
        # share the secrets directory (/run is /private/var/run on macOS)
        netrc_copy="$(mktemp)"
        trap 'rm -f "$netrc_copy"' EXIT
        cat "$LINUX_BUILD_NIX_NETRC" >"$netrc_copy"
        netrc_args=(--volume "$netrc_copy:/run/linux-build-netrc:ro" --env LINUX_BUILD_CONTAINER_NETRC=/run/linux-build-netrc)
    fi
    docker run --rm --platform "$platform" \
        ${netrc_args[@]+"${netrc_args[@]}"} \
        --volume "$root:/src" \
        --volume "$nix_volume:/nix" \
        --volume speichr-linux-build-cargo:/root/.cargo/registry \
        --volume speichr-linux-build-target:/target \
        --workdir /src \
        --env CARGO_TARGET_DIR=/target \
        --env LINUX_BUILD_NIX_SUBSTITUTER --env LINUX_BUILD_NIX_PUBLIC_KEY \
        "$image" bash /src/scripts/linux-build.sh "$@"
    exit
fi

NIX_CONFIG="${NIX_CONFIG:+$NIX_CONFIG
}$(nix_config)"
export NIX_CONFIG

# Only what the shell needs. A flake of the whole checkout would copy its
# target and node_modules directories into the Nix store.
root="$(cd "$(dirname "$0")/.." && pwd)"
flake="$(mktemp -d)"
trap 'rm -rf "$flake"' EXIT
cp "$root/flake.nix" "$root/flake.lock" "$flake/"

nix develop "path:$flake#linux" --command "$@"
