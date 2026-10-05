# Build context: repository root. Inputs are qualified immutable image identities.
ARG DELIVERY_IMAGE
ARG BRIDGE_IMAGE
ARG BUILDER_IMAGE=rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e
FROM ${DELIVERY_IMAGE} AS delivery
FROM ${BRIDGE_IMAGE} AS bridge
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
RUN cargo build --locked --release --bin system-worker --bin system-admission
FROM ${DELIVERY_IMAGE} AS runtime
USER root
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=helper_build /build/target/release/system-worker /usr/local/bin/system-worker
COPY --from=helper_build /build/target/release/system-admission /usr/local/bin/system-admission
COPY --from=bridge /usr/local/bin/horde-bridge /usr/local/bin/horde-bridge
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY delivery/containers/host-docker/workspace.sh /usr/local/lib/system/workspace.sh
COPY delivery/containers/host-docker/entrypoint.sh /usr/local/bin/system-delivery
RUN chmod 755 /usr/local/bin/system-delivery
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-delivery"]
