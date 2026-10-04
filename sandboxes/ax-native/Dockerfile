# AX owns Task/workspace setup. Build its real runner from a checksum-bound source archive.
FROM golang:1.27.1-bookworm@sha256:69a7b9788769bec032d238959b61854e9ae87f57be9029ec04e9885fabf99195 AS ax_runner
ENV GOTOOLCHAIN=local
WORKDIR /src
ADD --checksum=sha256:c1bbfa68ebe314ea382907ccc5a2fcfe2b5860224bb6e1f6a966b0443783ca8b https://api.github.com/repos/google/ax/tarball/d8ed0fe38bceb7842d3c47817d53d16ccdfcb601 /tmp/ax.tar.gz
RUN tar -xzf /tmp/ax.tar.gz --strip-components=1 -C /src && rm /tmp/ax.tar.gz
RUN --mount=type=cache,id=system-ax-runner-modules,target=/go/pkg/mod,sharing=locked \
    --mount=type=cache,id=system-ax-runner-build,target=/root/.cache/go-build,sharing=locked \
    test "$(go env GOVERSION)" = go1.27.1 \
    && CGO_ENABLED=0 go build -mod=readonly -trimpath -o /ax-task-runner ./cmd/ax-task-runner

# Binary context is the verified Linux system-ax-sandbox artifact built from apps/agent.
# This executes inside an isolated AX/Substrate guest, never a cluster control-plane pod.
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251
RUN apt-get update \
    && apt-get install -y --no-install-recommends bash coreutils git curl ca-certificates python3 libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=ax_runner --chmod=0555 /ax-task-runner /usr/local/libexec/ax-task-runner
COPY --chmod=0555 sandboxes/ax-native/ax-task-runner /usr/local/bin/ax-task-runner
LABEL sh.system.ax.runner.source="d8ed0fe38bceb7842d3c47817d53d16ccdfcb601"
COPY --from=ax-native-actor --chmod=0555 /bin/system-ax-sandbox /usr/local/bin/system-ax-sandbox
RUN mkdir -p /workspace
WORKDIR /workspace
EXPOSE 80
ENTRYPOINT ["/usr/local/bin/system-ax-sandbox"]
