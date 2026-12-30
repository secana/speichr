<p align="center"><img src="ui/public/favicon.svg" width="96" alt="speichr logo"></p>

# speichr

A self-hosted Nix binary cache in one binary.

- **Pull-through cache:** paths from `cache.nixos.org` (or other caches) are fetched once and then
  come from your own network.
- **Your own builds:** `speichr-agent` uploads what your machines build. The server checks,
  compresses and signs it.
- **Bounded storage:** size limits and garbage collection keep the disk from filling up.
- **Web UI:** usage, devices, tokens and stored paths.

It runs without configuration on SQLite and the local disk. PostgreSQL and S3 are optional.

![Overview: stored bytes, hit ratio and recent pushes](assets/overview.png)

| Devices | Paths |
|---|---|
| ![Devices with their uploads and downloads](assets/devices.png) | ![Search of the stored paths](assets/paths.png) |

## How it works

- **Download:** if speichr does not have a path, it asks the upstream caches and streams the file to the
  client while storing it. It accepts only paths signed by a key in `upstream.public_keys` and keeps a
  file only if its content matches the signed hash.
- **Upstream down:** stored paths are still served. For others speichr reports "not found", so Nix goes
  on with its next cache or builds. A path that no upstream has is asked for again after 5 minutes.
- **Upload:** the agent asks which paths are missing and sends only those. Paths that an upstream has
  are not uploaded. A path is served once its content matches the announced hash.

## Quick start

```sh
docker run -d --name speichr -p 8080:8080 -v speichr:/data ghcr.io/secana/speichr:1.0.0
docker exec speichr speichr key public   # speichr-1:...
```

Or without Docker: `nix run github:secana/speichr`, which keeps its data in `./data`, or a static Linux
binary from the [releases](https://github.com/secana/speichr/releases).

Add the server to `nix.conf`, before `cache.nixos.org`, because Nix asks caches of equal priority in
this order:

```
substituters = https://cache.example.org https://cache.nixos.org
extra-trusted-public-keys = speichr-1:...
```

Paths from `cache.nixos.org` keep their original signature. Only your own builds are signed with the
key of the server. That key is generated at the first start.

speichr itself speaks plain HTTP. Put a reverse proxy with TLS in front of it: `speichr-agent` and
`speichr device` accept `http` only for a loopback host.

## Push your own builds

Every machine is a *device* with its own tokens: a `read` token to download and, if it pushes, a
`write` token. Create an admin token once, then add the devices, here on the server:

```sh
speichr user add-service admin-cli
export SPEICHR_ADMIN__TOKEN=$(speichr user token create admin-cli)

speichr device add laptop --write   # prints both tokens, only once
speichr device list
speichr device rotate laptop        # a new write token
speichr device revoke laptop
```

Run them with the settings (`-c`, environment) and in the working directory of the server, because
`speichr user` opens its database. With Docker that is
`docker exec -e SPEICHR_ADMIN__TOKEN speichr speichr ...`. The web UI manages devices without an admin
token. To run `speichr device` on another machine, set
`SPEICHR_ADMIN__SERVER_URL=https://cache.example.org`.

The agent reads its token at the start, so restart it after `rotate`: `systemctl restart speichr-agent`
on NixOS, `launchctl kickstart -k system/org.nixos.speichr-agent` on macOS.

The agent needs Nix 2.35 or newer on the machine. On NixOS releases with an older one, set
`nix.package`.

### NixOS and nix-darwin

The module sets the substituter and the key, installs the post-build hook and runs the agent. Add the
flake input `speichr.url = "github:secana/speichr";`, then configure the machine:

```nix
{
  imports = [ speichr.nixosModules.speichr-agent ]; # or darwinModules.speichr-agent
  services.speichr-agent = {
    enable = true;
    serverUrl = "https://cache.example.org";
    publicKey = "speichr-1:...";
    upload.tokenFile = "/run/secrets/speichr-token"; # the write token, readable by root only
  };
}
```

| Option | Meaning |
|---|---|
| `upload.enable` | `false` for a machine that only reads, it needs no token (default `true`) |
| `upload.parallelism` | uploads at the same time (default 4) |
| `upload.extraSettings` | further settings of the agent, for example `batch_size` |
| `netrcFile` | netrc file with the read token, see below |

Paths to secrets are strings, not Nix path literals, which would copy the secret into the store. The
module needs `nix.enable = true`. Do not let the `nixpkgs` input of speichr follow yours if you want
to reuse an agent that is already in your cache.

### Other systems

Build the agent with `nix build github:secana/speichr#speichr-agent`, write
`/etc/speichr-agent/config.toml` and run `speichr-agent -c /etc/speichr-agent/config.toml daemon` as
root:

```toml
server_url = "https://cache.example.org"
token_file = "/run/secrets/speichr-token"
```

Then set `post-build-hook` in `nix.conf` to an executable script. It must always exit 0, because a
failing hook fails the build:

```sh
#!/bin/sh
/path/to/speichr-agent -c /etc/speichr-agent/config.toml hook || true
exit 0
```

The hook only queues the paths, so builds do not wait for uploads. The queue survives restarts and
failed uploads are retried.

```sh
sudo speichr-agent push ./result --wait   # push by hand, with everything it needs
sudo speichr-agent status                 # queue, last success and last error
```

Without the module, add `-c /etc/speichr-agent/config.toml` to these commands.

## Private cache

Anyone who can reach the server can download by default. With `cache.require_read_token = true` every
download needs a read token. Nix takes it from the file named by `netrc-file` in `nix.conf`:

```
machine cache.example.org login laptop password speichr_...
```

Downloads with a token are also counted per device. A `write` token does not work for downloads.

## Web UI

The UI is only for admins. To log in with an admin token, create one on the server and paste it into
the login page:

```sh
speichr user add-service ops
speichr user token create ops
```

The login ends when the token is revoked (`speichr user token revoke <id>`). Set `auth.public_url` to the
`https` address of the server, so the session cookie is sent only over TLS.

For logins of several people, use an OpenID Connect provider such as Authentik, Authelia, Keycloak or
ZITADEL. It replaces the login with a token. Create a confidential client with the redirect URI
`https://cache.example.org/auth/callback` and the scopes `openid`, `profile` and `email`:

```toml
[auth]
enabled = true
public_url = "https://cache.example.org"
issuer = "https://auth.example.org/"
client_id = "speichr"
admins = ["alice"]   # user names of the provider
```

Set the secret as `SPEICHR_AUTH__CLIENT_SECRET`. A user in `admins` becomes
admin at the login while there is no admin yet; after that use `speichr user list`,
`speichr user grant <name>` and `speichr user revoke <name>`. Users appear in the list after their first
login. `revoke` also ends their sessions and admin tokens. A session lasts `auth.session_hours` (24).

## Configuration

Settings come from a TOML file (`-c <file>` or `SPEICHR_CONFIG_FILE`), environment variables
(`SPEICHR_<SECTION>__<FIELD>`, for example `SPEICHR_LOCAL__PORT=9000`) and flags (`--local-port 9000`),
later ones win. An unknown setting stops the start. `speichr config show` prints every value and
where it comes from. Secrets have no flag.

| Setting | Default | Meaning |
|---|---|---|
| `local.data_dir` | `./data`, image: `/data` | database, stored files and signing key |
| `local.address`, `local.port` | `0.0.0.0`, `8080` | where the server listens |
| `log.level`, `log.format` | `info`, `compact` | format `compact` or `json` |
| `cache.priority` | `40` | Nix asks caches with a lower value first |
| `cache.require_read_token` | `false` | refuse anonymous downloads |
| `signing.key_file` | generated in `data_dir` | your own key from `nix key generate-secret` |
| `upstream.urls`, `upstream.public_keys` | `cache.nixos.org` | caches to pull through, an empty `urls` turns it off |
| `upload.max_nar_size` | 8 GiB | largest upload, in bytes like all sizes |
| `upload.zstd_level` | `3` | 1 to 19, 1 is the fastest |
| `budget.upstream_max_bytes` | 20 GiB | limit for copies from upstream, the least recently used go first |
| `budget.own_max_bytes` | 20 GiB | limit for own builds, the oldest pushes go first |
| `gc.retention_days` | `30` | own builds are deleted this long after their last push |
| `gc.enabled` | `true` | run the collection every `gc.interval_hours` (24) |
| `s3.enabled` | `false` | store files in S3: `endpoint`, `region`, `bucket`, `access_key`, `secret_key` |
| `postgresql.enabled` | `false` | use PostgreSQL: `address`, `port`, `db`, `user`, `pwd` |
| `metrics.enabled` | `false` | Prometheus metrics at `/metrics` |
| `metrics.address` | none | serve the metrics on a listener of their own, for example `127.0.0.1:9090` |

The limits are checked once a minute, so leave some free space above them. Builds pushed within the
last 6 hours (`gc.grace_hours`) are never deleted. `speichr gc --dry-run` lists what a collection
would delete.

## Metrics

With `metrics.enabled = true` the server offers Prometheus metrics at `/metrics`. On the main port they
are as public as the cache; with `cache.require_read_token` they need a read token as bearer token.
Set `metrics.address` to serve them on a listener of their own instead, which needs no token:

```toml
[metrics]
enabled = true
address = "127.0.0.1:9090"
```

| Metric | Labels | Meaning |
|---|---|---|
| `speichr_narinfo_requests_total` | `result` | lookups: `own`, `upstream_copy`, `fetched`, `miss`, `error` |
| `speichr_nar_requests_total` | `result` | downloads: `stored`, `fetched`, `not_found`, `error` |
| `speichr_nar_served_bytes_total` | `origin` | bytes sent, `own` or `upstream` |
| `speichr_upstream_requests_total` | `kind`, `result` | requests to the upstream caches |
| `speichr_upstream_request_duration_seconds` | `kind` | their duration, a histogram |
| `speichr_uploads_total`, `speichr_pushes_total` | `device`, `result` | uploads and pushes of each device |
| `speichr_upload_nar_bytes_total` | `device` | uploaded bytes, uncompressed |
| `speichr_device_nar_served_bytes_total` | `device` | bytes downloaded with a token of the device |
| `speichr_stored_bytes`, `speichr_stored_paths` | `origin` | what the store holds |
| `speichr_budget_own_max_bytes`, `speichr_budget_upstream_max_bytes` | | the configured limits |
| `speichr_budget_own_over_target` | | 1 if recent builds alone exceed the target, then raise the limit |
| `speichr_gc_last_success_timestamp_seconds` | | last successful garbage collection |
| `speichr_budget_last_success_timestamp_seconds` | | last successful check of the limits |

`/metrics` lists all of them with a description. The counters start at 0 with the server; the web UI
shows totals across restarts. The hit ratio, for example:

```promql
sum(rate(speichr_narinfo_requests_total{result=~"own|upstream_copy"}[1h]))
  / sum(rate(speichr_narinfo_requests_total{result!="error"}[1h]))
```

[`contrib/`](contrib) has a Grafana dashboard to import (`grafana-dashboard.json`) and alert rules for
Prometheus (`prometheus-rules.yaml`). The rules expect the scrape job to be named `speichr`.

## HTTP API

What the web UI shows and changes also works from scripts, with an admin token as bearer token. Admins
create their own on the Account page, or with `speichr user token create`; `speichr user token list`
and `speichr user token revoke <id>` manage them.

```sh
curl -H "Authorization: Bearer $SPEICHR_ADMIN__TOKEN" https://cache.example.org/api/v1/ui/overview
```

| Route | Purpose |
|---|---|
| `GET /api/v1/ui/overview` | sizes, requests and recent pushes |
| `GET /api/v1/ui/devices`, `/devices/<id>` | devices and their tokens, never the secrets |
| `GET /api/v1/ui/paths?q=<text>`, `/paths/<hash>` | search and details of paths |
| `POST /api/v1/admin/devices` | add a device: `{"name": "laptop", "write": true}` |
| `POST /api/v1/admin/devices/<id>/revoke` | revoke a device |
| `POST /api/v1/admin/devices/<id>/tokens` | add a token: `{"scope": "read", "label": "ci"}` |
| `POST /api/v1/admin/tokens/<id>/rotate`, `/revoke` | replace or revoke a token |

The agent uploads with a `write` token through `/api/v1/uploads/` and `/api/v1/pushes`. The request and
response types of all routes are in [`crates/api`](crates/api).

## Operation

- **Backup:** save the database and the stored files together, they only work as a pair. Keep a copy
  of `signing.key`: your machines trust it.
- **S3:** add a lifecycle rule that removes incomplete multipart uploads.
- **Health:** `/health/live` and `/health/ready`.

## Verify a release

The image and the binaries of every release after 1.0.0 have signed build attestations. Each binary has
an SBOM (CycloneDX) beside it in the release, with the crates and the npm packages that are in it. Check
with the [GitHub CLI](https://cli.github.com) that they were built by this repository:

```sh
gh attestation verify oci://ghcr.io/secana/speichr:<version> --repo secana/speichr
gh attestation verify speichr-<version>-linux-amd64 --repo secana/speichr
```

`--predicate-type https://cyclonedx.org/bom --format json --jq '.[0].verificationResult.statement.predicate'`
prints the signed SBOM.

## Development

```sh
nix develop
just --list
just run      # build the UI and start the server
just test     # needs Docker for PostgreSQL and S3
just lint
just image    # container image speichr:local
```

[k-releaser](https://github.com/secana/k-releaser) keeps a pull request open with the next version and its
changelog. Merging it sets the tag `v<version>` and drafts the release; the workflow of the tag adds the
image and the binaries and publishes the draft.

To use the UI without a login:
`SPEICHR_LOCAL__ADDRESS=127.0.0.1 SPEICHR_AUTH__DEV_USER=dev just run`.

## License

[MIT](LICENSE)
