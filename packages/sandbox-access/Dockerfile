ARG BUILD_IMAGE
ARG RUNTIME_IMAGE
FROM ${BUILD_IMAGE} AS build
WORKDIR /build
COPY packages/github-authority ./packages/github-authority
COPY packages/identity ./packages/identity
COPY packages/platform-telemetry ./packages/platform-telemetry
COPY packages/provider-library ./packages/provider-library
COPY packages/sandbox-access ./packages/sandbox-access
COPY packages/sandbox-credential-relay ./packages/sandbox-credential-relay
COPY apps/agent/extensions/sandbox-network-profile ./apps/agent/extensions/sandbox-network-profile
COPY apps/agent/extensions/sandbox-placement-policy ./apps/agent/extensions/sandbox-placement-policy
# Enrollment imports these provider profiles; the access binary compiles them in.
COPY apps/studio/server/examples/thread-minion/github-user.profile.yaml ./apps/studio/server/examples/thread-minion/github-user.profile.yaml
COPY apps/studio/server/examples/thread-minion/github-installation.profile.yaml ./apps/studio/server/examples/thread-minion/github-installation.profile.yaml
RUN cargo build --locked --release --manifest-path packages/sandbox-access/Cargo.toml --target-dir /build/target
RUN cargo build --locked --release --manifest-path packages/sandbox-credential-relay/Cargo.toml --target-dir /build/target

FROM ${RUNTIME_IMAGE}
COPY --from=build /build/target/release/system-sandbox-access /usr/local/bin/system-sandbox-access
COPY --from=build /build/target/release/system-sandbox-credential-relay /usr/local/bin/system-sandbox-credential-relay
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/system-sandbox-access"]
