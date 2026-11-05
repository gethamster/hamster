# Project snapshot recipe for System itself. `system snapshot build` passes BASE
# (the pinned thread-minion image) and uses the committed tree as the build context.
# The snapshot is a warm cache: the Rust toolchain and every Cargo and npm dependency
# of the lockfiles are installed here, so a thread builds without downloading. A
# thread that adds or bumps a dependency downloads it: the thread policy admits
# crates.io for cargo and the npm registry for node, read-only. Threads clone the
# repository into /sandbox/repos; this recipe copies only manifests and lockfiles, so
# a code-only commit does not rebuild the snapshot.
#
# Coding sessions and validation commands start with a cleared environment, so `ENV`
# does not reach them; /etc/system/sandbox.env (written last) is what they receive.
#
# Adam is a private git dependency, fetched one of two ways, neither of which puts
# a credential in a layer:
# - the snapshot builder (owner) mirrors the GitHub git dependencies the lockfiles
#   pin, with the project's GitHub access, into the named build context `gitdeps`
#   (bare repositories at gitdeps/github.com/<owner>/<name>); git reads them
#   through `url.<mirror>.insteadOf` for this step only;
# - an operator build (`system snapshot build`) forwards a GitHub token as the
#   BuildKit secret `github_token`, used for one fetch.
ARG BASE
# Empty unless the builder passes `--build-context gitdeps=<mirrors>`.
FROM scratch AS gitdeps
FROM ${BASE}

# C toolchain, cmake and OpenSSL headers: aws-lc-sys, ring, openssl-sys and the
# bundled SQLite build from source. protoc comes from protoc-bin-vendored.
# python3: agent tests and the repository's check scripts run it.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential ca-certificates cmake curl pkg-config libssl-dev python3 \
 && rm -rf /var/lib/apt/lists/*

# Rust toolchain, readable by the sandbox user, on the default PATH. The links are the
# toolchain's own binaries, not rustup proxies, so they never try to download one.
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
COPY apps/agent/extensions/sandbox-recipe/Cargo.toml /tmp/deps/apps/agent/extensions/sandbox-recipe/
COPY apps/agent/extensions/system-shared/Cargo.toml /tmp/deps/apps/agent/extensions/system-shared/
COPY apps/agent/vendor/object_store/Cargo.toml /tmp/deps/apps/agent/vendor/object_store/
COPY apps/studio/server/Cargo.toml apps/studio/server/Cargo.lock /tmp/deps/apps/studio/server/
COPY apps/studio/server/crates/studio-core/Cargo.toml /tmp/deps/apps/studio/server/crates/studio-core/
COPY apps/studio/server/crates/studio-db/Cargo.toml /tmp/deps/apps/studio/server/crates/studio-db/
COPY apps/studio/server/crates/studio-identity/Cargo.toml /tmp/deps/apps/studio/server/crates/studio-identity/

# Cargo cache: CARGO_HOME holds the registry index, crate archives and git databases of
# every lockfile. It is filled at /sandbox/.cargo, where a thread uses it, then moved
# to the seed directory: on hosted Kata /sandbox is an empty persistent volume mounted
# over the image, and the sandbox filesystem policy admits writes only to /sandbox and
# /tmp, so the cache cannot live elsewhere in the image. The thread entry copies each
# seed entry into /sandbox on first boot (/etc/system/sandbox.env points CARGO_HOME at
# the copy). New downloads land in /sandbox, on the volume. Empty target and build-script files stand in for
# the sources (`links` needs a build script); fetching reads only manifests and
# lockfiles. git fetches Adam (CARGO_NET_GIT_FETCH_WITH_CLI) from the `gitdeps`
# mirrors, or with the operator's token as an HTTP header for this step only, never in
# a URL; the step then fails if the token is anywhere in the cache. Either way cargo
# records Adam under its github.com URL, so threads find it in the cache. Only this
# step mounts the secret, so the npm cache and sandbox.env steps cannot hold it.
# The extracted sources (registry/src, git/checkouts) are left out: about 85% of the
# cache, and cargo re-creates the ones a build uses from the archives and git
# databases without the network. Every thread copies the seed, so this is per thread.
RUN --mount=type=secret,id=github_token \
    --mount=type=bind,from=gitdeps,target=/gitdeps \
    cd /tmp/deps \
 && for manifest in $(find . -name Cargo.toml); do \
      dir=$(dirname "$manifest"); mkdir -p "$dir/src"; touch "$dir/src/lib.rs" "$dir/build.rs"; \
      for target in $(sed -n 's/^path = "\(.*\)"/\1/p' "$manifest"); do \
        mkdir -p "$(dirname "$dir/$target")"; touch "$dir/$target"; \
      done; \
    done \
 && if [ -s /run/secrets/github_token ]; then \
      token=$(cat /run/secrets/github_token); \
      basic=$(printf 'x-access-token:%s' "$token" | base64 -w0); \
      key=http.https://github.com/.extraheader value="Authorization: Basic $basic"; \
    elif [ -d /gitdeps/github.com ]; then \
      token= basic= key=url.file:///gitdeps/github.com/.insteadOf value=https://github.com/; \
    else \
      echo "Adam needs the gitdeps build context (snapshot builder) or the github_token secret" >&2; exit 1; \
    fi \
 && for workspace in \
      Cargo.toml \
      packages/model-broker/Cargo.toml \
      packages/sandbox-access/Cargo.toml \
      packages/sandbox-credential-relay/Cargo.toml \
      packages/sandbox-preview/Cargo.toml \
      apps/agent/Cargo.toml \
      apps/agent/extensions/model-federation/Cargo.toml \
      apps/studio/server/Cargo.toml; do \
      GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0="$key" GIT_CONFIG_VALUE_0="$value" \
      GIT_CONFIG_KEY_1=safe.directory GIT_CONFIG_VALUE_1='*' \
      CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_HOME=/sandbox/.cargo \
      cargo fetch --locked --manifest-path "$workspace" || exit 1; \
    done \
 && if [ -n "$token" ] && grep -rqsF -e "$token" -e "$basic" /sandbox/.cargo; then \
      echo "the GitHub token was written to /sandbox/.cargo" >&2; exit 1; \
    fi \
 && rm -rf /sandbox/.cargo/registry/src /sandbox/.cargo/git/checkouts \
 && mkdir -p /usr/local/share/system-minion/seed \
 && mv /sandbox/.cargo /usr/local/share/system-minion/seed/.cargo \
 && chown -R 1000:1000 /usr/local/share/system-minion/seed/.cargo && rm -rf /tmp/deps

# npm cache for Studio web, filled from its lockfile (at /sandbox/.npm, then moved to
# the seed directory like the Cargo cache), and npm's global config that points every
# user at the copy in /sandbox. npm prefers the cache and downloads only what is missing;
# audit stays off (it posts to the registry, which the thread policy refuses).
# Scripts are skipped while filling the cache; `npm ci` in a clone runs them.
# Playwright browsers are not cached, so browser tests do not run in a thread.
COPY apps/studio/web/package.json apps/studio/web/package-lock.json /tmp/web/
RUN cd /tmp/web && npm ci --ignore-scripts --no-audit --no-fund --cache /sandbox/.npm \
 && printf 'cache=/sandbox/.npm\nprefer-offline=true\naudit=false\nfund=false\nupdate-notifier=false\n' \
    > "$(npm config get globalconfig)" \
 && rm -rf /sandbox/.npm/_logs \
 && mv /sandbox/.npm /usr/local/share/system-minion/seed/.npm \
 && chown -R 1000:1000 /usr/local/share/system-minion/seed/.npm && rm -rf /tmp/web

# The environment coding sessions and validation commands receive (see the top).
# RUSTUP_HOME lets an explicit `rustup` find the installed toolchain.
RUN mkdir -p /etc/system \
 && printf 'CARGO_HOME=/sandbox/.cargo\nRUSTUP_HOME=/usr/local/rustup\nCARGO_NET_GIT_FETCH_WITH_CLI=true\n' \
    > /etc/system/sandbox.env

# The snapshot builder's offline check: with networking off, the environment above
# and a copy of the commit at /sandbox/repos/<repository> (its working directory),
# every lockfile resolves from the caches.
RUN printf '%s\n' '#!/bin/sh' 'set -eu' \
      'for manifest in Cargo.toml packages/model-broker/Cargo.toml packages/sandbox-access/Cargo.toml packages/sandbox-credential-relay/Cargo.toml packages/sandbox-preview/Cargo.toml apps/agent/Cargo.toml apps/agent/extensions/model-federation/Cargo.toml apps/studio/server/Cargo.toml; do' \
      '  cargo fetch --locked --offline --manifest-path "$manifest"' \
      'done' \
      'cd apps/studio/web && npm ci --offline --ignore-scripts --no-audit --no-fund' \
    > /etc/system/sandbox.verify \
 && chmod 755 /etc/system/sandbox.verify

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
