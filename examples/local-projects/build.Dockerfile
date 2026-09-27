# Build/publication stage. This file is never invoked by deployment.
ARG BUILDER_IMAGE
ARG RUNTIME_IMAGE
FROM ${BUILDER_IMAGE} AS build
WORKDIR /source
COPY . .
RUN --mount=type=cache,id=foundry-examples-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=foundry-examples-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=foundry-examples-cargo-target,target=/source/target,sharing=locked \
    cargo test --locked && cargo build --release --locked && \
    mkdir /artifact && \
    cp "target/release/$(sed -n 's/^name = "\([^"]*\)"/\1/p' Cargo.toml | head -1)" /artifact/app
FROM ${RUNTIME_IMAGE}
ARG BUILT_COMMIT
ARG SOURCE_TREE
LABEL org.opencontainers.image.revision=${BUILT_COMMIT} sh.horde.tree=${SOURCE_TREE}
ENV BUILT_COMMIT=${BUILT_COMMIT} LISTEN_ADDR=0.0.0.0:8080 SQLITE_PATH=/data/notes.sqlite
COPY --from=build /artifact/app /usr/local/bin/app
RUN mkdir -p /data && chown 65532:65532 /data
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/app"]
