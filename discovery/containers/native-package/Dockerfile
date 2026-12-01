# syntax=docker/dockerfile:1.7
# Context: generated real System and locked Adam Git bundles; no credentials.
FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS package
RUN apt-get update && apt-get install -y --no-install-recommends python3 libssl-dev pkg-config clang cmake \
    && rm -rf /var/lib/apt/lists/*
# Mirror the rarely changing Adam SDK bundle first so System commits reuse this layer.
COPY sdk.bundle /inputs/sdk.bundle
RUN git clone --mirror /inputs/sdk.bundle /sdk.git \
    && git config --global url.file:///sdk.git.insteadOf https://github.com/gethamster/adam.git
COPY system.bundle /inputs/system.bundle
ARG SYSTEM_SOURCE_COMMIT
WORKDIR /source
RUN git clone /inputs/system.bundle . && test "$(git rev-parse HEAD)" = "$SYSTEM_SOURCE_COMMIT" \
    && test -z "$(git status --porcelain)"
ARG EXECUTION_PROFILE
ARG TARGETARCH
ARG SANDBOX_BACKEND=docker
ARG MODEL_PROVIDER=chatgpt
ARG MODEL_ID=gpt-6.1-sol
RUN --mount=type=cache,id=system-native-linux-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=system-native-linux-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=system-native-linux-target-${TARGETARCH},target=/target,sharing=locked \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo fetch --locked --manifest-path apps/agent/Cargo.toml \
    && apps/agent/scripts/package.sh --execution-profile "$EXECUTION_PROFILE" --sandbox-backend "$SANDBOX_BACKEND" --model-provider "$MODEL_PROVIDER" --model-id "$MODEL_ID" --output /packages --target-dir /target \
    && for archive in /packages/*.tar.gz; do tar -xzf "$archive" -C /packages; done \
    && for package in /packages/system-agent-*; do \
         if [ -d "$package" ]; then python3 apps/agent/scripts/native_package.py verify --package "$package"; fi; \
       done \
    && mkdir -p /runtime-package \
    && for package in /packages/system-agent-*; do \
         if [ -d "$package" ]; then cp -a "$package/." /runtime-package/; fi; \
       done

# Explicit runtime target keeps the existing default artifact-export contract.
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3 ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --user-group --no-create-home system-native
COPY --from=package /runtime-package/ /opt/system-native/
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["python3", "/opt/system-native/bin/native_package.py", "launch", "--package", "/opt/system-native", "--", "--host", "0.0.0.0", "--port", "8080"]

FROM scratch AS artifacts
COPY --from=package /packages/ /
