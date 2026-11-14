# syntax=docker/dockerfile:1.7
FROM node:24.13.1-bookworm-slim@sha256:a81a03dd965b4052269a57fac857004022b522a4bf06e7a739e25e18bce45af2 AS web
WORKDIR /src/web
COPY apps/studio/web/package.json apps/studio/web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY apps/studio/web ./
# The web app imports the eval contracts and each eval's results from outside its own
# directory. Copy every one, so a new eval family does not break this build.
COPY apps/studio/docs/*-eval-contracts.md /src/docs/
COPY apps/studio/evals /src/evals
RUN npm run build

FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS backend
WORKDIR /src/apps/studio/server
COPY packages/github-authority /src/packages/github-authority
COPY packages/identity /src/packages/identity
COPY packages/provider-library /src/packages/provider-library
COPY packages/sandbox-credential-relay/Cargo.toml packages/sandbox-credential-relay/build.rs /src/packages/sandbox-credential-relay/
COPY packages/sandbox-credential-relay/src /src/packages/sandbox-credential-relay/src
COPY packages/sandbox-credential-relay/proto /src/packages/sandbox-credential-relay/proto
COPY packages/product-inventory /src/packages/product-inventory
# Cargo resolves this dev-dependency's manifest and targets without compiling it.
# provider-library's build script also reads its protocol definitions.
COPY packages/sandbox-access/Cargo.toml packages/sandbox-access/build.rs /src/packages/sandbox-access/
COPY packages/sandbox-access/src/lib.rs /src/packages/sandbox-access/src/lib.rs
COPY packages/sandbox-access/proto /src/packages/sandbox-access/proto
COPY packages/platform-telemetry /src/packages/platform-telemetry
COPY apps/agent/extensions/sandbox-network-profile /src/apps/agent/extensions/sandbox-network-profile
COPY apps/agent/extensions/sandbox-placement-policy /src/apps/agent/extensions/sandbox-placement-policy
COPY apps/agent/extensions/service-lifecycle /src/apps/agent/extensions/service-lifecycle
COPY apps/studio/server/Cargo.toml apps/studio/server/Cargo.lock ./
COPY apps/studio/server/crates ./crates
COPY apps/studio/server/src ./src
COPY apps/studio/web/chatgpt-view-version /src/apps/studio/web/chatgpt-view-version
# Source snapshots can preserve mtimes older than the shared Cargo target cache.
# Refresh copied inputs when this layer runs so Cargo recompiles the current source.
# Each architecture keeps its own caches, so AMD64 and ARM64 builds neither wait on
# one another's lock nor evict one another's objects.
# The source commit is stamped after this layer (see runtime), so a commit that changes no
# backend input reuses this compile.
ARG TARGETARCH
RUN --mount=type=cache,id=studio-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=studio-cargo-target-${TARGETARCH},target=/src/apps/studio/server/target,sharing=locked \
    test -n "$TARGETARCH" && find /src -path /src/apps/studio/server/target -prune -o -type f -exec touch {} + \
    && cargo build --release --locked && cp target/release/studio /studio

FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git python3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=backend /studio /usr/local/bin/studio
COPY --from=web /src/web/dist /app/web
COPY packages/dependency-preparation/preparation.py /usr/local/lib/system/dependency-preparation/preparation.py
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
# Studio reports this revision in its error telemetry; it reads the sidecar beside its
# executable. Keep this last so only this small layer changes from commit to commit.
ARG SYSTEM_SOURCE_COMMIT
RUN if [ -n "$SYSTEM_SOURCE_COMMIT" ]; then printf '%s\n' "$SYSTEM_SOURCE_COMMIT" > /usr/local/bin/studio.revision; fi
USER 10001:10001
ENV STUDIO_BIND=0.0.0.0:8080 STUDIO_WEB_DIR=/app/web
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/studio"]
