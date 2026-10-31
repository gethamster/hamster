# Thread-minion workload: the delivery minion (Adam) for one prepared thread.
# It is a separate authored agent from Chief (ADR 0006) reusing System client code.
# Build context: the System checkout, plus named contexts written by `system dev`:
# `adam` (the Adam source System pins, or SUPABUILD_ADAM_DIR) and `override`
# (adam-override.toml, patching Adam's git dependency to /src/adam).
FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS builder
ENV RUSTUP_TOOLCHAIN=1.99.0
WORKDIR /src
COPY --from=override adam-override.toml adam-override.toml
COPY --from=adam . adam
COPY packages/identity system/packages/identity
COPY apps/agent system/apps/agent
COPY apps/minion system/apps/minion
# Not --locked: the patch rewrites only Adam's lockfile entries to the copied source.
RUN --mount=type=cache,id=supabuild-minion-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=supabuild-minion-target,target=/build/target \
    cargo build --config "$PWD/adam-override.toml" --manifest-path system/apps/minion/Cargo.toml \
      --bin system-minion --target-dir /build/target \
 && cargo build --manifest-path adam/Cargo.toml --locked -p adam-sandbox-openshell \
      --bin adam-openshell-file --target-dir /build/target \
 && mkdir -p /out && cp /build/target/debug/system-minion /build/target/debug/adam-openshell-file /out/
# Compile authored definitions for the in-sandbox placement: direct managed model
# access through the OpenShell provider and the local working-copy backend.
RUN SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER=anthropic \
    SYSTEM_AGENT_MODEL_ID=claude-sonnet-5 SYSTEM_AGENT_SANDBOX_BACKEND=process \
    /out/system-minion adam-compile system/apps/minion \
 && cp -R system/apps/minion/.adam /out/.adam
RUN find system/packages/identity/src system/apps/agent/src system/apps/agent/extensions system/apps/minion/src \
      system/apps/minion/agent \
      adam/crates -type f \( -name "*.rs" -o -name "*.md" -o -name "Cargo.toml" \) -print0 \
    | sort -z | xargs -0 sha256sum > /out/source.sha256 \
 && sha256sum adam-override.toml system/packages/identity/Cargo.toml system/apps/agent/Cargo.toml system/apps/minion/Cargo.toml system/apps/minion/Cargo.lock \
      adam/Cargo.lock >> /out/source.sha256 \
 && sha256sum /out/system-minion /out/adam-openshell-file > /out/binary.sha256

# Pinned coding harnesses (native linux-arm64 builds) and a Node runtime for the
# sample app's tests. Checksums are the registry/upstream published digests.
FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS tools
RUN set -eu; mkdir -p /tools /x; cd /x \
 && curl -fsSLo claude.tgz https://registry.npmjs.org/@anthropic-ai/claude-code-linux-arm64/-/claude-code-linux-arm64-2.1.312.tgz \
 && echo "d8162b01872be6af661bfeea0fc34df0c9e1f182ef5b5723e8ef568cb5c78783a8ada03ebe3c006243fb74cc865d0fe7416ff2770e3cde3f06f75766b0c0573c  claude.tgz" | sha512sum -c - \
 && curl -fsSLo codex.tgz https://registry.npmjs.org/@openai/codex/-/codex-0.163.0-linux-arm64.tgz \
 && echo "207dbf47ee0e6ab8c6bec01fd659777ddc8bc2b3e060b977bb3a7abbd0b20fdb23d8bc3e5620d27b74016551dd70726cd1e22264583a5a9adcbb2e024596941b  codex.tgz" | sha512sum -c - \
 && curl -fsSLo node.tar.xz https://nodejs.org/dist/v22.22.0/node-v22.22.0-linux-arm64.tar.xz \
 && echo "1bf1eb9ee63ffc4e5d324c0b9b62cf4a289f44332dfef9607cea1a0d9596ba6f  node.tar.xz" | sha256sum -c - \
 && tar -xzf claude.tgz package/claude && mv package/claude /tools/claude \
 && tar -xzf codex.tgz package/vendor/aarch64-unknown-linux-musl/bin/codex package/vendor/aarch64-unknown-linux-musl/bin/codex-code-mode-host package/vendor/aarch64-unknown-linux-musl/codex-path/rg \
 && mv package/vendor/aarch64-unknown-linux-musl/bin/codex /tools/codex \
 && mv package/vendor/aarch64-unknown-linux-musl/bin/codex-code-mode-host /tools/codex-code-mode-host \
 && mv package/vendor/aarch64-unknown-linux-musl/codex-path/rg /tools/rg \
 && tar -xJf node.tar.xz node-v22.22.0-linux-arm64/bin/node && mv node-v22.22.0-linux-arm64/bin/node /tools/node \
 && cd /tools && sha256sum claude codex codex-code-mode-host rg node > tools.sha256

FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378
COPY --from=builder /out/system-minion /usr/local/bin/system-minion
COPY --from=builder /out/adam-openshell-file /usr/local/bin/adam-openshell-file
COPY --from=builder --chown=1000:1000 /out/.adam/ /sandbox/.adam/
COPY --from=builder /out/source.sha256 /out/binary.sha256 /usr/local/share/system-minion/
COPY --from=tools /tools/claude /tools/codex /tools/codex-code-mode-host /tools/rg /tools/node /usr/local/bin/
COPY --from=tools /tools/tools.sha256 /usr/local/share/system-minion/tools.sha256
COPY apps/studio/server/examples/thread-minion/app/ /usr/local/share/system-minion/app/
COPY apps/studio/server/examples/thread-minion/entry.sh /usr/local/bin/system-minion-entry
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
