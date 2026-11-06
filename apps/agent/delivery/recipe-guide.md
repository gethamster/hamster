# Writing a sandbox recipe

A sandbox recipe is a repository's `.system/sandbox.Dockerfile`. System builds the
project's snapshot from the recipe on the default branch: the thread image plus the
toolchains and dependency caches the repository needs, so a thread builds and tests
without downloading. The repository is the only source of truth; Studio stores no
recipe.

Each linked repository has its own recipe, and a recipe covers only its own
repository. The builder chains the recipes of a project's repositories into one
snapshot: each recipe's `BASE` is the result of the one before it, and repositories
without a recipe are skipped. Threads clone each repository to
`/sandbox/repos/<repository name>`.

Check a recipe at any time, in the repository root:

```sh
system-agent recipe check            # or: system-agent recipe check /sandbox/repos/<name>
```

It prints one line per finding and a JSON report, and exits non-zero when the recipe
would be refused. Warnings do not refuse a recipe.

## The contract

- Start with `ARG BASE` and end the last stage with `FROM ${BASE}`. Do not start from
  your own image: the snapshot must extend the thread image.
- Do not assume the recipe is first in the chain. `BASE` may already contain another
  repository's toolchains and caches: install idempotently (skip a tool that is
  already at the version you need), use versioned install paths
  (`/usr/local/go1.22.0`), and never remove or downgrade what is there.
- Do not install `gh`. The thread image provides it at `/usr/bin/gh` (2.103.2); an
  apt `gh` overwrites that protected binary and the snapshot is refused.
- `COPY` only explicit manifest, lockfile and version-pin paths, each to the same
  relative path under a scratch directory such as `/tmp/deps/`. Never `COPY . …`,
  never a wildcard, never a path outside the repository, never a bind mount of the
  build context. The builder fingerprints the base image, the recipe and the files
  it copies, so a code-only commit keeps the snapshot and a lockfile change rebuilds
  it. The source itself reaches threads when they clone the repository.
- Copy every manifest and lockfile of each ecosystem the recipe caches (every
  workspace member's `Cargo.toml`, every `package.json` with its lockfile, …). A
  file left out means threads download those dependencies.
- Do not set `USER`, `ENTRYPOINT`, `CMD`, `ENV` or `SHELL`, and end with
  `WORKDIR /sandbox`. Commands get `PATH=/usr/local/bin:/usr/bin:/bin`: link tools
  into `/usr/local/bin`.
- Fill each cache at its `/sandbox` path (where a thread uses it, and where
  `sandbox.env` points), then in the same `RUN` move it into
  `/usr/local/share/system-minion/seed` and `chown -R 1000:1000` it there. In a thread
  and in the builder's offline check, `/sandbox` is an empty volume that hides the
  image's `/sandbox`; the thread entry copies each entry of the seed directory into it
  on first boot. Use a top-level name of your own (`/sandbox/go`), or merge with
  `cp -R /sandbox/.cache/. <seed>/.cache/ && rm -rf /sandbox/.cache` when another
  recipe may share it. The check warns (`cache-not-seeded`) when nothing is moved.
- Do not assume an architecture: the snapshot is built for the thread image's
  platform (`linux/arm64` locally, `linux/amd64` in release). Download tools for
  `uname -m`.
- Never copy secrets (`.env*`, `.npmrc` with a token, keys, credentials) and never
  pass one as `ARG` or `ENV`. The builder holds no credential for private sources.
  Private GitHub git dependencies that `Cargo.lock` or `package-lock.json` pin
  reach the build as the named build context `gitdeps`: Studio fetches each pinned
  commit with the project's GitHub access and the builder mirrors it as a bare
  repository at `gitdeps/github.com/<owner>/<name>`. Declare `FROM scratch AS gitdeps`
  right after `ARG BASE` (it stays empty when nothing is mirrored), mount it only
  in the step that fetches (`RUN --mount=type=bind,from=gitdeps,target=/gitdeps`)
  and point git at it there (`git config --global
  url.file:///gitdeps/github.com/.insteadOf https://github.com/`, with
  `CARGO_NET_GIT_FETCH_WITH_CLI=true` for Cargo). The build log reports each
  dependency as mirrored or not fetched. System's own recipe does this for Adam.
  (An operator build may instead forward a GitHub token as the BuildKit secret
  `github_token`; use it only through `RUN --mount=type=secret,id=github_token` and
  never write it to a file.)

- Read nothing but the repository, the recipe and earlier stages of the recipe: no
  `# syntax=` or `# escape=` parser directive, no `RUN --mount=type=cache` (the build
  daemon is shared), no SSH mount, no secret but `github_token`, no `COPY --from` or
  bind mount `from=` an image (an earlier stage, `gitdeps` included, is fine), and no `ADD` of a URL or git remote (download in a
  `RUN` step and verify a sha256 sum). Write each heredoc marker as its own word
  (`<<EOF`, `<<-EOF`, `<<'EOF'`) and close it.

A production Dockerfile is not a recipe: it starts `FROM` its own base image, copies
the whole repository and runs the application (`CMD`, `EXPOSE`). Keep only its
toolchain installation and dependency step, and rewrite them as above.

## sandbox.env

Coding sessions and validation commands start with a cleared environment and their
own `HOME`, so `ENV` never reaches them. Write the variables tools need to
`/etc/system/sandbox.env`, appending (`>>`) only your own keys: `KEY=VALUE` lines,
values taken literally. Only cache and toolchain locations are accepted, as absolute
paths: `CARGO_HOME`, `RUSTUP_HOME`, `GOMODCACHE`, `GOPATH`, `GOCACHE`, `PIP_CACHE_DIR`,
`UV_CACHE_DIR`, `NPM_CONFIG_CACHE`, `npm_config_cache`, `YARN_CACHE_FOLDER`,
`PNPM_STORE_DIR`, `GRADLE_USER_HOME`, `BUNDLE_PATH`, `GEM_HOME`, `DENO_DIR`,
`COMPOSER_CACHE_DIR`, `NUGET_PACKAGES`, and `CARGO_NET_GIT_FETCH_WITH_CLI` (`true` or
`false`). Every other key is skipped and the check refuses it: put other settings in
the tool's own system configuration. The builder merges every repository's keys; two recipes that set one
key to different values fail the build, so use cache directories other recipes can
share (one `CARGO_HOME` per snapshot) or namespace your own. Write the file with
`printf '%s\n' KEY=VALUE … >> /etc/system/sandbox.env` so the check can read it.

## The offline proof: sandbox.verify

Install an executable `/etc/system/sandbox.verify`. The builder runs it in the new
snapshot with the network off, the variables of `sandbox.env`, as the sandbox user,
in a copy of the commit at `/sandbox/repos/<repository name>`. A failure fails the
build. It should resolve every dependency from the cache and compile the tests
offline, without running them. Use a `COPY <<'VERIFY' /etc/system/sandbox.verify`
heredoc and `chmod 755` it.

## Per ecosystem

Detect ecosystems from the files in the repository; read version pins from the
repository rather than guessing.

| Ecosystem | Manifests and lockfiles | Version pin | Cache (filled here, then moved to the seed directory) and sandbox.env | sandbox.verify |
|---|---|---|---|---|
| Rust | every `Cargo.toml`, `Cargo.lock` | `rust-toolchain.toml` (`channel`) | `CARGO_HOME=/sandbox/.cargo`, filled by `cargo fetch --locked` per workspace (stub `src/lib.rs` files stand in for the source), then `rm -rf` its `registry/src` and `git/checkouts` before the move (extracted copies cargo re-creates offline, most of the size); link the toolchain's own binaries into `/usr/local/bin` | `cargo test --no-run --locked --offline` |
| Node (npm) | `package.json`, `package-lock.json` | `.nvmrc`, `.node-version`, `engines.node` | `npm ci --cache /sandbox/.npm`, then `cache=/sandbox/.npm`, `prefer-offline=true`, `audit=false` in npm's global config (`npm config get globalconfig`). The thread image links Node's `npm`, `pnpm` and `yarn` from `/usr/bin`; a recipe that pins another Node or npm installs it in `/usr/local/bin`, which comes first on PATH | `npm ci --offline` |
| Node (pnpm, yarn) | `package.json`, `pnpm-lock.yaml` / `yarn.lock`, `pnpm-workspace.yaml` | `packageManager` in `package.json` | pnpm store or yarn cache under `/sandbox`, pointed to by global config | `pnpm install --offline --frozen-lockfile` / `yarn install --offline --frozen-lockfile` |
| Python (uv) | `pyproject.toml`, `uv.lock` | `.python-version` | `uv python install --default` into `/usr/local/share/uv/python` (with `UV_PYTHON_BIN_DIR=/usr/local/bin`); `uv sync --frozen --all-groups` with `UV_CACHE_DIR=/sandbox/.cache/uv`; `python-install-dir`, `python-downloads = "never"` and `link-mode = "copy"` in `/etc/uv/uv.toml` (the builder's offline check runs the checkout on another filesystem; threads get `UV_LINK_MODE=hardlink`, which overrides it, because their cache and clone share `/sandbox`). A project with a build backend is installed once from an empty stand-in package so the backend is cached too | `uv sync --frozen --offline`, `python -m compileall`, an import of the package |
| Python (pip, poetry) | `pyproject.toml`, `requirements*.txt`, `poetry.lock` | `.python-version` | `PIP_CACHE_DIR=/sandbox/.cache/pip` filled by `pip download -r …` | `pip install --no-index --find-links …`, `python -m compileall` |
| Go | `go.mod`, `go.sum` (`go.work`) | `toolchain`, else `go` in `go.mod` | `go mod download all` with `GOMODCACHE=/sandbox/go/pkg/mod`; `GOTOOLCHAIN=local` in the toolchain's `go.env` | `GOPROXY=off GOFLAGS=-mod=mod go test -run '^$' -count=1 ./...` |
| Gradle | `build.gradle(.kts)`, `settings.gradle(.kts)`, `gradle.lockfile`, `gradle/libs.versions.toml` | `gradle/wrapper/gradle-wrapper.properties` | `GRADLE_USER_HOME=/sandbox/.gradle`, filled by `./gradlew dependencies` | `./gradlew --offline testClasses` |
| Maven | `pom.xml` | `.mvn/wrapper/maven-wrapper.properties` | `mvn dependency:go-offline -Dmaven.repo.local=/sandbox/.m2/repository`; point `settings.xml` at it | `mvn -o test-compile` |
| .NET | `*.csproj`, `packages.lock.json`, `Directory.Packages.props` | `global.json` | `NUGET_PACKAGES=/sandbox/.nuget/packages`, filled by `dotnet restore --locked-mode` | `dotnet build --no-restore` |
| Ruby | `Gemfile`, `Gemfile.lock` | `.ruby-version` | `BUNDLE_PATH=/sandbox/.bundle`, `bundle install` | `bundle exec ruby -e 'Bundler.require'` with `BUNDLE_FROZEN=true` |

Tools from the thread image's apt repositories need `apt-get update` and
`rm -rf /var/lib/apt/lists/*` in the same `RUN`.

Working examples, each proven offline: `examples/local-projects/hello-python`
(uv), `hello-go`, `hello-node` and `notes` (Rust) in the System repository.

## Delivering a recipe

1. Read the repository: ecosystems, every manifest and lockfile, version pins, and
   the test command.
2. Write `.system/sandbox.Dockerfile`; run `system-agent recipe check` until it
   reports no errors.
3. Commit on the delivery branch and push.
4. Ask for a trial build of that commit (Delivery's `snapshot_trial`). It
   builds the recipe and runs `sandbox.verify` without changing the snapshot threads
   use. Fix the recipe from its log until a trial passes.
5. Open the pull request. Merging it to the default branch builds the snapshot.
