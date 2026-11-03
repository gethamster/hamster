# Project snapshot recipe. `system snapshot build` passes BASE (the pinned
# thread-minion image) and uses the committed project tree as the build context.
# Thread sandboxes have no package-registry access, so everything a thread needs
# to build and test this project is installed here.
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

ARG APP=/usr/local/share/system-minion/app
WORKDIR ${APP}
RUN rm -rf ${APP} && mkdir -p ${APP}

# Dependencies first: this layer is reused while Cargo.lock is unchanged.
# The thread commits the app tree to git, so git ignores the generated files.
COPY Cargo.toml Cargo.lock rust-toolchain.toml .gitignore ./
RUN mkdir -p src .cargo && echo 'fn main() {}' > src/main.rs \
 && CARGO_HOME=/tmp/cargo cargo vendor --locked vendor > .cargo/config.toml \
 && printf '\n[net]\noffline = true\n' >> .cargo/config.toml \
 && printf '/vendor/\n/.cargo/\n' >> .gitignore \
 && rm -rf src /tmp/cargo

# Source last, then a warm build so the first thread build is incremental.
COPY src ./src
RUN CARGO_HOME=/tmp/cargo cargo build --locked --all-targets && rm -rf /tmp/cargo \
 && chown -R 1000:1000 ${APP}

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
