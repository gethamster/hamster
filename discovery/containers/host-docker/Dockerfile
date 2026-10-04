# Build context: repository root. Inputs are qualified immutable image identities.
ARG DISCOVERY_IMAGE
ARG RUNS_IMAGE
FROM ${DISCOVERY_IMAGE} AS discovery
FROM ${RUNS_IMAGE} AS runs
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl python3 util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=discovery /usr/local/bin/branch-agent /usr/local/bin/branch-agent
COPY --from=discovery /app /app
COPY --from=runs /usr/local/bin/adam-runs-server /usr/local/bin/adam-runs-server
COPY --from=native_package / /opt/system-agent
COPY distribution/runtime/environment.py /usr/local/lib/system/environment.py
COPY apps/agent/scripts/native_package.py /usr/local/lib/system/native_package.py
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY discovery/containers/host-docker/entrypoint.sh /usr/local/bin/system-discovery
RUN chmod 755 /usr/local/bin/system-discovery
ARG NATIVE_PACKAGE_MANIFEST_SHA256
ARG SYSTEM_SOURCE_COMMIT
RUN python3 /usr/local/lib/system/native_package.py verify --package /opt/system-agent --manifest-sha256 "$NATIVE_PACKAGE_MANIFEST_SHA256" \
    && python3 -c 'import json,sys; m=json.load(open("/opt/system-agent/manifest.json")); assert m["platform"]["os"]=="Linux" and m["platform"]["architecture"]=="aarch64" and m["source"]["gitCommit"]==sys.argv[1] and not m["source"]["dirty"]' "$SYSTEM_SOURCE_COMMIT"
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-discovery"]
