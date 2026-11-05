# Project snapshot recipe. `system snapshot build` passes BASE (the pinned
# thread-minion image) and uses the committed project tree as the build context.
# The snapshot is a warm cache: the toolchain and every dependency of the lockfile
# are installed here; a thread downloads only what it adds (crates.io, read-only).
ARG BASE
FROM ${BASE}

# The C toolchain is required by rusqlite's bundled SQLite.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*

# Toolchain from rust-toolchain.toml, readable by the sandbox user. The links on
# PATH are the toolchain's own binaries, not rustup proxies that could download one.
COPY rust-toolchain.toml /tmp/toolchain/
RUN channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' /tmp/toolchain/rust-toolchain.toml) \
 && curl -sSf https://sh.rustup.rs \
    | RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo sh -s -- -y --no-modify-path --profile minimal --default-toolchain "$channel" \
 && chmod -R a+rX /usr/local/rustup /usr/local/cargo \
 && ln -s /usr/local/rustup/toolchains/"$channel"-*/bin/* /usr/local/bin/
# ponytail: toolchain binaries on the default PATH, so threads need no image ENV.

# Dependency cache: CARGO_HOME holds the registry index and crate archives of
# Cargo.lock. It is filled at /sandbox/.cargo, where a thread uses it, then moved to
# /usr/local/share/system-minion/seed, which the thread entry copies into /sandbox on
# first boot: on hosted Kata /sandbox is an empty persistent volume mounted over the
# image, and the sandbox filesystem policy admits writes only to /sandbox and /tmp.
# New downloads land in /sandbox. Coding sessions and validation commands get CARGO_HOME
# from /etc/system/sandbox.env (they start with a cleared environment and another
# HOME). This layer is reused while the lockfile and manifests are unchanged.
COPY Cargo.toml Cargo.lock rust-toolchain.toml /tmp/deps/
RUN cd /tmp/deps && mkdir src && echo 'fn main() {}' > src/main.rs \
 && CARGO_HOME=/sandbox/.cargo cargo fetch --locked \
 && mkdir -p /etc/system && echo CARGO_HOME=/sandbox/.cargo > /etc/system/sandbox.env \
 && mkdir -p /usr/local/share/system-minion/seed \
 && mv /sandbox/.cargo /usr/local/share/system-minion/seed/.cargo \
 && chown -R 1000:1000 /usr/local/share/system-minion/seed/.cargo && rm -rf /tmp/deps

# The example application, for threads of a project without a linked repository.
# A project with a linked repository stops here: threads clone its source.
ARG APP=/usr/local/share/system-minion/app
WORKDIR ${APP}
RUN rm -rf ${APP} && mkdir -p ${APP}
# The thread commits the app tree to git, so git ignores build output (.gitignore).
COPY Cargo.toml Cargo.lock rust-toolchain.toml .gitignore ./
COPY src ./src
# A warm build from the cache, so the first thread build is incremental.
# It builds against a temporary copy of the cache at its runtime path, so the build
# output refers to the same sources a thread uses.
RUN cp -R --preserve=mode,timestamps /usr/local/share/system-minion/seed/.cargo /sandbox/.cargo \
 && CARGO_HOME=/sandbox/.cargo cargo build --locked --offline --all-targets \
 && rm -rf /sandbox/.cargo && chown -R 1000:1000 ${APP}

# The builder's offline check: it runs this with networking off, the environment of
# /etc/system/sandbox.env, and a copy of the commit at /sandbox/repos/<repository>.
RUN mkdir -p /etc/system \
 && printf '#!/bin/sh\nset -eu\ncargo fetch --locked --offline\n' > /etc/system/sandbox.verify \
 && chmod 755 /etc/system/sandbox.verify

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
