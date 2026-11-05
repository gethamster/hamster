# Project snapshot recipe (Python with uv). The builder passes BASE (the thread
# image, or the snapshot of the project's previous repository) and uses this
# repository's committed tree as the build context. The snapshot is a warm cache:
# uv, the pinned Python and every package of uv.lock are installed here, so a
# thread runs the tests without downloading.
ARG BASE
FROM ${BASE}

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*

# uv at a pinned version, on the default PATH. Skipped when an earlier recipe in
# the chain already installed this version.
ARG UV=0.11.2
RUN [ "$(uv --version 2>/dev/null | cut -d' ' -f2)" = "$UV" ] \
 || curl -LsSf "https://astral.sh/uv/$UV/install.sh" \
    | env UV_INSTALL_DIR=/usr/local/bin UV_NO_MODIFY_PATH=1 sh

# Python from .python-version, installed by uv where every user can read it, with
# python3 on the default PATH. Then the uv cache, filled from the lockfile. The
# project builds itself with hatchling (build-system.requires), so it is installed
# once from an empty stand-in package: that caches the build backend too, or an
# offline `uv sync` in the clone fails. The cache is filled at /sandbox/.cache/uv,
# where a thread uses it, then merged into the seed directory, which the thread entry
# copies into the empty /sandbox volume on first boot.
COPY .python-version pyproject.toml uv.lock /tmp/deps/
RUN cd /tmp/deps \
 && export UV_PYTHON_INSTALL_DIR=/usr/local/share/uv/python UV_CACHE_DIR=/sandbox/.cache/uv \
 && UV_PYTHON_BIN_DIR=/usr/local/bin uv python install --default \
 && chmod -R a+rX /usr/local/share/uv \
 && mkdir -p src/hello_python && touch src/hello_python/__init__.py \
 && uv sync --frozen --all-groups \
 && mkdir -p /usr/local/share/system-minion/seed/.cache \
 && cp -R /sandbox/.cache/. /usr/local/share/system-minion/seed/.cache/ && rm -rf /sandbox/.cache \
 && chown -R 1000:1000 /usr/local/share/system-minion/seed/.cache && rm -rf /tmp/deps

# The environment coding sessions and validation commands receive. sandbox.env
# takes only cache and toolchain locations, so uv's other settings are in its
# system configuration: it finds the installed Python, never downloads another,
# and copies (the cache and the clone are on different filesystems).
RUN mkdir -p /etc/system /etc/uv \
 && printf '%s\n' 'python-install-dir = "/usr/local/share/uv/python"' \
      'python-downloads = "never"' 'link-mode = "copy"' >> /etc/uv/uv.toml \
 && printf '%s\n' UV_CACHE_DIR=/sandbox/.cache/uv >> /etc/system/sandbox.env

# Offline proof, run by the builder in this repository's checkout with the network
# off: install from the cache, compile every module, import the package.
COPY <<'VERIFY' /etc/system/sandbox.verify
#!/bin/sh
set -eu
uv sync --frozen --offline --all-groups
uv run --frozen --offline python -m compileall -q src tests
uv run --frozen --offline python -c 'import hello_python'
VERIFY
RUN chmod 755 /etc/system/sandbox.verify

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
