# Build context: repository root. Inputs are qualified immutable image identities.
ARG DELIVERY_IMAGE
ARG BRIDGE_IMAGE
ARG BUILDER_IMAGE=rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e
ARG DOCKER_CLI_IMAGE=docker:29.4.0-cli@sha256:2efe7c8e806b35050def6ba1ba0ddad67b521a0a6d37f4910b3d88f11b495d03
FROM ${DELIVERY_IMAGE} AS delivery
FROM ${BRIDGE_IMAGE} AS bridge
FROM ${DOCKER_CLI_IMAGE} AS docker_cli
FROM ${BUILDER_IMAGE} AS github_cli
ARG TARGETARCH
# Official immutable cli/cli v2.102.0 release; checksums match its release asset digests.
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) gh_sha=bb766f710eef8ede859c18578c72c327597cd4c8a85b06001b1f3843c6019386 ;; \
      arm64) gh_sha=7862c86c72f43df3a2d93ddde6f473285b4e2af61b494849846827e513ef6484 ;; \
      *) echo 'Unsupported GitHub CLI architecture' >&2; exit 1 ;; \
    esac; \
    curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
      --output /tmp/gh.tar.gz \
      "https://github.com/cli/cli/releases/download/v2.102.0/gh_2.102.0_linux_${TARGETARCH}.tar.gz"; \
    printf '%s  /tmp/gh.tar.gz\n' "$gh_sha" | sha256sum -c -; \
    mkdir /out; \
    tar -xzf /tmp/gh.tar.gz --no-same-owner --strip-components=2 -C /out \
      "gh_2.102.0_linux_${TARGETARCH}/bin/gh"; \
    chmod 755 /out/gh; \
    /out/gh release verify --help >/dev/null; \
    /out/gh release verify-asset --help >/dev/null
FROM ${BUILDER_IMAGE} AS helper_build
RUN rustup component add --toolchain 1.98.1 rustfmt clippy
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY packages/system ./packages/system
COPY apps/cli ./apps/cli
COPY delivery ./delivery
COPY discovery ./discovery
COPY releases ./releases
COPY signals ./signals
COPY sandboxes ./sandboxes
COPY foundations ./foundations
COPY distribution ./distribution
COPY examples ./examples
RUN cargo build --locked --release --bin system-worker --bin system-admission
FROM ${DELIVERY_IMAGE} AS runtime
ARG TARGETARCH
USER root
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates libgcc-s1 curl util-linux build-essential pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
# Keep executables outside the persistent /home/horde/.cargo cache mount.
COPY --from=helper_build /usr/local/rustup /usr/local/rustup
COPY --from=helper_build /usr/local/cargo/bin /usr/local/cargo/bin
COPY --from=github_cli /out/gh /usr/local/bin/gh
COPY --from=docker_cli /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker_cli /usr/local/libexec/docker/cli-plugins /usr/local/libexec/docker/cli-plugins
RUN chmod -R go-w /usr/local/rustup /usr/local/cargo/bin
# Horde forwards PATH but clears Rustup variables in worker commands. Select the
# fixed real binaries rather than requiring a worker-owned Rustup installation.
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) rust_arch=x86_64 ;; \
      arm64) rust_arch=aarch64 ;; \
      *) echo 'Unsupported Rust toolchain architecture' >&2; exit 1 ;; \
    esac; \
    toolchain="/usr/local/rustup/toolchains/1.98.1-${rust_arch}-unknown-linux-gnu"; \
    for tool in cargo rustc cargo-fmt cargo-clippy; do test -x "$toolchain/bin/$tool"; done; \
    ln -s "$toolchain" /usr/local/lib/system-rust
ENV RUSTUP_HOME=/usr/local/rustup \
    RUSTUP_TOOLCHAIN=1.98.1 \
    CARGO_HOME=/home/horde/.cargo \
    PATH=/usr/local/lib/system-rust/bin:/usr/local/cargo/bin:${PATH}
COPY --from=helper_build /build/target/release/system-worker /usr/local/bin/system-worker
COPY --from=helper_build /build/target/release/system-admission /usr/local/bin/system-admission
COPY --from=bridge /usr/local/bin/horde-bridge /usr/local/bin/horde-bridge
COPY distribution/runtime/children.sh /usr/local/lib/system/children.sh
COPY delivery/containers/host-docker/workspace.sh /usr/local/lib/system/workspace.sh
COPY delivery/containers/host-docker/entrypoint.sh /usr/local/bin/system-delivery
COPY delivery/containers/host-docker/horde-local.sh /usr/local/bin/horde-local
RUN chmod 755 /usr/local/bin/system-delivery /usr/local/bin/horde-local
USER 0:0
ENTRYPOINT ["/usr/local/bin/system-delivery"]
