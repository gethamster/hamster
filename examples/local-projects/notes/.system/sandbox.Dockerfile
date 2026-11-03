# Project snapshot recipe. `system snapshot build` passes BASE (the pinned
# thread-minion image) and uses the committed project tree as the build context.
# Thread sandboxes have no package-registry access, so the toolchain and a cache
# of every dependency in the lockfile are installed here.
ARG BASE
FROM ${BASE}

# The C toolchain is required by rusqlite's bundled SQLite.
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*

# Toolchain from rust-toolchain.toml, readable by the sandbox user.
# No ENV: sandboxes keep the image PATH but not RUSTUP_HOME, so a rustup proxy on
# PATH would look for toolchains in ~/.rustup and try to download them.
COPY rust-toolchain.toml /tmp/toolchain/
RUN channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' /tmp/toolchain/rust-toolchain.toml) \
 && curl -sSf https://sh.rustup.rs \
    | RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo sh -s -- -y --no-modify-path --profile minimal --default-toolchain "$channel" \
 && chmod -R a+rX /usr/local/rustup /usr/local/cargo \
 && ln -s /usr/local/rustup/toolchains/"$channel"-*/bin/* /usr/local/bin/
# ponytail: toolchain binaries on the default PATH, so threads need no image ENV.

# Dependency cache: the crates of Cargo.lock in a directory source under /sandbox,
# and /sandbox/.cargo/config.toml that replaces crates.io with it and keeps cargo
# offline. Cargo finds that config from every directory under /sandbox, whatever
# HOME is (coding sessions use another HOME), so any clone of the project builds
# offline. This layer is reused while the lockfile and manifests are unchanged.
COPY Cargo.toml Cargo.lock rust-toolchain.toml /tmp/deps/
RUN cd /tmp/deps && mkdir src && echo 'fn main() {}' > src/main.rs \
 && mkdir -p /sandbox/.cargo \
 && CARGO_HOME=/tmp/cargo cargo vendor --locked /sandbox/.cargo/vendor > /sandbox/.cargo/config.toml \
 && printf '\n[net]\noffline = true\n' >> /sandbox/.cargo/config.toml \
 && chown -R 1000:1000 /sandbox/.cargo && rm -rf /tmp/deps /tmp/cargo

# The example application, for threads of a project without a linked repository.
# A project with a linked repository stops here: threads clone its source.
ARG APP=/usr/local/share/system-minion/app
WORKDIR ${APP}
RUN rm -rf ${APP} && mkdir -p ${APP}
# The thread commits the app tree to git, so git ignores build output (.gitignore).
COPY Cargo.toml Cargo.lock rust-toolchain.toml .gitignore ./
COPY src ./src
# A warm build from the cache, so the first thread build is incremental.
RUN CARGO_HOME=/tmp/cargo cargo --config /sandbox/.cargo/config.toml build --locked --all-targets \
 && rm -rf /tmp/cargo && chown -R 1000:1000 ${APP}

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
