# Project snapshot recipe (Go). The builder passes BASE (the thread image, or the
# snapshot of the project's previous repository) and uses this repository's
# committed tree as the build context. The snapshot is a warm cache: the Go
# toolchain of go.mod and every module of go.sum are installed here, so a thread
# builds and tests without downloading.
ARG BASE
FROM ${BASE}

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*

# The toolchain go.mod names (`toolchain`, else `go`), in a versioned directory,
# linked onto the default PATH. Skipped when an earlier recipe installed it.
# The module cache is filled at /sandbox/go, where a thread uses it, then moved to
# the seed directory, which the thread entry copies into the empty /sandbox volume.
COPY go.mod go.sum /tmp/deps/
RUN version=$(sed -n 's/^toolchain go\(.*\)/\1/p' /tmp/deps/go.mod) \
 && version=${version:-$(sed -n 's/^go \(.*\)/\1/p' /tmp/deps/go.mod)} \
 && case "$(uname -m)" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac \
 && if [ ! -x "/usr/local/go$version/bin/go" ]; then \
      mkdir -p "/usr/local/go$version" \
      && curl -sSfL "https://go.dev/dl/go$version.linux-$arch.tar.gz" \
         | tar -xz -C "/usr/local/go$version" --strip-components=1; \
    fi \
 && sed -i 's/^GOTOOLCHAIN=.*/GOTOOLCHAIN=local/' "/usr/local/go$version/go.env" \
 && ln -sf "/usr/local/go$version/bin/go" "/usr/local/go$version/bin/gofmt" /usr/local/bin/ \
 && cd /tmp/deps \
 && GOMODCACHE=/sandbox/go/pkg/mod GOTOOLCHAIN=local go mod download all \
 && mkdir -p /usr/local/share/system-minion/seed \
 && mv /sandbox/go /usr/local/share/system-minion/seed/go \
 && chown -R 1000:1000 /usr/local/share/system-minion/seed/go && rm -rf /tmp/deps

# The environment coding sessions and validation commands receive. sandbox.env
# takes only cache and toolchain locations, so GOTOOLCHAIN=local (go never
# downloads another toolchain) is set in the toolchain's own go.env above.
RUN mkdir -p /etc/system \
 && printf '%s\n' GOMODCACHE=/sandbox/go/pkg/mod >> /etc/system/sandbox.env

# Offline proof, run by the builder in this repository's checkout with the network
# off: resolve every module from the cache and compile every test binary.
COPY <<'VERIFY' /etc/system/sandbox.verify
#!/bin/sh
set -eu
export GOPROXY=off GOFLAGS=-mod=mod
go mod verify
go test -run '^$' -count=1 ./...
VERIFY
RUN chmod 755 /etc/system/sandbox.verify

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
