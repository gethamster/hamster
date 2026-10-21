# syntax=docker/dockerfile:1.7
# Context: generated real System and locked Adam Git bundles; no credentials.
FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS package
RUN apt-get update && apt-get install -y --no-install-recommends python3 libssl-dev pkg-config clang cmake \
    && rm -rf /var/lib/apt/lists/*
COPY system.bundle sdk.bundle /inputs/
ARG SYSTEM_SOURCE_COMMIT
ARG EXECUTION_PROFILE
ARG TARGETARCH
ARG SANDBOX_BACKEND=docker
ARG MODEL_PROVIDER=chatgpt
ARG MODEL_ID=gpt-6.1-sol
WORKDIR /source
RUN git clone /inputs/system.bundle . && test "$(git rev-parse HEAD)" = "$SYSTEM_SOURCE_COMMIT" \
    && test -z "$(git status --porcelain)" \
    && git clone --mirror /inputs/sdk.bundle /sdk.git \
    && git config --global url.file:///sdk.git.insteadOf https://github.com/gethamster/adam.git
RUN --mount=type=cache,id=system-native-linux-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=system-native-linux-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=system-native-linux-target-${TARGETARCH},target=/target,sharing=locked \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo fetch --locked --manifest-path apps/agent/Cargo.toml \
    && apps/agent/scripts/package.sh --execution-profile "$EXECUTION_PROFILE" --sandbox-backend "$SANDBOX_BACKEND" --model-provider "$MODEL_PROVIDER" --model-id "$MODEL_ID" --output /packages --target-dir /target \
    && for archive in /packages/*.tar.gz; do tar -xzf "$archive" -C /packages; done \
    && for package in /packages/system-agent-*; do \
         if [ -d "$package" ]; then python3 apps/agent/scripts/native_package.py verify --package "$package"; fi; \
       done
FROM scratch AS artifacts
COPY --from=package /packages/ /
