# Binary context is the verified Linux system-ax-sandbox artifact built from apps/agent.
# This executes inside an isolated AX/Substrate guest, never a cluster control-plane pod.
FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251
RUN apt-get update \
    && apt-get install -y --no-install-recommends bash coreutils git curl ca-certificates python3 libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=ax-native-actor --chmod=0555 /bin/system-ax-sandbox /usr/local/bin/system-ax-sandbox
RUN mkdir -p /workspace
WORKDIR /workspace
EXPOSE 80
ENTRYPOINT ["/usr/local/bin/system-ax-sandbox"]
