ARG BUILD_IMAGE
ARG RUNTIME_IMAGE
FROM ${BUILD_IMAGE} AS build
WORKDIR /build
COPY packages/model-broker ./packages/model-broker
COPY apps/agent/src/web_research/openrouter_search_fixture.rs ./apps/agent/src/web_research/openrouter_search_fixture.rs
COPY apps/agent/extensions/model-federation ./apps/agent/extensions/model-federation
COPY apps/agent/extensions/otlp-export ./apps/agent/extensions/otlp-export
COPY apps/agent/extensions/service-lifecycle ./apps/agent/extensions/service-lifecycle
COPY packages/provider-library ./packages/provider-library
COPY packages/sandbox-access/proto ./packages/sandbox-access/proto
# The registry and target caches outlive this layer, one pair per architecture, so a
# source change recompiles these crates instead of every dependency. The binary
# leaves the target cache in the same step. Source snapshots can preserve mtimes
# older than the cached target; refresh them so Cargo recompiles the current source.
ARG TARGETARCH
RUN --mount=type=cache,id=model-broker-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=model-broker-cargo-target-${TARGETARCH},target=/build/target,sharing=locked \
    test -n "$TARGETARCH" \
    && find /build -path /build/target -prune -o -type f -exec touch {} + \
    && cargo build --locked --release --manifest-path packages/model-broker/Cargo.toml --target-dir /build/target \
    && mkdir /out \
    && cp target/release/system-model-broker /out/

FROM ${RUNTIME_IMAGE}
COPY --from=build /out/system-model-broker /usr/local/bin/system-model-broker
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/system-model-broker"]
