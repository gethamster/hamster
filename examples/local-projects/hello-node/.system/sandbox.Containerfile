# Project snapshot recipe. `system snapshot build` passes BASE (the pinned
# thread-minion image) and uses the committed project tree as the build context.
# The snapshot is a warm cache: the toolchain and every dependency of the lockfile
# are installed here; a thread downloads only what it adds (the npm registry,
# read-only).
ARG BASE
FROM ${BASE}

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*

# The base has node in /usr/local/bin but no npm. Install the npm that ships with
# that exact node release, for the image's own architecture, on the default PATH.
RUN version=$(node --version) \
 && case "$(uname -m)" in x86_64) arch=x64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac \
 && curl -sSfL "https://nodejs.org/dist/$version/node-$version-linux-$arch.tar.gz" \
    | tar -xz -C /usr/local --strip-components=1 "node-$version-linux-$arch/lib/node_modules/npm" \
 && ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx

# Dependency cache: npm's cache, filled by `npm ci` from the lockfile at
# /sandbox/.npm (where a thread uses it) and moved to /usr/local/share/system-minion/seed,
# which the thread entry copies into /sandbox on first boot: on hosted Kata /sandbox is
# an empty persistent volume mounted over the image, and the sandbox filesystem policy
# admits writes only to /sandbox and /tmp. npm's global config (/usr/local/etc/npmrc)
# points every user at the copy in /sandbox and prefers it. A global config applies
# whatever HOME is (coding sessions use another HOME), so `npm ci` in any clone of the
# project installs from the cache. This layer is reused while the lockfile is unchanged.
COPY package.json package-lock.json /tmp/deps/
RUN cd /tmp/deps && npm ci --no-audit --no-fund --cache /sandbox/.npm \
 && printf 'cache=/sandbox/.npm\nprefer-offline=true\naudit=false\nfund=false\nupdate-notifier=false\n' \
    > "$(npm config get globalconfig)" \
 && mkdir -p /usr/local/share/system-minion/seed && mv /sandbox/.npm /usr/local/share/system-minion/seed/.npm \
 && chown -R 1000:1000 /usr/local/share/system-minion/seed/.npm && rm -rf /tmp/deps

# The example application, for threads of a project without a linked repository.
# A project with a linked repository stops here: threads clone its source.
ARG APP=/usr/local/share/system-minion/app
WORKDIR ${APP}
RUN rm -rf ${APP} && mkdir -p ${APP}
# The thread commits the app tree to git, so git ignores node_modules (.gitignore).
COPY package.json package-lock.json .gitignore index.js ./
COPY test ./test
# Installed from the cache, so `npm test` works at once.
RUN npm ci --cache /usr/local/share/system-minion/seed/.npm && rm -rf /usr/local/share/system-minion/seed/.npm/_logs \
 && chown -R 1000:1000 ${APP} /usr/local/share/system-minion/seed/.npm

# The builder's offline check: it runs this with networking off, the environment of
# /etc/system/sandbox.env, and a copy of the commit at /sandbox/repos/<repository>.
RUN mkdir -p /etc/system \
 && printf '#!/bin/sh\nset -eu\nnpm ci --offline --no-audit --no-fund\n' > /etc/system/sandbox.verify \
 && chmod 755 /etc/system/sandbox.verify

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
