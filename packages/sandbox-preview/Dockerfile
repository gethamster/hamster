ARG BUILD_IMAGE
ARG RUNTIME_IMAGE
ARG WEB_BUILD_IMAGE
FROM ${WEB_BUILD_IMAGE} AS web
WORKDIR /build
COPY apps/studio/web/package.json apps/studio/web/package-lock.json ./apps/studio/web/
RUN --mount=type=cache,id=sandbox-preview-npm,target=/root/.npm \
    cd apps/studio/web && npm ci --no-audit --no-fund
COPY apps/studio/web/tsconfig.json ./apps/studio/web/
COPY apps/studio/web/src ./apps/studio/web/src
COPY packages/sandbox-preview/web ./packages/sandbox-preview/web
RUN node packages/sandbox-preview/web/build.mjs
RUN apps/studio/web/node_modules/.bin/tsc --project packages/sandbox-preview/web/tsconfig.json

FROM ${BUILD_IMAGE} AS build
WORKDIR /build
COPY apps/agent/extensions/service-lifecycle ./apps/agent/extensions/service-lifecycle
COPY packages/identity ./packages/identity
COPY packages/platform-telemetry ./packages/platform-telemetry
COPY packages/sandbox-access/proto ./packages/sandbox-access/proto
COPY packages/sandbox-preview ./packages/sandbox-preview
# The registry and target caches outlive this layer, one pair per architecture, so a
# source change recompiles these crates instead of every dependency. The binary
# leaves the target cache in the same step. Source snapshots can preserve mtimes
# older than the cached target; refresh them so Cargo recompiles the current source.
ARG TARGETARCH
RUN --mount=type=cache,id=sandbox-preview-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=sandbox-preview-cargo-target-${TARGETARCH},target=/build/target,sharing=locked \
    test -n "$TARGETARCH" \
    && find /build -path /build/target -prune -o -type f -exec touch {} + \
    && cargo build --locked --release --manifest-path packages/sandbox-preview/Cargo.toml --target-dir /build/target \
    && mkdir /out && cp target/release/system-sandbox-preview /out/

FROM ${RUNTIME_IMAGE}
COPY --from=build /out/system-sandbox-preview /usr/local/bin/system-sandbox-preview
COPY --from=web /build/packages/sandbox-preview/web/dist /app/web
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
USER 65532:65532
EXPOSE 8080 8081
ENTRYPOINT ["/usr/local/bin/system-sandbox-preview"]
