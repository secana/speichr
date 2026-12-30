#!/bin/sh
# Boots the NixOS system of the agent's module (the flake's check
# nixos-module-system) in a Docker container with systemd, next to a speichr
# server, and checks the path of an upload: the hook queues a store path, the
# daemon uploads it under its hardening, and the server serves its narinfo.
# Nix then reads the narinfo with the read token of the netrc file, and the
# server counts the download for the device.
# No VM and no disk image: the containers run on the host's Nix store,
# mounted read-only, and the system loads the registration of its paths at
# boot. `just nixos-module-test` builds the system and runs this.
#
#   nixos-module-test.sh <system result> <speichr package>    store paths
#
# NIX_MOUNT is the `--mount` value for the store, by default the host's
# `type=bind,src=/nix/store,dst=/nix/store,ro`; on a Mac the store of the Nix
# container that built the system:
# `type=volume,src=speichr-nixos-store,dst=/nix/store,volume-subpath=store,ro`.
#
# Not covered: the hook that Nix itself starts after a build. The store is
# read-only, so the test runs the configured `post-build-hook` with the
# `OUT_PATHS` of a path that is in the store already, as Nix does.
set -eu
result="${1:?store path of the system result}"
speichr="${2:?store path of the speichr package}"
mount="${NIX_MOUNT:-type=bind,src=/nix/store,dst=/nix/store,ro}"
image="speichr-empty"
# Per run, so two runs do not remove each other's containers
server_name="speichr-test-server-$$"
system_name="speichr-test-system-$$"
containers=""
errors=""

cleanup() {
    [ -z "$errors" ] || rm -f "$errors"
    for name in $containers; do
        docker rm -f "$name" >/dev/null 2>&1 || true
    done
}
trap cleanup EXIT

fail() {
    echo "nixos-module-test: $*" >&2
    exit 1
}

# An image without files: everything comes from the store
if ! docker image inspect "$image" >/dev/null 2>&1; then
    tar cf - --files-from /dev/null | docker import - "$image" >/dev/null
fi

# Runs a command in the system's container with the system's programs
run() {
    docker exec "$system_name" /run/current-system/sw/bin/env PATH=/run/current-system/sw/bin "$@"
}

# Waits up to a minute for the command to succeed
wait_for() {
    what="$1"
    shift
    i=0
    until "$@" >/dev/null 2>&1; do
        i=$((i + 1))
        if [ "$i" -gt 60 ]; then
            docker logs "$server_name" 2>&1 | tail -n 20 >&2 || true
            run journalctl -u speichr-agent --no-pager -n 30 >&2 || true
            fail "timeout: $what"
        fi
        sleep 1
    done
}

# Runs jq of the system on stdin
system_jq() {
    docker exec -i "$system_name" /run/current-system/sw/bin/env PATH=/run/current-system/sw/bin jq "$@"
}

# Calls the admin API; the admin token goes to curl on stdin, not on a command line
admin_curl() {
    printf 'header = "Authorization: Bearer %s"\n' "$admin_token" |
        docker exec -i "$system_name" /run/current-system/sw/bin/env PATH=/run/current-system/sw/bin \
            curl -sf --config - "$@"
}

echo "Server: speichr starts"
containers="$containers $server_name"
# Defaults: SQLite, local files, port 8080; the data stays in memory. The
# server needs CA certificates for its upstream client, the system has them.
docker run -d --name "$server_name" --tmpfs /data --tmpfs /tmp \
    -e SPEICHR_LOCAL__DATA_DIR=/data \
    -e "SSL_CERT_FILE=$result/system/etc/ssl/certs/ca-bundle.crt" \
    --mount "$mount" "$image" "$speichr/bin/speichr" serve >/dev/null
# The system shares the network of the server, so its loopback reaches it
echo "System: boot with the agent's module"
containers="$containers $system_name"
docker run -d --name "$system_name" --privileged --cgroupns=private \
    --network "container:$server_name" --tmpfs /run --tmpfs /tmp \
    --mount "$mount" "$image" \
    "$result/system/sw/bin/sh" -c \
    "$result/system/sw/bin/ln -s $result/registration /nix-path-registration && exec $result/system/init" \
    >/dev/null
wait_for "the server answers" run curl -sf http://127.0.0.1:8080/nix-cache-info
wait_for "the agent's socket is listening" run systemctl is-active speichr-agent.socket

hook=$(run nix --extra-experimental-features nix-command config show post-build-hook)
case "$hook" in
/nix/store/*) ;;
*) fail "post-build-hook is '$hook'" ;;
esac

echo "Server: a device and its token"
# The device is added through the admin API: a service user and its admin token come first (on the
# database, as the server has no login); the default server URL is http://127.0.0.1:8080
errors=$(mktemp)
docker exec "$server_name" "$speichr/bin/speichr" user add-service ci >/dev/null 2>"$errors" ||
    fail "no service user for the admin token: $(cat "$errors")"
admin_token=$(docker exec "$server_name" "$speichr/bin/speichr" user token create ci 2>"$errors") ||
    fail "no admin token for the service user: $(cat "$errors")"
[ -n "$admin_token" ] || fail "no admin token for the service user: $(cat "$errors")"
# The variable is exported and named without a value, so the token is not on the docker command line
export SPEICHR_ADMIN__TOKEN="$admin_token"
tokens=$(docker exec -e SPEICHR_ADMIN__TOKEN "$server_name" "$speichr/bin/speichr" device add test-device --write 2>"$errors") ||
    fail "no tokens for the device: $(cat "$errors")"
unset SPEICHR_ADMIN__TOKEN
token=$(printf '%s\n' "$tokens" | sed -n 's/^write //p')
read_token=$(printf '%s\n' "$tokens" | sed -n 's/^read //p')
[ -n "$token" ] || fail "no write token for the device: $(cat "$errors")"
[ -n "$read_token" ] || fail "no read token for the device: $(cat "$errors")"
docker exec -i "$system_name" /run/current-system/sw/bin/env PATH=/run/current-system/sw/bin \
    sh -c 'umask 077 && cat >/run/speichr-test-token' <<EOF
$token
EOF
echo "System: the read token of the device goes into the netrc file"
docker exec -i "$system_name" /run/current-system/sw/bin/env PATH=/run/current-system/sw/bin \
    sh -c 'umask 022 && cat >/run/speichr-test-netrc' <<EOF
machine 127.0.0.1 login test-device password $read_token
EOF
echo "System: the daemon starts with the device token as a credential"
run systemctl restart speichr-agent.service
wait_for "the daemon is active" run systemctl is-active speichr-agent.service
# Holds the hardening: a dropped option raises the exposure level above 2.0
run systemd-analyze security speichr-agent.service --threshold=20 --no-pager >/dev/null ||
    fail "the exposure level of speichr-agent.service is above 2.0: $(run systemd-analyze security speichr-agent.service --no-pager | tail -n 1)"

echo "System: the hook queues a path, the daemon uploads it"
path=$(run readlink "$result/test-path")
hash=$(basename "$path" | cut -c 1-32)
status=$(run curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:8080/$hash.narinfo" || true)
[ "$status" = 404 ] || fail "the server answered $status for the path before the upload, not 404"
run env OUT_PATHS="$path" DRV_PATH=x.drv "$hook" || fail "the hook failed"
narinfo_stored() {
    [ "$(run curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:8080/$hash.narinfo")" = 200 ]
}
wait_for "the server serves the narinfo" narinfo_stored
narinfo=$(run curl -sf "http://127.0.0.1:8080/$hash.narinfo")
echo "$narinfo" | grep -q "^StorePath: $path\$" || fail "the narinfo is not of $path: $narinfo"
echo "$narinfo" | grep -q '^Sig: speichr' || fail "the narinfo has no signature of the server: $narinfo"
report=$(run speichr-agent status) || fail "speichr-agent status failed: $report"
echo "$report" | grep -q '^queue: 0 path' || fail "the queue is not empty: $report"
echo "$report" | grep -q '^device: test-device$' || fail "the device is not shown: $report"
roots=$(run find /nix/var/nix/gcroots/speichr-agent -mindepth 1) || fail "listing the GC roots directory failed: $roots"
[ -z "$roots" ] || fail "a GC root stays after the upload: $roots"
echo "  $path is on the server, queue empty"
# No -c and no variable: the package's built-in settings file is used, as by `sudo speichr-agent status`
shown=$(run speichr-agent config show) || fail "speichr-agent config show failed: $shown"
echo "$shown" | grep -q '^# config file: /etc/speichr-agent/config.toml (built-in default)$' ||
    fail "the settings file is not the built-in default: $shown"

echo "System: Nix reads with the read token of the netrc file, the server counts the download"
netrc=$(run nix --extra-experimental-features nix-command config show netrc-file)
[ "$netrc" = /run/speichr-test-netrc ] || fail "netrc-file is '$netrc'"
info=$(run nix --extra-experimental-features nix-command path-info --store http://127.0.0.1:8080 "$path" 2>&1) ||
    fail "nix path-info through the server failed: $info"
downloads=$(admin_curl http://127.0.0.1:8080/api/v1/ui/devices |
    system_jq -r '[.devices[] | select(.name == "test-device") | .activity.downloads.narinfo] | first') ||
    fail "the device list of the server failed"
[ "${downloads:-0}" -gt 0 ] 2>/dev/null || fail "the server counted no narinfo download for test-device: '$downloads'"
echo "  $downloads narinfo download(s) counted for test-device"

echo "System: the hook never fails a build"
run systemctl stop speichr-agent.service speichr-agent.socket
run env OUT_PATHS="$path" DRV_PATH=x.drv "$hook" 2>/dev/null || fail "the hook failed without a daemon"
echo "  exit 0 without a daemon"
echo "nixos-module-test: ok"
