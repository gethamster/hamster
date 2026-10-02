FROM oven/bun:1.3.14@sha256:e10577f0db68676a7024391c6e5cb4b879ebd17188ab750cf10024a6d700e5c4 AS frontend
WORKDIR /build/dashboard
COPY dashboard/package.json dashboard/bun.lock ./
RUN bun install --frozen-lockfile
COPY dashboard/ ./
RUN bun run lint && bun run test && bun run build

FROM rust:1.98-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS backend
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY catalogs ./catalogs
COPY compose/compose.template.json ./compose/compose.template.json
COPY images.lock.example.json ./images.lock.example.json
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --locked --release --bin system-web && \
    cp target/release/system-web /usr/local/bin/system-web

FROM debian:bookworm-slim@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251
LABEL org.opencontainers.image.source="https://github.com/gethamster/system"
COPY --from=backend /usr/local/bin/system-web /usr/local/bin/system-web
COPY --from=frontend /build/dashboard/dist /app/dist
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/system-web"]
CMD ["--bind", "0.0.0.0:8080", "--assets", "/app/dist"]
