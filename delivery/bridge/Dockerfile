ARG HORDE_IMAGE
FROM ${HORDE_IMAGE} AS horde
FROM golang:1.23-bookworm AS build
WORKDIR /src
COPY delivery/bridge/go.mod delivery/bridge/*.go ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags='-s -w' -o /out/horde-bridge .
FROM debian:bookworm-slim
RUN useradd --create-home --uid 10001 horde && mkdir /data && chown horde:horde /data
COPY --from=horde /usr/local/bin/horde /usr/local/bin/horde
COPY --from=build /out/horde-bridge /usr/local/bin/horde-bridge
USER horde
ENV HORDE_BRIDGE_DATA_DIR=/data
EXPOSE 8090
ENTRYPOINT ["/usr/local/bin/horde-bridge"]
