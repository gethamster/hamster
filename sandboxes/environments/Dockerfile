# syntax=docker/dockerfile:1.7
# System environment images, placed only by the lifecycle owner:
#   --target thread-minion   one sandbox per thread (Delivery, coding harnesses, apps)
#   --target team-workspace  one shared sandbox per project (Chief / Discovery)
#
# Always a release build with the model profile from build arguments. The source is
# either the verified Git bundles a release pipeline supplies (SOURCE=bundles, the
# default; context: system.bundle and sdk.bundle) or the working tree `cargo dev`
# builds (SOURCE=checkout; context: the System checkout plus named contexts `adam`
# and `override`). Both produce the same layout. TARGETARCH selects amd64 or arm64.
ARG SOURCE=bundles

FROM rust@sha256:114c7a4425406451c2866b6aafe69fe29b1b298832db1277d411ac73c82d04d6 AS base
ENV RUSTUP_TOOLCHAIN=1.99.0
# A build host may reach the internet only through HTTP(S)_PROXY (Foundry's Kata
# build guests do). curl, cargo, go and uv honor it; Node's fetch (corepack's pnpm and
# yarn downloads) does only with this set. It changes nothing without a proxy, and the
# runtime images start from `os`, so they never inherit it.
ENV NODE_USE_ENV_PROXY=1
WORKDIR /src

FROM base AS source-checkout
COPY --from=override adam-override.toml adam-override.toml
COPY --from=adam . adam
COPY packages/identity system/packages/identity
COPY apps/agent system/apps/agent
COPY packages/dependency-preparation system/packages/dependency-preparation
COPY apps/studio/server/examples/thread-minion/entry.sh system/apps/studio/server/examples/thread-minion/entry.sh
COPY apps/studio/server/examples/thread-minion/app system/apps/studio/server/examples/thread-minion/app

FROM base AS source-bundles
ARG SYSTEM_SOURCE_COMMIT
COPY system.bundle sdk.bundle /inputs/
RUN test -n "$SYSTEM_SOURCE_COMMIT" \
 && git clone --quiet /inputs/system.bundle system \
 && test "$(git -C system rev-parse HEAD)" = "$SYSTEM_SOURCE_COMMIT" \
 && test -z "$(git -C system status --porcelain)" \
 && git clone --quiet --mirror /inputs/sdk.bundle /sdk.git \
 && git config --global url.file:///sdk.git.insteadOf https://github.com/gethamster/adam.git \
 && rev=$(sed -n 's|.*adam.git?rev=\([0-9a-f]\{40\}\)#.*|\1|p' system/apps/agent/Cargo.lock | head -1) \
 && test -n "$rev" && git clone --quiet /sdk.git adam && git -C adam checkout --quiet "$rev" \
 && : > adam-override.toml

FROM source-${SOURCE} AS source

FROM source AS builder
ARG MODEL_PROVIDER
ARG MODEL_ID
# `cargo dev` passes 1: an edit then recompiles System's crates in ~15 s instead of ~50 s.
# Releases keep Cargo's release default (0).
ARG CARGO_INCREMENTAL=0
RUN test -n "$MODEL_PROVIDER" && test -n "$MODEL_ID"
# Not --locked: a checkout build patches only Adam's lockfile entries to the copied source.
RUN --mount=type=cache,id=system-environment-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=system-environment-target,target=/build/target \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo build --release --config "$PWD/adam-override.toml" \
      --manifest-path system/apps/agent/Cargo.toml --bin system-agent --target-dir /build/target \
 && cargo build --release --manifest-path adam/Cargo.toml --locked -p adam-sandbox-openshell \
      --bin adam-openshell-file --target-dir /build/target \
 && mkdir -p /out && cp /build/target/release/system-agent /build/target/release/adam-openshell-file /out/
# Authored definitions for in-sandbox placement: Delivery for threads, Discovery for the
# team workspace, both with the configured model and the local process backend.
RUN export SYSTEM_AGENT_PROFILE=local SYSTEM_AGENT_MODEL_PROVIDER="$MODEL_PROVIDER" \
      SYSTEM_AGENT_MODEL_ID="$MODEL_ID" SYSTEM_AGENT_SANDBOX_BACKEND=process \
 && SYSTEM_AGENT_ROLE=delivery /out/system-agent adam-compile system/apps/agent/delivery \
 && mkdir -p /out/delivery /out/discovery && cp -R system/apps/agent/delivery/.adam /out/delivery/.adam \
 && /out/system-agent adam-compile system/apps/agent \
 && cp -R system/apps/agent/.adam /out/discovery/.adam \
 && printf "SYSTEM_AGENT_MODEL_PROVIDER='%s'\nSYSTEM_AGENT_MODEL_ID='%s'\n" "$MODEL_PROVIDER" "$MODEL_ID" > /out/model.env
RUN find system/packages/identity/src system/apps/agent/src system/apps/agent/extensions \
      system/apps/agent/agent system/apps/agent/delivery \
      adam/crates -type f \( -name "*.rs" -o -name "*.md" -o -name "Cargo.toml" \) -print0 \
    | sort -z | xargs -0 sha256sum > /out/source.sha256 \
 && sha256sum adam-override.toml system/packages/identity/Cargo.toml system/apps/agent/Cargo.toml \
      system/apps/agent/Cargo.lock adam/Cargo.lock >> /out/source.sha256 \
 && sha256sum /out/system-agent /out/adam-openshell-file > /out/binary.sha256 \
 && cp -R system/apps/studio/server/examples/thread-minion/app /out/app \
 && cp system/apps/studio/server/examples/thread-minion/entry.sh /out/entry.sh

# Pinned coding harnesses and a Node runtime for the native architecture.
# Archive digests pin the registry and official upstream artifacts.
FROM base AS compiler-cache
RUN cargo install sccache --version '=0.19.0' --locked --no-default-features --root /sccache

FROM base AS tools
ARG TARGETARCH
RUN set -eu; mkdir -p /tools /x; cd /x; \
    case "$TARGETARCH" in \
      amd64) npm=x64 musl=x86_64-unknown-linux-musl \
        claude=a23e791cbf6e6ac2d6cf29b97993600bcc729343741f8870f1674dd03783b8096aba1b367788619105597112af25aac1077ec853d6db1065d9c2dba1b1ec7a11 \
        codex=bb045a3acad8a202d085cc4033f1a8796af0d1021610c468edcf6033cb0a02f89591940796ef6444b2793e4b9f6d5f800468f2660230885749d0b089d0de9ef3 \
        node=d28a96af6c38596f6d9d97c0ee531c13d238d757742387d1928de822d959e997 ;; \
      arm64) npm=arm64 musl=aarch64-unknown-linux-musl \
        claude=d8162b01872be6af661bfeea0fc34df0c9e1f182ef5b5723e8ef568cb5c78783a8ada03ebe3c006243fb74cc865d0fe7416ff2770e3cde3f06f75766b0c0573c \
        codex=207dbf47ee0e6ab8c6bec01fd659777ddc8bc2b3e060b977bb3a7abbd0b20fdb23d8bc3e5620d27b74016551dd70726cd1e22264583a5a9adcbb2e024596941b \
        node=406fe3fbde1c054adff8b297c16fdb5af6659db327c1ac8acd46b56ef1af9a92 ;; \
      *) echo "unsupported architecture $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSLo claude.tgz "https://registry.npmjs.org/@anthropic-ai/claude-code-linux-$npm/-/claude-code-linux-$npm-2.1.312.tgz"; \
    echo "$claude  claude.tgz" | sha512sum -c -; \
    curl -fsSLo codex.tgz "https://registry.npmjs.org/@openai/codex/-/codex-0.163.0-linux-$npm.tgz"; \
    echo "$codex  codex.tgz" | sha512sum -c -; \
    curl -fsSLo node.tar.xz "https://nodejs.org/dist/v26.13.0/node-v26.13.0-linux-$npm.tar.xz"; \
    echo "$node  node.tar.xz" | sha256sum -c -; \
    tar -xzf claude.tgz package/claude && mv package/claude /tools/claude; \
    tar -xzf codex.tgz "package/vendor/$musl/bin/codex" "package/vendor/$musl/bin/codex-code-mode-host" "package/vendor/$musl/codex-path/rg"; \
    mv "package/vendor/$musl/bin/codex" "package/vendor/$musl/bin/codex-code-mode-host" "package/vendor/$musl/codex-path/rg" /tools/; \
    tar -xJf node.tar.xz "node-v26.13.0-linux-$npm/bin/node" "node-v26.13.0-linux-$npm/lib/node_modules/npm"; \
    mv "node-v26.13.0-linux-$npm/bin/node" /tools/node; \
    mkdir -p /usr/local/toolchains/node; mv "node-v26.13.0-linux-$npm/lib" /usr/local/toolchains/node/; \
    cd /tools && sha256sum claude codex codex-code-mode-host rg node > tools.sha256

RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) cursor_arch=x64; digest=3b475c18ac93af2141892088a14b6c06858a0427608f745cd7bf276dac45bbae ;; \
      arm64) cursor_arch=arm64; digest=26949ec9fae95fdbdc02edf29a7e21065a26b911a7a305455d0e7c35a0a84b3f ;; \
      *) exit 1 ;; \
    esac; \
    curl -fsSLo /tmp/cursor.tgz "https://downloads.cursor.com/lab/2026.03.18-f6873f7/linux/$cursor_arch/agent-cli-package.tar.gz"; \
    echo "$digest  /tmp/cursor.tgz" | sha256sum -c -; \
    mkdir -p /tools/cursor-agent; tar -xzf /tmp/cursor.tgz --strip-components=1 -C /tools/cursor-agent; \
    rm /tmp/cursor.tgz; \
    cd /tools && sha256sum cursor-agent/cursor-agent cursor-agent/node cursor-agent/index.js >> tools.sha256

# GitHub CLI 2.103.2 from its release archive, pinned by digest; threads open pull
# requests with `gh pr create`. Its original reason, `gh pr edit --attach` (2.99.0 and
# later), is gone now that Studio adds a pull request's screenshots. The recipe guide
# and the coding session's GH_TELEMETRY setting name this version, so moving to
# Ubuntu 24.04's 2.45.0 is a separate change to verify on a built image.
RUN set -eu; \
    case "$TARGETARCH" in \
      amd64) digest=62ccf747115ddc61237efffdde66a3c8f70ba249433dc64f70801089b59c59c8 ;; \
      arm64) digest=4c3e99a50bd8b181a3fe9d69b25dd978bac768148d88f01507c6b4d1ef61a443 ;; \
      *) exit 1 ;; \
    esac; \
    gh="gh_2.103.2_linux_$TARGETARCH"; \
    curl -fsSLo /tmp/gh.tgz "https://github.com/cli/cli/releases/download/v2.103.2/$gh.tar.gz"; \
    echo "$digest  /tmp/gh.tgz" | sha256sum -c -; \
    tar -xzf /tmp/gh.tgz -C /tmp "$gh/bin/gh" && mv "/tmp/$gh/bin/gh" /tools/gh; \
    rm -r /tmp/gh.tgz "/tmp/$gh"; \
    cd /tools && sha256sum gh >> tools.sha256

# Toolchains threads build and test projects with, each pinned by its upstream digest
# (Go, uv, rustup-init, Bun, agent-browser and Chrome for Testing archives; npm and
# corepack come from the Node archive above; rustup verifies the Rust toolchain, uv the
# CPython and corepack pnpm and yarn against the digests named here). They install
# read-only under /usr/local/toolchains and are linked from /usr/bin, after
# /usr/local/bin on the sandbox PATH, so a project snapshot's own tools still win.
# Caches and what a project pins (rust-toolchain.toml, go.mod `toolchain`,
# .python-version, `packageManager`) install on demand into /sandbox: see DEFAULTS in
# apps/agent/src/sandbox_env.rs and the rustup links in the thread entry.
FROM tools AS toolchains
RUN set -eu; cd /x; \
    case "$TARGETARCH" in \
      amd64) gnu=x86_64-unknown-linux-gnu \
        go=65efbc80fdc1fa2cd2631cad5b481777a68e8725f34e89f50fc6ac714e379b40 \
        uv=c5221ff41b7892bfc223543883600125f6a47fe845093e0f5bdff4f359196d83 \
        rustup=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55 ;; \
      arm64) gnu=aarch64-unknown-linux-gnu \
        go=a06e99309dbcbdca1a8ccd2282c3ee146e55930886e26b4f1193269587165f49 \
        uv=71279f8d3c67241e807b9d8db872d1bf541579fb9f08b7d1eb1682196d1e57dc \
        rustup=9f608c142e0e38a78957d0661ba1dfaf0b6fb37184cfaa4b9a0aa57af6184282 ;; \
      *) exit 1 ;; \
    esac; \
    t=/usr/local/toolchains; \
    curl -fsSLo go.tgz "https://go.dev/dl/go1.27.3.linux-$TARGETARCH.tar.gz"; \
    echo "$go  go.tgz" | sha256sum -c -; \
    tar -xzf go.tgz -C "$t"; \
    curl -fsSLo uv.tgz "https://github.com/astral-sh/uv/releases/download/0.13.7/uv-$gnu.tar.gz"; \
    echo "$uv  uv.tgz" | sha256sum -c -; \
    mkdir -p "$t/uv"; tar -xzf uv.tgz --strip-components=1 -C "$t/uv"; \
    UV_PYTHON_INSTALL_DIR="$t/uv/python" UV_CACHE_DIR=/x/uv-cache "$t/uv/uv" python install --no-bin 3.15.2; \
    curl -fsSLo rustup-init "https://static.rust-lang.org/rustup/archive/1.29.3/$gnu/rustup-init"; \
    echo "$rustup  rustup-init" | sha256sum -c -; chmod +x rustup-init; \
    env -u RUSTUP_TOOLCHAIN RUSTUP_HOME="$t/rust/rustup" CARGO_HOME="$t/rust/cargo" ./rustup-init -y --quiet --no-modify-path \
      --profile minimal --component clippy,rustfmt --default-toolchain 1.99.1; \
    rm -rf "$t/rust/rustup/downloads" "$t/rust/rustup/tmp" /x/*; \
    cd "$t" && sha256sum go/bin/go uv/uv uv/uvx uv/python/cpython-3.15.2-*/bin/python3.15 rust/cargo/bin/rustup \
      rust/rustup/toolchains/1.99.1-*/bin/cargo rust/rustup/toolchains/1.99.1-*/bin/rustc > /tools/toolchains.sha256

RUN set -eu; cd /x; \
    case "$TARGETARCH" in \
      amd64) npm=x64 bun=x64-baseline cft=linux64 \
        bun_digest=e0446eb55995772eb9894bebae9a6be368d985a8b9271ee124486f9946eedd76 \
        chrome=deafffa74660b34853a4119c361fd427ac8c9fcb62db51ddb8a797cd83a4ba2d ;; \
      arm64) npm=arm64 bun=aarch64 cft=linux-arm64 \
        bun_digest=baa6bb36f51d6e58561e02bbea825038a9df454f673d6d776e8bbf86f8c7850e \
        chrome=b9b910a57b2a15eb3e55000a2339f93a973934a413ebfc6e585a50ec6c42fd6c ;; \
      *) exit 1 ;; \
    esac; \
    t=/usr/local/toolchains; \
    curl -fsSLo bun.zip "https://github.com/oven-sh/bun/releases/download/bun-v1.4.4/bun-linux-$bun.zip"; \
    echo "$bun_digest  bun.zip" | sha256sum -c -; \
    mkdir -p "$t/bun"; unzip -qj bun.zip "bun-linux-$bun/bun" -d "$t/bun"; \
    curl -fsSLo browser.tgz "https://registry.npmjs.org/agent-browser/-/agent-browser-0.41.2.tgz"; \
    echo "fda802281e6bc351042bc48a5a8e3389dedae643b095c96a00b0b43f773af5bb89bca761ae5fdd26429d7cba8619a88d21b5b345daaa4f43f16559305447f67e  browser.tgz" \
      | sha512sum -c -; \
    tar -xzf browser.tgz "package/bin/agent-browser-linux-$npm"; \
    mkdir -p "$t/agent-browser"; install -m 755 "package/bin/agent-browser-linux-$npm" "$t/agent-browser/agent-browser"; \
    curl -fsSLo chrome.zip "https://storage.googleapis.com/chrome-for-testing-public/157.0.8103.38/$cft/chrome-headless-shell-$cft.zip"; \
    echo "$chrome  chrome.zip" | sha256sum -c -; \
    unzip -q chrome.zip -d "$t"; mv "$t/chrome-headless-shell-$cft" "$t/chrome-headless-shell"; \
    rm -rf /x/*; \
    cd "$t" && sha256sum bun/bun agent-browser/agent-browser chrome-headless-shell/chrome-headless-shell \
      >> /tools/toolchains.sha256

# pnpm and yarn through corepack (Node 26 no longer bundles it), activated so either
# works offline: pnpm's first run fetches and verifies its native binary, kept beside
# its wrapper. A project's `packageManager` fetches its own version into COREPACK_HOME
# (/sandbox/.corepack). The activation is a seed the thread entry copies into /sandbox
# on first boot. Corepack uses Node's opt-in proxy support for build downloads.
RUN set -eu; cd /x; \
    curl -fsSLo corepack.tgz "https://registry.npmjs.org/corepack/-/corepack-0.36.0.tgz"; \
    echo "4a2889b01859a9d0623c74c497a393dec012ad1aca21c61340cb15197c7a104fe033c5853306237885fc4edf11894e08bf627a2db4fc2a919f08eb01a51581ff  corepack.tgz" \
      | sha512sum -c -; \
    mkdir -p /usr/local/toolchains/node/lib/node_modules/corepack; \
    tar -xzf corepack.tgz --strip-components=1 -C /usr/local/toolchains/node/lib/node_modules/corepack; \
    rm corepack.tgz; \
    corepack="/tools/node /usr/local/toolchains/node/lib/node_modules/corepack/dist/corepack.js"; \
    export COREPACK_HOME=/usr/local/share/system-minion/seed/.corepack COREPACK_ENABLE_DOWNLOAD_PROMPT=0; \
    export NODE_USE_ENV_PROXY=1; \
    $corepack install -g \
      pnpm@12.16.1+sha512.091d1dee7927575661b25dab3c2ae31cafc1c54d6b71ed6a6600cf0c1cb10434a447eae14015f1b23e2e6bedeed79df94a932e2164d2832280dce3fb32f656d1 \
      yarn@4.18.1+sha512.b2e1e7524f654f2749d32b4ebcb4622473cb5bcbc485df2007e12a154e50162a4d795526768bc5f5b8f81717bfd79deb2472813d86fb5ae2eb551fa9c872b08f; \
    PATH="/tools:$PATH" $corepack pnpm --version; \
    chmod -R a+rX /usr/local/toolchains "$COREPACK_HOME"; \
    rm -rf /root/.cache /tmp/node-compile-cache

# nvm, so a thread can switch Node (`nvm install 24`, `nvm exec 24 npm test`, or an
# .nvmrc); the versions it installs go to NVM_DIR (/sandbox/.nvm).
RUN set -eu; cd /x; \
    curl -fsSLo nvm.tgz "https://github.com/nvm-sh/nvm/archive/refs/tags/v0.41.0.tar.gz"; \
    echo "532560c9ecc6ef484279fcc1c600e9346537bc7913b891ffd0ec0caca5072694  nvm.tgz" | sha256sum -c -; \
    mkdir -p /usr/local/toolchains/nvm; \
    tar -xzf nvm.tgz --strip-components=1 -C /usr/local/toolchains/nvm \
      nvm-0.41.0/nvm.sh nvm-0.41.0/nvm-exec nvm-0.41.0/LICENSE.md; \
    rm nvm.tgz; chmod -R a+rX /usr/local/toolchains/nvm; \
    cd /usr/local/toolchains && sha256sum nvm/nvm.sh nvm/nvm-exec >> /tools/toolchains.sha256

FROM nvcr.io/nvidia/base/ubuntu@sha256:d9461f428eea54e553add3a5158a0f245c6e1ea73efc59fff8e98e3d4a38e378 AS os

# The files both environments share, gathered so each target installs its OS packages
# before copying them: a source edit then leaves the package layer cached.
FROM scratch AS shared
COPY --from=builder /out/system-agent /usr/local/bin/system-agent
COPY --from=builder /out/source.sha256 /out/binary.sha256 /out/model.env /usr/local/share/system-minion/
COPY --from=builder /out/entry.sh /usr/local/bin/system-minion-entry
COPY --from=tools /tools/rg /usr/local/bin/rg
COPY --from=tools /tools/tools.sha256 /usr/local/share/system-minion/tools.sha256

FROM os AS team-workspace
COPY --from=shared / /
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
COPY --from=builder --chown=1000:1000 /out/discovery/.adam/ /sandbox/.adam/

FROM os AS thread-minion
COPY --from=compiler-cache /sccache/bin/sccache /usr/bin/sccache
COPY --from=source /src/system/packages/dependency-preparation/preparation.py /usr/local/lib/system/dependency-preparation/preparation.py

# git clones and pushes the project's GitHub repositories; gh opens pull requests.
# Both reach GitHub only with credential placeholders the gateway substitutes. gh
# sits at /usr/bin/gh, the path the thread policy names.
# curl downloads the Node versions nvm installs. The C toolchain, pkg-config, OpenSSL headers and CMake build native crates and Node
# or Python modules; the libraries and fonts are what headless Chromium needs, and
# libatomic is what Node needs.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git \
      build-essential pkg-config libssl-dev cmake \
      libnss3 libnspr4 libatk1.0-0t64 libatk-bridge2.0-0t64 libcups2t64 libdrm2 libxkbcommon0 \
      libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1 libasound2t64 libpango-1.0-0 \
      libcairo2 libdbus-1-3 fontconfig fonts-liberation libatomic1 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=toolchains /usr/local/toolchains/ /usr/local/toolchains/
COPY --from=toolchains /tools/toolchains.sha256 /usr/local/share/system-minion/toolchains.sha256
COPY --from=toolchains --chown=1000:1000 /usr/local/share/system-minion/seed/.corepack/ \
     /usr/local/share/system-minion/seed/.corepack/
COPY --from=tools /tools/node /usr/local/bin/node
RUN set -eu; t=/usr/local/toolchains; \
    ln -s "$t/node/lib/node_modules/npm/bin/npm-cli.js" /usr/bin/npm; \
    ln -s "$t/node/lib/node_modules/npm/bin/npx-cli.js" /usr/bin/npx; \
    ln -s "$t/node/lib/node_modules/corepack/dist/corepack.js" /usr/bin/corepack; \
    corepack enable --install-directory /usr/bin pnpm yarn; \
    ln -s "$t/go/bin/go" "$t/go/bin/gofmt" "$t/uv/uv" "$t/uv/uvx" "$t/bun/bun" \
      "$t/agent-browser/agent-browser" /usr/bin/; \
    ln -s "$t/bun/bun" /usr/bin/bunx; \
    python=$(echo "$t"/uv/python/cpython-3.15.2-*/bin/python3.15); \
    ln -s "$python" /usr/bin/python3; ln -s "$python" /usr/bin/python; \
    for tool in cargo cargo-clippy cargo-fmt clippy-driver rustc rustdoc rustfmt rustup; do \
      ln -s "$t/rust/cargo/bin/$tool" "/usr/bin/$tool"; \
    done
# nvm is a shell function and every command starts a new shell, so this command form
# sources it first. nvm-exec must sit beside nvm.sh in NVM_DIR.
COPY --chmod=755 <<'NVM' /usr/bin/nvm
#!/bin/bash
export NVM_DIR="${NVM_DIR:-/sandbox/.nvm}"
mkdir -p "$NVM_DIR"
for file in nvm.sh nvm-exec; do
  [ -e "$NVM_DIR/$file" ] || ln -sf "/usr/local/toolchains/nvm/$file" "$NVM_DIR/$file"
done
. /usr/local/toolchains/nvm/nvm.sh --no-use
nvm "$@"
NVM
COPY --from=tools /tools/gh /usr/bin/gh
# The Docker CLI and its BuildKit client (docker:28.5.2-cli, buildx 0.29.1). The
# Docker-capable Delivery work uses the runtime's daemon; this image has no daemon.
COPY --from=docker@sha256:625d9431a9f54c5a2bc90f24f0e1c3d55b1349fd857dd85035f98c2c9acbdd4d \
     /usr/local/bin/docker /usr/local/bin/docker
COPY --from=docker@sha256:625d9431a9f54c5a2bc90f24f0e1c3d55b1349fd857dd85035f98c2c9acbdd4d \
     /usr/local/libexec/docker/cli-plugins/docker-buildx /usr/local/libexec/docker/cli-plugins/docker-buildx
# Cargo defaults for every project's thread builds. The thread entry copies this file
# to $CARGO_HOME/config.toml (/sandbox/.cargo) when none is there; cargo reads that
# last, so a repository's own .cargo/config.toml (or CARGO_* variables) overrides it.
# Never put a cargo config at /.cargo: the sandbox's Landlock read list excludes it,
# and cargo fails on a config file it can see but not read. Incremental data and full
# debug info are most of a debug target/ (measured: 1.9 GB to 0.7 GB for one
# workspace), and threads keep target/ on the /sandbox volume. Line tables keep panic
# backtraces readable. Config profile settings also override Cargo.toml's.
RUN mkdir -p /usr/local/share/system-minion \
 && printf '%s\n' '[build]' 'incremental = false' '' '[profile.dev]' 'debug = "line-tables-only"' \
      '' '[profile.dev.package."*"]' 'debug = false' > /usr/local/share/system-minion/cargo-config.toml
COPY --from=shared / /
WORKDIR /sandbox
CMD ["/bin/sleep", "infinity"]
COPY --from=builder /out/adam-openshell-file /usr/local/bin/adam-openshell-file
COPY --from=builder --chown=1000:1000 /out/delivery/.adam/ /sandbox/.adam/
COPY --from=tools /tools/claude /tools/codex /tools/codex-code-mode-host /usr/local/bin/
COPY --from=tools /tools/cursor-agent /opt/cursor-agent
RUN ln -s /opt/cursor-agent/cursor-agent /usr/local/bin/cursor-agent
COPY --from=builder /out/app/ /usr/local/share/system-minion/app/
