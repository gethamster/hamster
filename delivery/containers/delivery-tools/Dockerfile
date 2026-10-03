ARG BUILDER_IMAGE=rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e
ARG DELIVERY_IMAGE
FROM ${BUILDER_IMAGE} AS build
ARG BUILDER_IMAGE
ARG DELIVERY_IMAGE
RUN for image in "$BUILDER_IMAGE" "$DELIVERY_IMAGE"; do \
      printf '%s\n' "$image" | grep -Eq '^[a-zA-Z0-9][a-zA-Z0-9./_:-]*@sha256:[a-f0-9]{64}$' || exit 1; \
    done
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

# This overlay is assembled by System; Delivery has no dependency on System.
# Publication supplies DELIVERY_IMAGE as an immutable repository@sha256 reference.
FROM ${DELIVERY_IMAGE}
COPY --from=build /build/target/release/system-worker /usr/local/bin/system-worker
COPY --from=build /build/target/release/system-admission /usr/local/bin/system-admission
