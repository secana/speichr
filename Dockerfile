# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# The Dockerfile frontend above is pinned by the digest of its multi-platform
# index (the tag stays for reading).
#
# The image compiles nothing. It takes two named build contexts:
#   binaries  dist/server, the static binaries of `just server-build` and the
#             SBOM of the UI
#   ca        the CA bundle of the flake's `cacert` package
# `just image` builds it for the local platform.

# An empty data directory, so that a named volume mounted there takes the
# owner of the server's user instead of root.
FROM scratch AS data
WORKDIR /data

# The image holds the binary, the CA bundle and the SBOM of the UI and nothing
# else: no shell, no distribution packages. The binary names its crates itself,
# the SBOM adds the npm packages for scanners. Rust's TLS stacks find the bundle
# at /etc/ssl/certs/ca-certificates.crt. The server needs no passwd entry, home
# directory or writable directory besides /data, which the image creates for the
# server's user, and /tmp, which the deployment mounts.
FROM scratch AS server
ARG TARGETARCH
COPY --from=ca --chmod=a=r ca-no-trust-rules-bundle.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=binaries --chmod=0755 linux_${TARGETARCH}/speichr /usr/local/bin/speichr
COPY --from=binaries --chmod=a=r speichr-ui.cdx.json /usr/share/speichr/sbom/speichr-ui.cdx.json
COPY --from=data --chown=10001:10001 /data /data
USER 10001:10001
EXPOSE 8080
ENV SPEICHR_LOCAL__DATA_DIR=/data
ENTRYPOINT ["/usr/local/bin/speichr"]
