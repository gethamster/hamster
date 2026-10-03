# syntax=docker/dockerfile:1.7
FROM node:24.13.1-bookworm-slim@sha256:a81a03dd965b4052269a57fac857004022b522a4bf06e7a739e25e18bce45af2 AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web ./
RUN npm run build

FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS backend
WORKDIR /src
COPY server/Cargo.toml server/Cargo.lock server/build.rs ./
COPY server/src ./src
COPY server/migrations ./migrations
RUN --mount=type=cache,id=foundry-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=foundry-cargo-target,target=/src/target,sharing=locked \
    cargo build --release --locked && cp target/release/foundry /foundry

FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=backend /foundry /usr/local/bin/foundry
COPY --from=web /src/web/dist /app/web
USER 10001:10001
ENV FOUNDRY_BIND=0.0.0.0:8080 FOUNDRY_WEB_DIR=/app/web
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/foundry"]
