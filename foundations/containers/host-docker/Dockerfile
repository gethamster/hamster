# Build context: repository root. Inputs are qualified immutable image identities.
ARG WALGIT_IMAGE
ARG RUSTFS_IMAGE
FROM ${WALGIT_IMAGE} AS walgit
FROM ${RUSTFS_IMAGE} AS rustfs
FROM debian:trixie-slim@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl git util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && git --version \
    && git init --bare /tmp/git-runtime-probe \
    && git -C /tmp/git-runtime-probe -c pack.allowPackReuse=multi pack-objects --stdout </dev/null >/dev/null \
    && rm -rf /tmp/git-runtime-probe
COPY --from=walgit /usr/local/bin/walgit-server /usr/local/bin/walgit-server
COPY --from=rustfs /usr/bin/rustfs /usr/local/bin/rustfs
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY foundations/containers/host-docker/entrypoint.sh /usr/local/bin/system-foundations
RUN chmod 755 /usr/local/bin/system-foundations
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-foundations"]
