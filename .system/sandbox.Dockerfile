# Project snapshot recipe for System itself. `system snapshot build` passes BASE
# (the pinned thread-minion image) and uses the committed tree as the build context.
# Thread sandboxes have no package-registry or GitHub access, so the Rust toolchain
# and caches of every Cargo and npm dependency are installed here. Threads clone the
# repository into /sandbox/repos; this recipe copies only manifests and lockfiles, so
# a code-only commit does not rebuild the snapshot.
#
# Adam is a private git dependency. The builder forwards a GitHub token as the
# BuildKit secret `github_token`; it is used for one fetch and is not in any layer.
ARG BASE
FROM ${BASE}

# C toolchain, cmake and OpenSSL headers: aws-lc-sys, ring, openssl-sys and the
# bundled SQLite build from source. protoc comes from protoc-bin-vendored.
# python3: agent tests and the repository's check scripts run it.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential ca-certificates cmake curl pkg-config libssl-dev python3 \
 && rm -rf /var/lib/apt/lists/*

# Rust toolchain, readable by the sandbox user, on the default PATH. No ENV: sandboxes
# keep the image PATH but not RUSTUP_HOME, so a rustup proxy would try to download.
# ponytail: pinned here (the repository has no rust-toolchain.toml); keep it equal to
# apps/studio/Dockerfile. Changing it rebuilds the snapshot.
ARG RUST=1.98.1
RUN curl -sSf https://sh.rustup.rs \
    | RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo sh -s -- -y --no-modify-path \
      --profile minimal --component clippy,rustfmt --default-toolchain "$RUST" \
 && chmod -R a+rX /usr/local/rustup /usr/local/cargo \
 && ln -s /usr/local/rustup/toolchains/"$RUST"-*/bin/* /usr/local/bin/

# npm that ships with the base's node release (the base has node but no npm).
RUN version=$(node --version) \
 && case "$(uname -m)" in x86_64) arch=x64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac \
 && curl -sSfL "https://nodejs.org/dist/$version/node-$version-linux-$arch.tar.gz" \
    | tar -xz -C /usr/local --strip-components=1 "node-$version-linux-$arch/lib/node_modules/npm" \
 && ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx

# Every Cargo workspace's manifests and lockfile, and every path dependency's
# manifest, at its repository path. Explicit paths keep the snapshot fingerprint to
# these files (a wildcard would hash the whole repository).
COPY Cargo.toml Cargo.lock /tmp/deps/
COPY packages/system/Cargo.toml /tmp/deps/packages/system/
COPY packages/identity/Cargo.toml /tmp/deps/packages/identity/
COPY packages/provider-library/Cargo.toml /tmp/deps/packages/provider-library/
COPY packages/product-inventory/Cargo.toml /tmp/deps/packages/product-inventory/
COPY packages/model-broker/Cargo.toml packages/model-broker/Cargo.lock /tmp/deps/packages/model-broker/
COPY packages/sandbox-access/Cargo.toml packages/sandbox-access/Cargo.lock /tmp/deps/packages/sandbox-access/
COPY packages/sandbox-credential-relay/Cargo.toml packages/sandbox-credential-relay/Cargo.lock /tmp/deps/packages/sandbox-credential-relay/
COPY packages/sandbox-preview/Cargo.toml packages/sandbox-preview/Cargo.lock /tmp/deps/packages/sandbox-preview/
COPY apps/agent/Cargo.toml apps/agent/Cargo.lock /tmp/deps/apps/agent/
COPY apps/agent/extensions/model-federation/Cargo.toml apps/agent/extensions/model-federation/Cargo.lock /tmp/deps/apps/agent/extensions/model-federation/
COPY apps/agent/extensions/sandbox-network-profile/Cargo.toml /tmp/deps/apps/agent/extensions/sandbox-network-profile/
COPY apps/agent/extensions/sandbox-placement-policy/Cargo.toml /tmp/deps/apps/agent/extensions/sandbox-placement-policy/
COPY apps/agent/extensions/system-shared/Cargo.toml /tmp/deps/apps/agent/extensions/system-shared/
COPY apps/agent/vendor/object_store/Cargo.toml /tmp/deps/apps/agent/vendor/object_store/
COPY apps/studio/server/Cargo.toml apps/studio/server/Cargo.lock /tmp/deps/apps/studio/server/
COPY apps/studio/server/crates/studio-core/Cargo.toml /tmp/deps/apps/studio/server/crates/studio-core/
COPY apps/studio/server/crates/studio-db/Cargo.toml /tmp/deps/apps/studio/server/crates/studio-db/
COPY apps/studio/server/crates/studio-identity/Cargo.toml /tmp/deps/apps/studio/server/crates/studio-identity/

# Cargo cache: all crates of all lockfiles (crates.io and git) in one directory source
# under /sandbox, and /sandbox/.cargo/config.toml that replaces those sources with it
# and keeps cargo offline. Cargo finds that config from every directory under
# /sandbox whatever HOME is, so any clone builds offline. Empty target and build-script
# files stand in for the sources (`links` needs a build script); vendoring reads only
# manifests and lockfiles.
RUN --mount=type=secret,id=github_token,required=true \
    cd /tmp/deps \
 && for manifest in $(find . -name Cargo.toml); do \
      dir=$(dirname "$manifest"); mkdir -p "$dir/src"; touch "$dir/src/lib.rs" "$dir/build.rs"; \
      for target in $(sed -n 's/^path = "\(.*\)"/\1/p' "$manifest"); do \
        mkdir -p "$(dirname "$dir/$target")"; touch "$dir/$target"; \
      done; \
    done \
 && token=$(cat /run/secrets/github_token) \
 && mkdir -p /sandbox/.cargo \
 && GIT_CONFIG_COUNT=1 \
    GIT_CONFIG_KEY_0="url.https://x-access-token:${token}@github.com/.insteadOf" \
    GIT_CONFIG_VALUE_0="https://github.com/" \
    CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_HOME=/tmp/cargo \
    cargo vendor --locked \
      -s packages/model-broker/Cargo.toml \
      -s packages/sandbox-access/Cargo.toml \
      -s packages/sandbox-credential-relay/Cargo.toml \
      -s packages/sandbox-preview/Cargo.toml \
      -s apps/agent/Cargo.toml \
      -s apps/agent/extensions/model-federation/Cargo.toml \
      -s apps/studio/server/Cargo.toml \
      /sandbox/.cargo/vendor > /sandbox/.cargo/config.toml \
 && printf '\n[net]\noffline = true\n' >> /sandbox/.cargo/config.toml \
 && chown -R 1000:1000 /sandbox/.cargo && rm -rf /tmp/deps /tmp/cargo

# npm cache for Studio web, filled from its lockfile, and npm's global config that
# points every user at it and keeps npm offline. Scripts are skipped while filling
# the cache; `npm ci` in a clone runs them offline. Playwright browsers are not
# cached, so browser tests do not run in a thread.
COPY apps/studio/web/package.json apps/studio/web/package-lock.json /tmp/web/
RUN cd /tmp/web && npm ci --ignore-scripts --no-audit --no-fund --cache /sandbox/.npm \
 && printf 'cache=/sandbox/.npm\noffline=true\naudit=false\nfund=false\nupdate-notifier=false\n' \
    > "$(npm config get globalconfig)" \
 && rm -rf /sandbox/.npm/_logs && chown -R 1000:1000 /sandbox/.npm && rm -rf /tmp/web

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
