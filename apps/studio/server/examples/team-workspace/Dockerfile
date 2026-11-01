# Team knowledge workspace (ADR 0006): Chief, the System agent, serving many
# members' sessions in one persistent sandbox. Built like the thread-minion image.
FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS builder
ENV RUSTUP_TOOLCHAIN=1.99.0
WORKDIR /src
COPY --from=override adam-override.toml adam-override.toml
COPY --from=adam . adam
COPY packages/identity system/packages/identity
COPY apps/agent system/apps/agent
# Not --locked: the patch rewrites only Adam's lockfile entries to the copied source.
RUN --mount=type=cache,id=supabuild-minion-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=supabuild-minion-target,target=/build/target \
    cargo build --config "$PWD/adam-override.toml" --manifest-path system/apps/agent/Cargo.toml \
      --bin system-agent --target-dir /build/target \
 && mkdir -p /out && cp /build/target/debug/system-agent /out/
RUN SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER=vertex \
    SYSTEM_AGENT_MODEL_ID=gemini-4-argon SYSTEM_AGENT_SANDBOX_BACKEND=process \
    /out/system-agent adam-compile system/apps/agent \
 && cp -R system/apps/agent/.adam /out/.adam
RUN find system/packages/identity/src system/apps/agent/src system/apps/agent/agent system/apps/agent/delivery system/apps/agent/extensions \
      adam/crates -type f \( -name "*.rs" -o -name "*.md" -o -name "Cargo.toml" \) -print0 \
    | sort -z | xargs -0 sha256sum > /out/source.sha256 \
 && sha256sum adam-override.toml system/packages/identity/Cargo.toml system/apps/agent/Cargo.toml system/apps/agent/Cargo.lock >> /out/source.sha256 \
 && sha256sum /out/system-agent > /out/binary.sha256

# ripgrep for Chief's file tools over its on-disk knowledge (ADR 0007), from the
# same pinned and checksummed Codex package the thread-minion image uses.
FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS tools
RUN set -eu; mkdir -p /tools /x; cd /x \
 && curl -fsSLo codex.tgz https://registry.npmjs.org/@openai/codex/-/codex-0.163.0-linux-arm64.tgz \
 && echo "207dbf47ee0e6ab8c6bec01fd659777ddc8bc2b3e060b977bb3a7abbd0b20fdb23d8bc3e5620d27b74016551dd70726cd1e22264583a5a9adcbb2e024596941b  codex.tgz" | sha512sum -c - \
 && tar -xzf codex.tgz package/vendor/aarch64-unknown-linux-musl/codex-path/rg \
 && mv package/vendor/aarch64-unknown-linux-musl/codex-path/rg /tools/rg \
 && cd /tools && sha256sum rg > tools.sha256

FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378
COPY --from=tools /tools/rg /usr/local/bin/rg
COPY --from=tools /tools/tools.sha256 /usr/local/share/system-minion/tools.sha256
COPY --from=builder /out/system-agent /usr/local/bin/system-agent
COPY --from=builder --chown=1000:1000 /out/.adam/ /sandbox/.adam/
COPY --from=builder /out/source.sha256 /out/binary.sha256 /usr/local/share/system-minion/
COPY apps/studio/server/examples/thread-minion/entry.sh /usr/local/bin/system-minion-entry
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
