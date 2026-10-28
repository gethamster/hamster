ARG BUILD_IMAGE
ARG RUNTIME_IMAGE
FROM ${BUILD_IMAGE} AS build
WORKDIR /build
COPY . .
RUN cargo build --locked --release

FROM ${RUNTIME_IMAGE}
COPY --from=build /build/target/release/system-sandbox-access /usr/local/bin/system-sandbox-access
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/system-sandbox-access"]
