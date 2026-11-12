# Build context: repository root. Inputs are qualified immutable image identities.
ARG BUILDER_IMAGE=rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e
FROM ${BUILDER_IMAGE} AS helper_build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY packages/system ./packages/system
COPY packages/identity ./packages/identity
COPY packages/provider-library ./packages/provider-library
COPY packages/product-inventory ./packages/product-inventory
COPY packages/github-authority ./packages/github-authority
COPY apps/cli ./apps/cli
COPY delivery ./delivery
COPY discovery ./discovery
COPY releases ./releases
COPY signals ./signals
COPY sandboxes ./sandboxes
COPY foundations ./foundations
COPY distribution ./distribution
COPY examples ./examples
COPY contracts/examples.json ./contracts/examples.json
COPY apps/studio/server/src/system_updates/wire.rs ./apps/studio/server/src/system_updates/wire.rs
COPY apps/studio/deploy/identity/launch-studio.py ./apps/studio/deploy/identity/launch-studio.py
COPY apps/studio/server/examples/provider-sign-in/policy.yaml ./apps/studio/server/examples/provider-sign-in/policy.yaml
COPY apps/studio/server/examples/team-workspace/policy.yaml ./apps/studio/server/examples/team-workspace/policy.yaml
COPY apps/studio/server/examples/thread-minion/policy.yaml ./apps/studio/server/examples/thread-minion/policy.yaml
# The registry and target caches outlive this layer, one pair per architecture, so a
# source change recompiles the changed crates instead of every dependency. The binary
# leaves the target cache in the same step. Source snapshots can preserve mtimes
# older than the cached target; refresh them so Cargo recompiles the current source.
ARG TARGETARCH
RUN --mount=type=cache,id=discovery-host-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=discovery-host-cargo-target-${TARGETARCH},target=/build/target,sharing=locked \
    test -n "$TARGETARCH" \
    && find /build -path /build/target -prune -o -type f -exec touch {} + \
    && cargo build --locked --release --bin system --target-dir /build/target \
    && mkdir /out \
    && cp target/release/system /out/
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libgcc-s1 curl python3 util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY --from=native_package / /opt/system-agent
COPY --from=helper_build /out/system /usr/local/bin/system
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
