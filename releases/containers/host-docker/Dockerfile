# Build context: repository root. Inputs are qualified immutable image identities.
ARG RELEASES_IMAGE
ARG REGISTRY_IMAGE
FROM ${RELEASES_IMAGE} AS releases
FROM ${REGISTRY_IMAGE} AS registry
FROM ${RELEASES_IMAGE} AS runtime
USER root
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl python3 util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=registry /bin/registry /usr/local/bin/registry
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY releases/containers/host-docker/entrypoint.sh /usr/local/bin/system-releases
RUN chmod 755 /usr/local/bin/system-releases
COPY releases/containers/host-docker/registry.yml /etc/docker/registry/config.yml
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-releases"]
