# Build context: repository root. Inputs are qualified immutable image identities.
ARG RELEASES_IMAGE
ARG REGISTRY_IMAGE
FROM ${RELEASES_IMAGE} AS releases
FROM ${REGISTRY_IMAGE} AS registry
FROM docker:28.3.3-cli@sha256:0135662b510037ea581d99c2e5929c5e01185139c0b86986a418bd4da0b98a44 AS docker_cli
FROM ${RELEASES_IMAGE} AS runtime
USER root
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /home/releases \
    && chown 10001:10001 /home/releases
ENV HOME=/home/releases
COPY --from=registry /bin/registry /usr/local/bin/registry
COPY --from=docker_cli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker_cli /usr/local/libexec/docker/cli-plugins /usr/local/libexec/docker/cli-plugins
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY releases/containers/host-docker/entrypoint.sh /usr/local/bin/system-releases
RUN chmod 755 /usr/local/bin/system-releases
COPY releases/containers/host-docker/registry.yml /etc/docker/registry/config.yml
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-releases"]
