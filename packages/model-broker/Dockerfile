ARG BUILD_IMAGE
ARG RUNTIME_IMAGE
FROM ${BUILD_IMAGE} AS build
WORKDIR /build
COPY packages/model-broker ./packages/model-broker
COPY apps/agent/extensions/model-federation ./apps/agent/extensions/model-federation
RUN cargo build --locked --release --manifest-path packages/model-broker/Cargo.toml

FROM ${RUNTIME_IMAGE}
COPY --from=build /build/packages/model-broker/target/release/system-model-broker /usr/local/bin/system-model-broker
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/system-model-broker"]
