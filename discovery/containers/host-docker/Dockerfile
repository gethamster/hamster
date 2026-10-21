# Build context: repository root. Inputs are qualified immutable image identities.
ARG DISCOVERY_IMAGE
ARG RUNS_IMAGE
ARG BUILDER_IMAGE=rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e
FROM ${DISCOVERY_IMAGE} AS discovery
FROM ${RUNS_IMAGE} AS runs
FROM ${BUILDER_IMAGE} AS helper_build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY packages/system ./packages/system
COPY apps/cli ./apps/cli
COPY delivery ./delivery
COPY discovery ./discovery
COPY releases ./releases
COPY signals ./signals
COPY sandboxes ./sandboxes
COPY foundations ./foundations
COPY distribution ./distribution
COPY examples ./examples
RUN cargo build --locked --release --bin system
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl python3 util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=discovery /usr/local/bin/branch-agent /usr/local/bin/branch-agent
COPY --from=discovery /app /app
COPY --from=runs /usr/local/bin/adam-runs-server /usr/local/bin/adam-runs-server
COPY --from=native_package / /opt/system-agent
COPY --from=helper_build /build/target/release/system /usr/local/bin/system
COPY apps/agent/scripts/native_package.py /usr/local/lib/system/native_package.py
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY discovery/containers/host-docker/entrypoint.sh /usr/local/bin/system-discovery
RUN chmod 755 /usr/local/bin/system-discovery
ARG NATIVE_PACKAGE_MANIFEST_SHA256
ARG SYSTEM_SOURCE_COMMIT
RUN /usr/local/bin/system runtime verify-native --package /opt/system-agent --manifest-sha256 "$NATIVE_PACKAGE_MANIFEST_SHA256" --source-commit "$SYSTEM_SOURCE_COMMIT"
# The credential-free snapshot must be readable by the scoped host-state owner.
# Keep archive/file identities intact; runtime writes belong outside this tree.
RUN find /opt/system-agent -type d -exec chmod 0555 {} +
RUN PYTHONDONTWRITEBYTECODE=1 setpriv --reuid=65534 --regid=65534 --clear-groups /usr/local/bin/system runtime verify-native --package /opt/system-agent --manifest-sha256 "$NATIVE_PACKAGE_MANIFEST_SHA256" --source-commit "$SYSTEM_SOURCE_COMMIT"
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-discovery"]
