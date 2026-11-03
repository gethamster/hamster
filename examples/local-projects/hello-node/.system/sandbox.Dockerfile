# Project snapshot recipe. `system snapshot build` passes BASE (the pinned
# thread-minion image) and uses the committed project tree as the build context.
# Thread sandboxes have no package-registry access, so everything a thread needs
# to test this project is installed here.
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

ARG APP=/usr/local/share/system-minion/app
WORKDIR ${APP}
RUN rm -rf ${APP} && mkdir -p ${APP}

# Dependencies first: this layer is reused while package-lock.json is unchanged.
# The .npmrc then keeps npm offline in the thread. The thread commits the app tree
# to git, so git ignores the generated files.
COPY package.json package-lock.json .gitignore ./
RUN npm ci --no-audit --no-fund --cache /tmp/npm-cache && rm -rf /tmp/npm-cache \
 && printf 'offline=true\naudit=false\nfund=false\nupdate-notifier=false\n' > .npmrc \
 && printf '/.npmrc\n' >> .gitignore

# Source last.
COPY index.js ./
COPY test ./test
RUN chown -R 1000:1000 ${APP}

# The sandbox policy makes the image's working directory writable; keep the base's.
WORKDIR /sandbox
