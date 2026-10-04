# Build context: repository root. ClickStack app image supplies its native Node dependencies.
ARG SIGNALS_IMAGE
ARG CLICKSTACK_IMAGE=docker.hyperdx.io/hyperdx/hyperdx@sha256:619783ca66d6c81f72a0106f4013d65865ac42e064491b19c0019ffec268f316
FROM ${SIGNALS_IMAGE} AS signals
FROM ${CLICKSTACK_IMAGE} AS runtime
USER root
COPY --from=signals /signals /signals
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY signals/containers/host-docker/entrypoint.sh /usr/local/bin/system-signals
RUN apk add --no-cache su-exec && chmod 755 /usr/local/bin/system-signals && mkdir -p /data && chown -R 65532:65532 /data /app /etc/local
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-signals"]
