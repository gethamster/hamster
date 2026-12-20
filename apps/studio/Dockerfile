# syntax=docker/dockerfile:1.7
FROM node:24.13.1-bookworm-slim@sha256:a81a03dd965b4052269a57fac857004022b522a4bf06e7a739e25e18bce45af2 AS web
WORKDIR /src/web
COPY apps/studio/web/package.json apps/studio/web/package-lock.json ./
RUN --mount=type=cache,id=studio-web-npm,target=/root/.npm \
    npm ci --no-audit --no-fund
COPY apps/studio/web ./
# The web app imports the eval contracts and each eval's results from outside its own
# directory. Copy every one, so a new eval family does not break this build.
COPY apps/studio/docs/*-eval-contracts.md /src/docs/
COPY apps/studio/evals /src/evals
RUN npm run build

FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS cargo-cache-seed
ARG TARGETARCH
# Seed optional warm caches before application inputs. Keep the original paths so
# Cargo can reuse dependency fingerprints, and retain the toolchain's Cargo binaries.
RUN --mount=type=cache,id=studio-cargo-registry-${TARGETARCH},target=/seed/registry,sharing=locked \
    --mount=type=cache,id=studio-cargo-target-${TARGETARCH},target=/seed/target,sharing=locked <<'SEED'
set -eu
test -n "$TARGETARCH"
mkdir -p /warm/cargo-home/bin /warm/cargo-home/registry /warm/target
cp -a /usr/local/cargo/bin/. /warm/cargo-home/bin/
registry_kib=$(du -sk /seed/registry | cut -f1)
target_kib=$(du -sk /seed/target | cut -f1)
available_kib=$(df -Pk /warm | awk 'NR == 2 {print $4}')
required_kib=$((registry_kib + target_kib))
reserve_kib=8388608
printf 'Cargo seed registry=%s KiB target=%s KiB available=%s KiB reserve=%s KiB\n' \
    "$registry_kib" "$target_kib" "$available_kib" "$reserve_kib"
if [ "$available_kib" -ge "$((required_kib + reserve_kib))" ]; then
    if cp -a /seed/registry/. /warm/cargo-home/registry/ && cp -a /seed/target/. /warm/target/; then
        printf 'Cargo warm seed copied\n'
    else
        rm -rf /warm/cargo-home/registry /warm/target
        mkdir -p /warm/cargo-home/registry /warm/target
        printf 'Cargo seed copy failed; building with cold caches\n'
    fi
else
    printf 'Cargo seed skipped to retain free space; building with cold caches\n'
fi
SEED

# The pinned adam source: Studio links adam's chat adapters (`adam-channel-slack`), and
# gethamster/adam is private, so the build reads a Git bundle instead of the network.
# Builders put the bundle at `.release-inputs/sdk.bundle` in the context, or replace this
# stage with `--build-context adam-sdk=<directory holding sdk.bundle>`.
FROM scratch AS adam-sdk
COPY .release-inputs/sdk.bundle /sdk.bundle

FROM cargo-cache-seed AS backend
WORKDIR /src/apps/studio/server
COPY packages/github-authority /src/packages/github-authority
COPY packages/identity /src/packages/identity
COPY packages/provider-library /src/packages/provider-library
COPY packages/sandbox-credential-relay/Cargo.toml packages/sandbox-credential-relay/build.rs /src/packages/sandbox-credential-relay/
COPY packages/sandbox-credential-relay/src /src/packages/sandbox-credential-relay/src
COPY packages/sandbox-credential-relay/proto /src/packages/sandbox-credential-relay/proto
COPY packages/product-inventory /src/packages/product-inventory
# Cargo resolves this dev-dependency's manifest and targets without compiling it.
# provider-library's build script also reads its protocol definitions.
COPY packages/sandbox-access/Cargo.toml packages/sandbox-access/build.rs /src/packages/sandbox-access/
COPY packages/sandbox-access/src/lib.rs /src/packages/sandbox-access/src/lib.rs
COPY packages/sandbox-access/proto /src/packages/sandbox-access/proto
COPY packages/platform-telemetry /src/packages/platform-telemetry
COPY apps/agent/extensions/sandbox-network-profile /src/apps/agent/extensions/sandbox-network-profile
COPY apps/agent/extensions/sandbox-placement-policy /src/apps/agent/extensions/sandbox-placement-policy
COPY apps/agent/extensions/otlp-export /src/apps/agent/extensions/otlp-export
COPY apps/agent/extensions/secret-redact /src/apps/agent/extensions/secret-redact
COPY apps/agent/extensions/service-lifecycle /src/apps/agent/extensions/service-lifecycle
COPY apps/studio/server/Cargo.toml apps/studio/server/Cargo.lock ./
COPY apps/studio/server/crates ./crates
COPY apps/studio/server/src ./src
COPY apps/cli/runner/install.sh /src/apps/cli/runner/install.sh
COPY distribution/native/release-active-public-key.pem /src/distribution/native/release-active-public-key.pem
COPY LICENSE /src/LICENSE
COPY apps/studio/web/chatgpt-view-version /src/apps/studio/web/chatgpt-view-version
COPY apps/studio/web/src/surface-words.json /src/apps/studio/web/src/surface-words.json
COPY apps/studio/web/src/turn-failures.json /src/apps/studio/web/src/turn-failures.json
COPY apps/studio/agent-kit /src/apps/studio/agent-kit
# Source snapshots can preserve mtimes older than the shared Cargo target cache.
# Refresh copied inputs when this layer runs so Cargo recompiles the current source.
# Each architecture shares Cargo home, including its download and mutation locks,
# and keeps two compiler caches.
# A kernel lock gives each build exclusive ownership of one compiler cache.
# The source commit is stamped after this layer (see runtime), so a commit that changes no
# backend input reuses this compile.
ARG TARGETARCH
RUN --mount=type=bind,from=adam-sdk,target=/adam-sdk \
    --mount=type=cache,id=studio-cargo-home-${TARGETARCH},from=cargo-cache-seed,source=/warm/cargo-home,target=/usr/local/cargo,sharing=shared \
    --mount=type=cache,id=studio-cargo-target-${TARGETARCH}-0,from=cargo-cache-seed,source=/warm/target,target=/cargo-target-0,sharing=shared \
    --mount=type=cache,id=studio-cargo-target-${TARGETARCH}-1,from=cargo-cache-seed,source=/warm/target,target=/cargo-target-1,sharing=shared <<'BUILD'
set -eu
test -n "$TARGETARCH"
exec 9>/cargo-target-0/.build.lock
if flock -n 9; then
    target=/cargo-target-0
else
    exec 9>/cargo-target-1/.build.lock
    flock 9
    target=/cargo-target-1
fi
printf 'Studio compiler cache %s\n' "$target"
ln -s "$target" target
find /src -path /src/apps/studio/server/target -prune -o -type f -exec touch {} +
# Serve gethamster/adam from the bundle, at the one commit Cargo.lock pins.
adam=https://github.com/gethamster/adam.git
pins=$(sed -n "s|^source = \"git+$adam?rev=\([0-9a-f]\{40\}\)#\1\"$|\1|p" Cargo.lock | sort -u)
test "$(printf '%s\n' "$pins" | grep -c .)" -eq 1 || { echo "Cargo.lock must pin exactly one adam commit" >&2; exit 1; }
rm -rf /tmp/adam.git
git clone --quiet --mirror /adam-sdk/sdk.bundle /tmp/adam.git
git -C /tmp/adam.git cat-file -e "$pins^{commit}" || { echo "The adam bundle lacks commit $pins, which Cargo.lock pins" >&2; exit 1; }
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=url.file:///tmp/adam.git.insteadOf GIT_CONFIG_VALUE_0=$adam \
    CARGO_NET_GIT_FETCH_WITH_CLI=true
cargo build --release --locked --jobs 16
cp target/release/studio /studio
BUILD

# Our Git (WALGIT) ships inside Studio, which starts it as a child process. It is built
# from the commit `distribution/tracks.json` records for walgit. These stages read
# nothing from this repository, so they rebuild only when the commit below changes.
FROM node:24.13.1-bookworm-slim@sha256:a81a03dd965b4052269a57fac857004022b522a4bf06e7a739e25e18bce45af2 AS our-git-web
ADD https://github.com/tobi/walgit.git#80e9a20b29e29aefd16a4dae6f8e274cce85cca5 /src
WORKDIR /src/web
RUN corepack enable && corepack prepare pnpm@10 --activate \
    && pnpm install --frozen-lockfile && pnpm run build && test -f dist/index.html

FROM rust:1.98.1-bookworm@sha256:93ce27a88655056a51dbdd8f5f2d7ddc071c7b0070fb288a37b5a285fc83971e AS our-git
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler libprotobuf-dev pkg-config cmake perl python3 \
    && rm -rf /var/lib/apt/lists/*
ADD https://github.com/tobi/walgit.git#80e9a20b29e29aefd16a4dae6f8e274cce85cca5 /src
WORKDIR /src
COPY --from=our-git-web /src/web/dist ./web/dist
# Keep AWS workload credentials refreshable in the pinned bundled Git service.
COPY apps/studio/patches/walgit-aws-credentials.patch /tmp/walgit-aws-credentials.patch
RUN git apply /tmp/walgit-aws-credentials.patch
# The upstream toolchain file names an older compiler; build with the one this image has.
ENV RUSTUP_TOOLCHAIN=1.98.1 WALGIT_BUILD_SHA=80e9a20b29e29aefd16a4dae6f8e274cce85cca5
ARG TARGETARCH
# Debug data is four fifths of the upstream binary; Studio's image does not carry it.
RUN --mount=type=cache,id=our-git-cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=our-git-cargo-target-${TARGETARCH},target=/src/target,sharing=locked \
    cargo test --release --locked -p walgit-store default_chain_requires_an_absent_standard_pair \
    && cargo build --release --locked -p walgit-cli --bin walgit \
    && strip -o /walgit target/release/walgit

# trixie has the Git 2.47 that Our Git needs; bookworm stops at 2.39.
FROM debian:trixie-slim@sha256:a99cfc517144bc59b1978475ec53b46ecabec7e43635402ee5b77cc54cd1b20a AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git nginx python3 \
    && rm -rf /var/lib/apt/lists/* \
    && git -c pack.allowPackReuse=multi version \
    && nginx -v
COPY --from=backend /studio /usr/local/bin/studio
COPY --from=our-git /walgit /usr/local/bin/walgit
COPY --from=web /src/web/dist /app/web
COPY packages/dependency-preparation/preparation.py /usr/local/lib/system/dependency-preparation/preparation.py
COPY LICENSE /usr/share/licenses/oss-system/LICENSE
# Studio reports this revision in its error telemetry; it reads the sidecar beside its
# executable. Keep this last so only this small layer changes from commit to commit.
ARG SYSTEM_SOURCE_COMMIT
RUN if [ -n "$SYSTEM_SOURCE_COMMIT" ]; then printf '%s\n' "$SYSTEM_SOURCE_COMMIT" > /usr/local/bin/studio.revision; fi
USER 10001:10001
# Studio starts Our Git only where STUDIO_GIT_AUTH_URL is also set, and its proxy (nginx)
# only where STUDIO_PROXY_LISTEN is set.
ENV STUDIO_BIND=0.0.0.0:8080 STUDIO_WEB_DIR=/app/web STUDIO_OUR_GIT_PROGRAM=/usr/local/bin/walgit \
    STUDIO_PROXY_PROGRAM=/usr/sbin/nginx
# Our Git sets pack.allowPackReuse=multi in each repository it serves. With trixie's Git
# 2.47 that mode serves broken packs after pack maintenance replaces packs ("did not
# receive expected object"), and the serving cache stays broken. Environment config wins
# over repository config, and Studio passes its environment to the Our Git child.
ENV GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=pack.allowPackReuse GIT_CONFIG_VALUE_0=single
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/studio"]
