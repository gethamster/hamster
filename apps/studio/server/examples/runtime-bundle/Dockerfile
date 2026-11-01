# syntax=docker/dockerfile:1.7
# Build from a clean System tree with its pinned Adam checkout in ./adam.
ARG STUDIO_IMAGE
FROM ${STUDIO_IMAGE} AS web
FROM rust:1.99-alpine@sha256:7e9e2d068a107a2adafd19930011178d14a78326053cd4c3a9f7ad3fd049557d AS builder
RUN apk add --no-cache build-base cmake perl pkgconf openssl-dev openssl-libs-static zlib-static python3
ENV OPENSSL_STATIC=1 PKG_CONFIG_ALL_STATIC=1
WORKDIR /src
COPY adam adam
COPY adam-override.toml adam-override.toml
COPY packages/identity packages/identity
COPY apps/agent apps/agent
COPY apps/studio/server apps/studio/server
ARG SOURCE_COMMIT
RUN --mount=type=cache,id=system-bundle-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=system-bundle-build,target=/build \
    cargo build --config /src/adam-override.toml --manifest-path apps/agent/Cargo.toml --release --bin system-agent --target-dir /build \
 && cargo build --manifest-path apps/studio/server/Cargo.toml --release --bin studio --target-dir /build \
 && cargo install ripgrep --version 14.1.1 --locked --root /out/tools --target-dir /build/rg \
 && mkdir -p /out/bundle/bin /out/bundle/chief /out/bundle/minion \
 && cp /build/release/system-agent /out/bundle/bin/ \
 && cp /build/release/studio /out/studio \
 && cp /out/tools/bin/rg /out/bundle/bin/rg \
 && strip /out/studio /out/bundle/bin/*
RUN SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER=vertex SYSTEM_AGENT_MODEL_ID=gemini-4-argon SYSTEM_AGENT_SANDBOX_BACKEND=process \
    /out/bundle/bin/system-agent adam-compile apps/agent \
 && SYSTEM_AGENT_ROLE=delivery SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER=vertex SYSTEM_AGENT_MODEL_ID=gemini-4-argon SYSTEM_AGENT_SANDBOX_BACKEND=process \
    /out/bundle/bin/system-agent adam-compile apps/agent/delivery \
 && cp -R apps/agent/.adam /out/bundle/chief/ \
 && cp -R apps/agent/delivery/.adam /out/bundle/minion/ \
 && cp apps/studio/server/examples/thread-minion/entry.sh /out/bundle/entry.sh
RUN SOURCE_COMMIT="$SOURCE_COMMIT" python3 - <<'PY'
import hashlib,json,os,pathlib
root=pathlib.Path('/out/bundle')
files={p.relative_to(root).as_posix():hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(root.rglob('*')) if p.is_file()}
(root/'manifest.json').write_text(json.dumps({'schemaVersion':1,'sourceCommit':os.environ['SOURCE_COMMIT'],'files':files},sort_keys=True))
PY
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates openssh-client && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid 10001 system-runtime \
 && useradd --uid 10001 --gid 10001 --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin system-runtime
COPY --from=builder /out/bundle /opt/system-runtime
COPY --from=builder /out/studio /usr/local/bin/studio
COPY openshell /usr/local/bin/openshell
ARG OPENSHELL_SHA256
RUN echo "$OPENSHELL_SHA256  /usr/local/bin/openshell" | sha256sum -c - && chmod 755 /usr/local/bin/openshell
COPY --from=web /app/web /app/web
ENV STUDIO_WEB_DIR=/app/web
ENTRYPOINT ["/usr/local/bin/studio"]
