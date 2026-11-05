# syntax=docker/dockerfile:1.7
# System environment images, placed only by the lifecycle owner:
#   --target thread-minion   one sandbox per thread (Delivery, coding harnesses, apps)
#   --target team-workspace  one shared sandbox per project (Chief / Discovery)
#
# Always a release build with the model profile from build arguments. The source is
# either the verified Git bundles a release pipeline supplies (SOURCE=bundles, the
# default; context: system.bundle and sdk.bundle) or the working tree `cargo dev`
# builds (SOURCE=checkout; context: the System checkout plus named contexts `adam`
# and `override`). Both produce the same layout. TARGETARCH selects amd64 or arm64.
ARG SOURCE=bundles

FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS base
ENV RUSTUP_TOOLCHAIN=1.99.0
WORKDIR /src

FROM base AS source-checkout
COPY --from=override adam-override.toml adam-override.toml
COPY --from=adam . adam
COPY packages/identity system/packages/identity
COPY apps/agent system/apps/agent
COPY apps/studio/server/examples/thread-minion/entry.sh system/apps/studio/server/examples/thread-minion/entry.sh
COPY apps/studio/server/examples/thread-minion/app system/apps/studio/server/examples/thread-minion/app

FROM base AS source-bundles
ARG SYSTEM_SOURCE_COMMIT
COPY system.bundle sdk.bundle /inputs/
RUN test -n "$SYSTEM_SOURCE_COMMIT" \
 && git clone --quiet /inputs/system.bundle system \
 && test "$(git -C system rev-parse HEAD)" = "$SYSTEM_SOURCE_COMMIT" \
 && test -z "$(git -C system status --porcelain)" \
 && git clone --quiet --mirror /inputs/sdk.bundle /sdk.git \
 && git config --global url.file:///sdk.git.insteadOf https://github.com/gethamster/adam.git \
 && rev=$(sed -n 's|.*adam.git?rev=\([0-9a-f]\{40\}\)#.*|\1|p' system/apps/agent/Cargo.lock | head -1) \
 && test -n "$rev" && git clone --quiet /sdk.git adam && git -C adam checkout --quiet "$rev" \
 && : > adam-override.toml

FROM source-${SOURCE} AS source

FROM source AS builder
ARG MODEL_PROVIDER
ARG MODEL_ID
# `cargo dev` passes 1: an edit then recompiles System's crates in ~15 s instead of ~50 s.
# Releases keep Cargo's release default (0).
ARG CARGO_INCREMENTAL=0
RUN test -n "$MODEL_PROVIDER" && test -n "$MODEL_ID"
# Not --locked: a checkout build patches only Adam's lockfile entries to the copied source.
RUN --mount=type=cache,id=system-environment-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=system-environment-target,target=/build/target \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --release --config "$PWD/adam-override.toml" \
      --manifest-path system/apps/agent/Cargo.toml --bin system-agent --target-dir /build/target \
 && cargo build --release --manifest-path adam/Cargo.toml --locked -p adam-sandbox-openshell \
      --bin adam-openshell-file --target-dir /build/target \
 && mkdir -p /out && cp /build/target/release/system-agent /build/target/release/adam-openshell-file /out/
# Authored definitions for in-sandbox placement: Delivery for threads, Discovery for the
# team workspace, both with the configured model and the local process backend.
RUN export SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER="$MODEL_PROVIDER" \
      SYSTEM_AGENT_MODEL_ID="$MODEL_ID" SYSTEM_AGENT_SANDBOX_BACKEND=process \
 && SYSTEM_AGENT_ROLE=delivery /out/system-agent adam-compile system/apps/agent/delivery \
 && mkdir -p /out/delivery /out/discovery && cp -R system/apps/agent/delivery/.adam /out/delivery/.adam \
 && /out/system-agent adam-compile system/apps/agent \
 && cp -R system/apps/agent/.adam /out/discovery/.adam \
 && printf "SYSTEM_AGENT_MODEL_PROVIDER='%s'\nSYSTEM_AGENT_MODEL_ID='%s'\n" "$MODEL_PROVIDER" "$MODEL_ID" > /out/model.env
RUN find system/packages/identity/src system/apps/agent/src system/apps/agent/extensions \
      system/apps/agent/agent system/apps/agent/delivery \
      adam/crates -type f \( -name "*.rs" -o -name "*.md" -o -name "Cargo.toml" \) -print0 \
    | sort -z | xargs -0 sha256sum > /out/source.sha256 \
 && sha256sum adam-override.toml system/packages/identity/Cargo.toml system/apps/agent/Cargo.toml \
      system/apps/agent/Cargo.lock adam/Cargo.lock >> /out/source.sha256 \
 && sha256sum /out/system-agent /out/adam-openshell-file > /out/binary.sha256 \
 && cp -R system/apps/studio/server/examples/thread-minion/app /out/app \
 && cp system/apps/studio/server/examples/thread-minion/entry.sh /out/entry.sh

# Pinned coding harnesses and a Node runtime for the native architecture.
# Archive digests pin the registry and official upstream artifacts.
FROM base AS tools
ARG TARGETARCH
RUN set -eu; mkdir -p /tools /x; cd /x; \
    case "$TARGETARCH" in \
      amd64) npm=x64 musl=x86_64-unknown-linux-musl \
        claude=a23e791cbf6e6ac2d6cf29b97993600bcc729343741f8870f1674dd03783b8096aba1b367788619105597112af25aac1077ec853d6db1065d9c2dba1b1ec7a11 \
        codex=bb045a3acad8a202d085cc4033f1a8796af0d1021610c468edcf6033cb0a02f89591940796ef6444b2793e4b9f6d5f800468f2660230885749d0b089d0de9ef3 \
        node=9aa8e9d2298ab68c600bd6fb86a6c13bce11a4eca1ba9b39d79fa021755d7c37 ;; \
      arm64) npm=arm64 musl=aarch64-unknown-linux-musl \
        claude=d8162b01872be6af661bfeea0fc34df0c9e1f182ef5b5723e8ef568cb5c78783a8ada03ebe3c006243fb74cc865d0fe7416ff2770e3cde3f06f75766b0c0573c \
        codex=207dbf47ee0e6ab8c6bec01fd659777ddc8bc2b3e060b977bb3a7abbd0b20fdb23d8bc3e5620d27b74016551dd70726cd1e22264583a5a9adcbb2e024596941b \
        node=1bf1eb9ee63ffc4e5d324c0b9b62cf4a289f44332dfef9607cea1a0d9596ba6f ;; \
      *) echo "unsupported architecture $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSLo claude.tgz "https://registry.npmjs.org/@anthropic-ai/claude-code-linux-$npm/-/claude-code-linux-$npm-2.1.312.tgz"; \
    echo "$claude  claude.tgz" | sha512sum -c -; \
    curl -fsSLo codex.tgz "https://registry.npmjs.org/@openai/codex/-/codex-0.163.0-linux-$npm.tgz"; \
    echo "$codex  codex.tgz" | sha512sum -c -; \
    curl -fsSLo node.tar.xz "https://nodejs.org/dist/v22.22.0/node-v22.22.0-linux-$npm.tar.xz"; \
    echo "$node  node.tar.xz" | sha256sum -c -; \
    tar -xzf claude.tgz package/claude && mv package/claude /tools/claude; \
    tar -xzf codex.tgz "package/vendor/$musl/bin/codex" "package/vendor/$musl/bin/codex-code-mode-host" "package/vendor/$musl/codex-path/rg"; \
    mv "package/vendor/$musl/bin/codex" "package/vendor/$musl/bin/codex-code-mode-host" "package/vendor/$musl/codex-path/rg" /tools/; \
    tar -xJf node.tar.xz "node-v22.22.0-linux-$npm/bin/node" && mv "node-v22.22.0-linux-$npm/bin/node" /tools/node; \
    cd /tools && sha256sum claude codex codex-code-mode-host rg node > tools.sha256

RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) cursor_arch=x64; digest=3b475c18ac93af2141892088a14b6c06858a0427608f745cd7bf276dac45bbae ;; \
      arm64) cursor_arch=arm64; digest=26949ec9fae95fdbdc02edf29a7e21065a26b911a7a305455d0e7c35a0a84b3f ;; \
      *) exit 1 ;; \
    esac; \
    curl -fsSLo /tmp/cursor.tgz "https://downloads.cursor.com/lab/2026.03.18-f6873f7/linux/$cursor_arch/agent-cli-package.tar.gz"; \
    echo "$digest  /tmp/cursor.tgz" | sha256sum -c -; \
    mkdir -p /tools/cursor-agent; tar -xzf /tmp/cursor.tgz --strip-components=1 -C /tools/cursor-agent; \
    rm /tmp/cursor.tgz; \
    cd /tools && sha256sum cursor-agent/cursor-agent cursor-agent/node cursor-agent/index.js >> tools.sha256

FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378 AS os

# The files both environments share, gathered so each target installs its OS packages
# before copying them: a source edit then leaves the package layer cached.
FROM scratch AS shared
COPY --from=builder /out/system-agent /usr/local/bin/system-agent
COPY --from=builder /out/source.sha256 /out/binary.sha256 /out/model.env /usr/local/share/system-minion/
COPY --from=builder /out/entry.sh /usr/local/bin/system-minion-entry
COPY --from=tools /tools/rg /usr/local/bin/rg
COPY --from=tools /tools/tools.sha256 /usr/local/share/system-minion/tools.sha256

FROM os AS team-workspace
COPY --from=shared / /
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
COPY --from=builder --chown=1000:1000 /out/discovery/.adam/ /sandbox/.adam/

FROM os AS thread-minion
# git clones and pushes the project's GitHub repositories; gh opens pull requests.
# Both reach GitHub only with credential placeholders the gateway substitutes.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git gh \
 && rm -rf /var/lib/apt/lists/*
# The Docker CLI and its BuildKit client (docker:28.5.2-cli, buildx 0.29.1). The
# snapshot-builder placement runs this image and builds a project's snapshot recipe
# with the runtime's Docker daemon; the image itself has no daemon.
COPY --from=docker@sha256:625d9431a9f54c5a2bc90f24f0e1c3d55b1349fd857dd85035f98c2c9acbdd4d \
     /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker@sha256:625d9431a9f54c5a2bc90f24f0e1c3d55b1349fd857dd85035f98c2c9acbdd4d \
     /usr/local/libexec/docker/cli-plugins/docker-buildx /usr/local/libexec/docker/cli-plugins/docker-buildx
COPY --from=shared / /
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
COPY --from=builder /out/adam-openshell-file /usr/local/bin/adam-openshell-file
COPY --from=builder --chown=1000:1000 /out/delivery/.adam/ /sandbox/.adam/
COPY --from=tools /tools/claude /tools/codex /tools/codex-code-mode-host /tools/node /usr/local/bin/
COPY --from=tools /tools/cursor-agent /opt/cursor-agent
RUN ln -s /opt/cursor-agent/cursor-agent /usr/local/bin/cursor-agent
COPY --from=builder /out/app/ /usr/local/share/system-minion/app/
