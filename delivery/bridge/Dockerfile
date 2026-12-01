ARG HORDE_IMAGE
FROM ${HORDE_IMAGE} AS horde
FROM golang:1.27.1-bookworm@sha256:69a7b9788769bec032d238959b61854e9ae87f57be9029ec04e9885fabf99195 AS build
WORKDIR /src
COPY delivery/bridge/go.mod ./
COPY delivery/bridge/*.go ./
RUN --mount=type=cache,id=delivery-bridge-go-mod,target=/go/pkg/mod,sharing=locked \
    --mount=type=cache,id=delivery-bridge-go-build,target=/root/.cache/go-build,sharing=locked \
    CGO_ENABLED=0 go build -trimpath -ldflags='-s -w' -o /out/horde-bridge .
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251
RUN useradd --create-home --uid 10001 horde && mkdir /data && chown horde:horde /data
COPY --from=horde /usr/local/bin/horde /usr/local/bin/horde
COPY --from=build /out/horde-bridge /usr/local/bin/horde-bridge
USER horde
ENV HORDE_BRIDGE_DATA_DIR=/data
EXPOSE 8090
ENTRYPOINT ["/usr/local/bin/horde-bridge"]
