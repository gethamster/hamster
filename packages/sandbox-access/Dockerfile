ARG BUILD_IMAGE
ARG RUNTIME_IMAGE
FROM ${BUILD_IMAGE} AS build
WORKDIR /build
COPY packages/github-authority ./packages/github-authority
COPY packages/identity ./packages/identity
COPY packages/platform-telemetry ./packages/platform-telemetry
COPY packages/provider-library ./packages/provider-library
COPY packages/sandbox-access ./packages/sandbox-access
COPY packages/sandbox-credential-relay ./packages/sandbox-credential-relay
COPY apps/agent/extensions/sandbox-network-profile ./apps/agent/extensions/sandbox-network-profile
COPY apps/agent/extensions/sandbox-placement-policy ./apps/agent/extensions/sandbox-placement-policy
COPY apps/agent/extensions/service-lifecycle ./apps/agent/extensions/service-lifecycle
# Enrollment imports these provider profiles; the access binary compiles them in.
COPY apps/studio/server/examples/thread-minion/github-user.profile.yaml ./apps/studio/server/examples/thread-minion/github-user.profile.yaml
COPY apps/studio/server/examples/thread-minion/github-installation.profile.yaml ./apps/studio/server/examples/thread-minion/github-installation.profile.yaml
COPY apps/studio/server/examples/thread-minion/hosted-vertex.profile.yaml ./apps/studio/server/examples/thread-minion/hosted-vertex.profile.yaml
# The registry and target caches outlive this layer, one pair per architecture, so a
# source change recompiles these crates instead of every dependency. The binaries
# leave the target cache in the same step. Source snapshots can preserve mtimes
# older than the cached target; refresh them so Cargo recompiles the current source.
ARG TARGETARCH
RUN --mount=type=cache,id=sandbox-access-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=sandbox-access-cargo-target-${TARGETARCH},target=/build/target,sharing=locked \
    test -n "$TARGETARCH" \
    && find /build -path /build/target -prune -o -type f -exec touch {} + \
    && cargo build --locked --release --manifest-path packages/sandbox-access/Cargo.toml --target-dir /build/target \
    && cargo build --locked --release --manifest-path packages/sandbox-credential-relay/Cargo.toml --target-dir /build/target \
    && mkdir /out \
    && cp target/release/system-sandbox-access target/release/system-sandbox-credential-relay /out/

FROM ${RUNTIME_IMAGE}
COPY --from=build /out/system-sandbox-access /usr/local/bin/system-sandbox-access
COPY --from=build /out/system-sandbox-credential-relay /usr/local/bin/system-sandbox-credential-relay
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/system-sandbox-access"]
