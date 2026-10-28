# Thread-minion workload: the actual System agent (Adam) for one prepared thread.
# Build context: the task directory that contains local-cargo.toml and repos/.
# The builder uses the same absolute path so the reviewed Adam override applies.
FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS builder
ENV RUSTUP_TOOLCHAIN=1.99.0
WORKDIR /Users/maxtuzz/dev/supabuild/runs/local-foundation
COPY local-cargo.toml local-cargo.toml
COPY repos/adam repos/adam
COPY repos/system/apps/agent repos/system/apps/agent
RUN --mount=type=cache,id=supabuild-minion-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=supabuild-minion-target,target=/build/target \
    cargo build --config "$PWD/local-cargo.toml" --manifest-path repos/system/apps/agent/Cargo.toml \
      --locked --bin system-agent --target-dir /build/target \
 && cargo build --manifest-path repos/adam/Cargo.toml --locked -p adam-sandbox-openshell \
      --bin adam-openshell-file --target-dir /build/target \
 && mkdir -p /out && cp /build/target/debug/system-agent /build/target/debug/adam-openshell-file /out/
# Compile authored definitions for the in-sandbox placement: direct managed model
# access through the OpenShell provider and the local working-copy backend.
RUN SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER=anthropic \
    SYSTEM_AGENT_MODEL_ID=claude-sonnet-5 SYSTEM_AGENT_SANDBOX_BACKEND=process \
    /out/system-agent adam-compile repos/system/apps/agent \
 && cp -R repos/system/apps/agent/.adam /out/.adam
RUN find repos/system/apps/agent/src repos/system/apps/agent/agent repos/system/apps/agent/extensions \
      repos/adam/crates -type f \( -name "*.rs" -o -name "*.md" -o -name "Cargo.toml" \) -print0 \
    | sort -z | xargs -0 sha256sum > /out/source.sha256 \
 && sha256sum local-cargo.toml repos/system/apps/agent/Cargo.toml repos/system/apps/agent/Cargo.lock \
      repos/adam/Cargo.lock >> /out/source.sha256 \
 && sha256sum /out/system-agent /out/adam-openshell-file > /out/binary.sha256

FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378
COPY --from=builder /out/system-agent /usr/local/bin/system-agent
COPY --from=builder /out/adam-openshell-file /usr/local/bin/adam-openshell-file
COPY --from=builder --chown=1000:1000 /out/.adam/ /sandbox/.adam/
COPY --from=builder /out/source.sha256 /out/binary.sha256 /usr/local/share/system-minion/
COPY repos/system/apps/studio/server/examples/thread-minion/entry.sh /usr/local/bin/system-minion-entry
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
