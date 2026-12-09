# syntax=docker/dockerfile:1.7
# The agent the lifecycle owner delivers into thread and team sandboxes, built from the
# working tree for `cargo dev` (packages/system/src/dev/build.rs; context: the System
# checkout plus named contexts `adam` and `override`). Releases package the same bundle
# with the agent itself (apps/agent/scripts/native_package.py); both assemble it with
# apps/agent/scripts/sandbox_bundle.py. Export it with --output type=local.
FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS builder
ENV RUSTUP_TOOLCHAIN=1.99.0
WORKDIR /src
COPY --from=override adam-override.toml adam-override.toml
COPY --from=adam . adam
COPY packages/identity system/packages/identity
# Cargo resolves the broker used by the agent's admission regression, even for a binary build.
COPY packages/model-broker system/packages/model-broker
COPY packages/provider-library system/packages/provider-library
COPY packages/sandbox-access/proto system/packages/sandbox-access/proto
COPY apps/agent system/apps/agent
# The kit's thread-writing rules, which the coding session's guide includes (apps/agent/build.rs).
COPY apps/studio/agent-kit/skills/hamster-oss/references/thread-writing.md system/apps/studio/agent-kit/skills/hamster-oss/references/thread-writing.md
# `cargo dev` passes 1: an edit then recompiles System's crates in ~15 s instead of ~50 s.
ARG CARGO_INCREMENTAL=0
# Not --locked: a checkout build patches only Adam's lockfile entries to the copied source.
RUN --mount=type=cache,id=system-environment-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=system-environment-target,target=/build/target \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --release --config "$PWD/adam-override.toml" \
      --manifest-path system/apps/agent/Cargo.toml --bin system-agent --target-dir /build/target \
 && cp /build/target/release/system-agent /system-agent
# Keep model args after the Rust compile so switching models reuses /system-agent.
ARG MODEL_PROVIDER
ARG MODEL_ID
# The in-sandbox definitions compile where the binary was built (it links that root):
# Delivery for threads, Discovery for the team workspace, with the local process backend.
RUN test -n "$MODEL_PROVIDER" && test -n "$MODEL_ID" \
 && export SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER="$MODEL_PROVIDER" \
      SYSTEM_AGENT_MODEL_ID="$MODEL_ID" SYSTEM_AGENT_SANDBOX_BACKEND=process \
 && SYSTEM_AGENT_ROLE=delivery /system-agent adam-compile system/apps/agent/delivery >/dev/null \
 && /system-agent adam-compile system/apps/agent >/dev/null \
 && python3 system/apps/agent/scripts/sandbox_bundle.py build --binary /system-agent \
      --agent system/apps/agent --delivery system/apps/agent/delivery/.adam \
      --discovery system/apps/agent/.adam --model-provider "$MODEL_PROVIDER" \
      --model-id "$MODEL_ID" --output /out

FROM scratch AS bundle
COPY --from=builder /out/ /
