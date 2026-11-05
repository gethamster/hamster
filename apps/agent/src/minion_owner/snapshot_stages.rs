//! What runs inside a snapshot build sandbox, and how the owner reads it.
//!
//! A project links one or more repositories. Each repository whose commit has
//! `.system/sandbox.Containerfile` is one stage: its recipe builds on the previous
//! stage's image (the first on the runtime's thread image) with that
//! repository's tree as the build context. After each stage the builder copies
//! out the stage's `/etc/system/sandbox.env` and moves its
//! `/etc/system/sandbox.verify` to `/etc/system/sandbox.verify.d/<repository>`,
//! so the next recipe cannot overwrite it. A final builder stage writes the
//! merged `sandbox.env`; two repositories that set one key to different values
//! fail the build, naming both. Each `sandbox.verify.d` script then runs with
//! networking off, the merged environment, and fresh copies of the
//! repositories at `/sandbox/repos/<repository>` (the script's working
//! directory).
use anyhow::{Result, bail, ensure};
use sha2::{Digest, Sha256};

/// The recipe path in each repository.
pub const RECIPE: &str = ".system/sandbox.Containerfile";
/// The most repositories one snapshot chains (Studio records at most this many).
pub const MAX_REPOSITORIES: usize = 10;
/// Exit codes of [`STAGES`] and [`FINISH`].
pub const EXIT_BUILD: i32 = 10;
pub const EXIT_CHECK: i32 = 11;
pub const EXIT_USER: i32 = 12;

/// Starts a script in its own session, detached from the exec stream that
/// launched it, so a broken stream (the gateway relay drops long streams) does
/// not end a build step. Writes the script's stdout, stderr and, last, its exit
/// code to `/sandbox/build/jobs/<job>.{out,err,code}`. Arguments: the job name,
/// the script, then the script's arguments.
pub const DETACH: &str = r#"set -eu
dir=/sandbox/build/jobs job=$1 script=$2; shift 2
mkdir -p "$dir" && rm -f "$dir/$job".*
printf '%s' "$script" > "$dir/$job.sh"
setsid -f /bin/sh -c 'd=$1 j=$2; shift 2; /bin/sh "$d/$j.sh" "$@" >"$d/$j.out" 2>"$d/$j.err"; echo $? >"$d/$j.tmp"; mv "$d/$j.tmp" "$d/$j.code"' \
  detach "$dir" "$job" "$@" </dev/null >/dev/null 2>&1
"#;

/// Exits 0 once the detached job (the argument) has finished, else 1.
pub const DETACHED_DONE: &str = r#"[ -f "/sandbox/build/jobs/$1.code" ]"#;

/// Replays a finished detached job: its stdout, its stderr and its exit code.
pub const DETACHED_RESULT: &str = r#"d=/sandbox/build/jobs
cat "$d/$1.out"; cat "$d/$1.err" >&2; exit "$(cat "$d/$1.code")"
"#;

/// The build-context paths the recipe reads, from the shared recipe crate that
/// `system snapshot build` also uses; `None` means the whole repository.
pub use system_sandbox_recipe::context_paths;

/// One stage's fingerprint on `base`: the base, the recipe and the git objects
/// of the files it copies, each length-prefixed (as `system snapshot build`).
/// A snapshot's fingerprint chains its stages: each stage's base is the
/// previous stage's fingerprint, so one repository gives exactly the CLI's
/// fingerprint and a change in any stage (or the thread image) changes it.
pub fn fingerprint(base: &str, recipe: &[u8], source: &str) -> String {
    let mut hasher = Sha256::new();
    for part in [base.as_bytes(), recipe, source.as_bytes()] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("sha256:{:x}", hasher.finalize())
}

/// A value the sandbox scripts may name: no shell metacharacters.
pub fn safe(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@+=".contains(&b))
}

/// The directory (and `sandbox.verify.d` name) of a repository: the last part
/// of its name.
pub fn directory(full_name: &str) -> String {
    full_name
        .rsplit('/')
        .next()
        .unwrap_or("repo")
        .trim_end_matches(".git")
        .to_owned()
}

/// Merges each stage's `sandbox.env` (stage order) into one file. A key two
/// repositories set to different values fails, naming both repositories.
pub fn merge_env(stages: &[(String, Vec<u8>)]) -> Result<String> {
    let mut merged: Vec<(String, String, String)> = Vec::new();
    for (repository, bytes) in stages {
        let entries = crate::sandbox_env::parse(bytes)
            .map_err(|reason| anyhow::anyhow!("{repository}'s sandbox.env is {reason}"))?;
        for (key, value) in entries {
            match merged.iter().find(|(existing, _, _)| *existing == key) {
                Some((_, earlier, owner)) if *earlier != value => bail!(
                    "sandbox.env conflict: {key} is {earlier:?} in {owner} and {value:?} in {repository}"
                ),
                Some(_) => {}
                None => merged.push((key, value, repository.clone())),
            }
        }
    }
    Ok(merged
        .iter()
        .map(|(key, value, _)| format!("{key}={value}\n"))
        .collect())
}

/// Where the owner copies the git bundles Studio serves (see [`CLONE`] and
/// [`MIRROR`]); each script removes the bundles it used.
pub const BUNDLES: &str = "/sandbox/.bundles";

/// Clones one repository from a git bundle (Studio fetched it with its own
/// credential, one commit deep, as `refs/commit/<commit>`) into
/// `/sandbox/build/repos/<dir>` and prints the commit, then the recipe (base64)
/// or `NONE`. The commit is listed as shallow, so the bundle needs no history
/// and the commit ID is the source's. With a commit, that commit is checked
/// out; with `-`, the bundle's (the default branch tip). With a recipe
/// (base64), it replaces the repository's recipe in a local commit, so the
/// build context holds it. Arguments: bundle, directory, commit or `-`, recipe
/// or `-`, and optionally the directory to clone into (default
/// `/sandbox/build/repos`).
pub const CLONE: &str = r#"set -eu
bundle=$1 dir=$2 commit=$3 recipe=$4 root=${5:-/sandbox/build/repos}
mkdir -p "$root"
cd "$root"
rm -rf "$dir"
if [ "$commit" = - ]; then
  commit=$(git bundle list-heads "$bundle" | sed -n '1s/ .*//p')
fi
git init --quiet "$dir" >&2
printf '%s\n' "$commit" > "$dir/.git/shallow"
git -C "$dir" fetch --quiet --no-tags "$bundle" "+refs/commit/$commit:refs/commit/$commit" >&2
rm -f "$bundle"
git -C "$dir" -c advice.detachedHead=false checkout --quiet "$commit" >&2
git -C "$dir" rev-parse HEAD
if [ "$recipe" != - ]; then
  mkdir -p "$dir/.system"
  printf '%s' "$recipe" | base64 -d > "$dir/.system/sandbox.Containerfile"
  git -C "$dir" add .system/sandbox.Containerfile
  git -C "$dir" -c user.name=System -c user.email=system@localhost commit --quiet --allow-empty -m 'Uploaded snapshot recipe' >&2
fi
if git -C "$dir" cat-file -e "HEAD:.system/sandbox.Containerfile" 2>/dev/null; then
  git -C "$dir" cat-file -p "HEAD:.system/sandbox.Containerfile" | base64 | tr -d '\n'; echo
else
  echo NONE
fi
"#;

/// Prints `path=<git object>` for each path of the repository in the first
/// argument (the empty path is the tree).
pub const OBJECTS: &str = r#"set -eu
dir=$1; shift
for path in "$@"; do
  if [ -z "$path" ]; then rev=HEAD^{tree}; else rev="HEAD:$path"; fi
  printf '%s=%s\n' "$path" "$(git -C "/sandbox/build/repos/$dir" rev-parse --verify --quiet "$rev" || true)"
done
"#;

/// The named build context a recipe mounts to read its private git
/// dependencies: `--mount=type=bind,from=gitdeps,target=/gitdeps`.
pub const GITDEPS_CONTEXT: &str = "gitdeps";

/// Prints the GitHub git dependencies the lockfiles of the repository in the
/// first argument pin (`Cargo.lock` sources and `package-lock.json` resolved
/// URLs, at HEAD), one per line, as written.
pub const GIT_DEPENDENCIES: &str = r##"set -eu
cd "/sandbox/build/repos/$1"
git grep -h -I -o -E 'git\+(https://github\.com/|ssh://git@github\.com/)[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+[^"#[:space:]]*#[0-9a-f]{40}' \
  HEAD -- '*Cargo.lock' '*package-lock.json' | sort -u || true
"##;

/// Mirrors git dependencies into `/sandbox/build/gitdeps/<dir>/github.com/<owner>/<name>`
/// (bare repositories, each holding its pinned commits as `refs/commit/<commit>`,
/// and a `<name>.git` link), the named build context [`GITDEPS_CONTEXT`] of
/// that stage. Arguments: the directory, then `<owner>/<name> <commit> <bundle>`
/// triples. Studio fetched each bundle with the project's GitHub access (or
/// anonymously without one); `-` is a dependency Studio could not fetch. A
/// dependency that is not mirrored is reported, not fatal: the recipe fails
/// if it needs it. The report is `gitdeps/<dir>.txt`.
pub const MIRROR: &str = r#"set -u
dir=$1; shift
export GIT_TERMINAL_PROMPT=0
mkdir -p /sandbox/build/gitdeps
cd /sandbox/build/gitdeps
rm -rf "$dir" "$dir.txt"
root=$dir/github.com
bundles=
while [ $# -ge 3 ]; do
  repo=$1 commit=$2 bundle=$3; shift 3
  if [ "$bundle" != - ]; then
    bundles="$bundles $bundle"
    mkdir -p "$root/$repo" && { [ -f "$root/$repo/HEAD" ] || git init --quiet --bare "$root/$repo" >&2; } || exit 1
    printf '%s\n' "$commit" >> "$root/$repo/shallow"
    if git -C "$root/$repo" fetch --quiet --no-tags "$bundle" "+refs/commit/$commit:refs/commit/$commit" >&2; then
      echo "git dependency github.com/$repo $commit: mirrored" >> "$dir.txt"
      continue
    fi
    grep -v "^$commit\$" "$root/$repo/shallow" > "$root/$repo/shallow.kept"; mv "$root/$repo/shallow.kept" "$root/$repo/shallow"
  fi
  echo "git dependency github.com/$repo $commit: not fetched with the project's GitHub access" >> "$dir.txt"
done
[ -z "$bundles" ] || rm -f $bundles
for path in "$root"/*/*; do
  [ -d "$path" ] && [ ! -L "$path" ] && [ ! -e "$path.git" ] && ln -s "${path##*/}" "$path.git"
done
cat "$dir.txt" 2>/dev/null || true
"#;

/// Builds each stage (arguments: base image, then the stage directories in
/// order) and leaves the last one as `system-snapshot:staged`, each stage's
/// `sandbox.env` in `out/env/<dir>`. A stage with mirrored git dependencies
/// gets them as the named build context [`GITDEPS_CONTEXT`]. The base must be
/// in the build daemon already (the owner loads it): a build never pulls it.
/// The log is `out/build.log`. Exit 10: a build failed; 12: a recipe changed
/// the image's user.
pub const STAGES: &str = r#"set -u
base=$1; shift
cd /sandbox/build
rm -rf out && mkdir -p out/env
exec >out/build.log 2>&1
export DOCKER_BUILDKIT=1
docker image inspect "$base" >/dev/null 2>&1 || { echo "the thread image $base is not in the build daemon"; exit 10; }
docker tag "$base" system-snapshot-base:build || exit 10
platform=$(docker image inspect --format '{{.Os}}/{{.Architecture}}{{with .Variant}}/{{.}}{{end}}' "$base") || exit 10
user=$(docker image inspect --format '{{.Config.User}}' "$base") || exit 10
previous=system-snapshot-base:build
for dir in "$@"; do
  echo "==> stage $dir: docker build ($platform)"
  contexts=
  if [ -d "gitdeps/$dir" ]; then
    cat "gitdeps/$dir.txt"
    contexts="--build-context gitdeps=/sandbox/build/gitdeps/$dir"
  fi
  git -C "repos/$dir" archive --format=tar HEAD \
    | docker build --progress=plain --platform "$platform" --build-arg BASE="$previous" $contexts \
        -f .system/sandbox.Containerfile -t "system-snapshot:stage-$dir" - || exit 10
  if [ "$(docker image inspect --format '{{.Config.User}}' "system-snapshot:stage-$dir")" != "$user" ]; then
    echo "the recipe of $dir changes the image's USER; a snapshot must start as the thread image does"
    exit 12
  fi
  stage=$(docker create "system-snapshot:stage-$dir") || exit 10
  # Most recipes write no sandbox.env: keep tar's "not a tar archive" out of the log.
  docker cp "$stage:/etc/system/sandbox.env" - 2>/dev/null | tar -xO 2>/dev/null > "out/env/$dir" || rm -f "out/env/$dir"
  docker rm "$stage" >/dev/null
  printf 'ARG BASE\nFROM ${BASE}\nRUN mkdir -p /etc/system/sandbox.verify.d && if [ -e /etc/system/sandbox.verify ]; then mv /etc/system/sandbox.verify /etc/system/sandbox.verify.d/%s; fi\n' "$dir" \
    | docker build --progress=plain --platform "$platform" --build-arg BASE="system-snapshot:stage-$dir" -t "system-snapshot:moved-$dir" - || exit 10
  docker image rm "system-snapshot:stage-$dir" >/dev/null
  previous="system-snapshot:moved-$dir"
done
docker tag "$previous" system-snapshot:staged || exit 10
for dir in "$@"; do docker image rm "system-snapshot:moved-$dir" >/dev/null 2>&1; done
echo "==> stages built"
"#;

/// Prints `<dir> <base64 sandbox.env>` for each stage that wrote one.
pub const ENVIRONMENTS: &str = r#"set -eu
cd /sandbox/build/out/env
for dir in "$@"; do
  [ -f "$dir" ] || continue
  printf '%s %s\n' "$dir" "$(base64 < "$dir" | tr -d '\n')"
done
"#;

/// Writes the merged `sandbox.env` (base64, `-` for none) over the staged
/// image as `system-snapshot:build`, warns when a recipe wrote under /sandbox,
/// runs every `sandbox.verify.d` script with networking off and, as on hosted
/// Kata, an empty volume at /sandbox holding only fresh copies of the
/// repositories and the caches the thread entry seeds there on first boot (from
/// /usr/local/share/system-minion/seed, as `thread-minion/entry.sh`), and with `save`
/// saves the snapshot and its base to `out/image.tar`. Arguments: merged
/// environment, `save` or `check`, then every repository directory. Exit 10:
/// a build step failed; 11: an offline check failed.
pub const FINISH: &str = r#"set -u
env=$1 mode=$2; shift 2
cd /sandbox/build
exec >>out/build.log 2>&1
export DOCKER_BUILDKIT=1
platform=$(docker image inspect --format '{{.Os}}/{{.Architecture}}{{with .Variant}}/{{.}}{{end}}' system-snapshot:staged) || exit 10
if [ "$env" = - ]; then
  docker tag system-snapshot:staged system-snapshot:build || exit 10
else
  rm -rf out/final && mkdir -p out/final
  printf '%s' "$env" | base64 -d > out/final/sandbox.env
  printf 'FROM system-snapshot:staged\nCOPY sandbox.env /etc/system/sandbox.env\n' > out/final/Dockerfile
  echo "==> merged sandbox.env"; cat out/final/sandbox.env
  docker build --progress=plain --platform "$platform" -t system-snapshot:build out/final || exit 10
fi
docker image rm system-snapshot:staged >/dev/null
# Hosted Kata mounts an empty volume at /sandbox, hiding what a recipe put there.
list='cd /sandbox 2>/dev/null && find . -mindepth 1 -maxdepth 2 | sort'
docker run --rm --network none --entrypoint /bin/sh system-snapshot-base:build -c "$list" > out/sandbox.base 2>/dev/null
docker run --rm --network none --entrypoint /bin/sh system-snapshot:build -c "$list" > out/sandbox.after 2>/dev/null
hidden=$(comm -13 out/sandbox.base out/sandbox.after | head -5 | tr '\n' ' ')
if [ -n "$hidden" ]; then
  echo "WARNING: a recipe leaves files under /sandbox ($hidden). Threads mount an empty volume there and never see them. In the same RUN, move each cache to /usr/local/share/system-minion/seed; threads copy it into /sandbox on first boot."
fi
checks=$(docker run --rm --network none --entrypoint /bin/sh system-snapshot:build -c 'ls /etc/system/sandbox.verify.d 2>/dev/null') || exit 11
if [ -n "$checks" ]; then
  echo "==> offline checks (network none): $(echo $checks)"
  check=$(docker create --network none --mount type=volume,dst=/sandbox,volume-nocopy --entrypoint /bin/sh system-snapshot:build -c '
    for seed in /usr/local/share/system-minion/seed/.[!.]* /usr/local/share/system-minion/seed/*; do
      [ -e "$seed" ] || continue
      target=/sandbox/${seed##*/}
      [ -e "$target" ] || cp -R --preserve=mode,timestamps "$seed" "$target" || exit 1
    done
    set -a; [ ! -f /etc/system/sandbox.env ] || . /etc/system/sandbox.env; set +a
    status=0
    for script in /etc/system/sandbox.verify.d/*; do
      name=$(basename "$script")
      echo "==> offline check: $name"
      (cd "/sandbox/repos/$name" && "$script") || { echo "offline check $name failed"; status=1; }
    done
    exit $status') || exit 11
  for dir in "$@"; do
    git -C "repos/$dir" archive --format=tar --prefix="repos/$dir/" HEAD | docker cp - "$check:/sandbox/" || { docker rm -f -v "$check"; exit 11; }
  done
  docker start --attach "$check"; status=$?
  docker rm -f -v "$check" >/dev/null
  [ "$status" -eq 0 ] || exit 11
else
  echo "==> no sandbox.verify; offline check skipped"
fi
if [ "$mode" = save ]; then
  docker save -o out/image.tar system-snapshot:build system-snapshot-base:build || exit 10
  echo "==> saved"
fi
docker image rm system-snapshot:build >/dev/null
docker builder prune --force --keep-storage 10GB >/dev/null 2>&1 || true
"#;

/// The check on the target runtime, in a sandbox placed from the candidate
/// with the thread policy (after [`CLONE`] put fresh copies in /sandbox/repos):
/// seeds /sandbox from /usr/local/share/system-minion/seed as the thread entry
/// does on first boot, then runs every `sandbox.verify.d` script as the thread
/// user, in its repository, with the snapshot's `sandbox.env`.
pub const TARGET_CHECK: &str = r#"set -u
for seed in /usr/local/share/system-minion/seed/.[!.]* /usr/local/share/system-minion/seed/*; do
  [ -e "$seed" ] || continue
  target=/sandbox/${seed##*/}
  [ -e "$target" ] && continue
  cp -R --preserve=mode,timestamps "$seed" "$target.seeding" && mv "$target.seeding" "$target" || exit 1
done
set -a; [ ! -f /etc/system/sandbox.env ] || . /etc/system/sandbox.env; set +a
echo "==> on $(uname -r) as $(id -un)"
status=0
for script in /etc/system/sandbox.verify.d/*; do
  [ -e "$script" ] || continue
  name=$(basename "$script")
  echo "==> check on the target runtime: $name"
  (cd "/sandbox/repos/$name" && "$script") 2>&1 || { echo "check $name failed"; status=1; }
done
exit $status
"#;

/// One GitHub repository a lockfile pins at a commit.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct GitDependency {
    /// `<owner>/<name>`, without `.git`.
    pub repository: String,
    pub commit: String,
}

/// The [`GIT_DEPENDENCIES`] lines as distinct repositories and commits;
/// anything that is not a plain GitHub `owner/name` and full commit is skipped.
pub fn parse_git_dependencies(stdout: &[u8]) -> Vec<GitDependency> {
    let name = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    };
    let mut found: Vec<GitDependency> = String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| {
            let url = line.trim().strip_prefix("git+")?;
            let path = url
                .strip_prefix("https://github.com/")
                .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
            let (_, commit) = url.rsplit_once('#')?;
            let path = path.split(['?', '#']).next()?;
            let (owner, repository) = path.split_once('/')?;
            let repository = repository.strip_suffix(".git").unwrap_or(repository);
            (name(owner)
                && name(repository)
                && commit.len() == 40
                && commit.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| GitDependency {
                repository: format!("{owner}/{repository}"),
                commit: commit.to_ascii_lowercase(),
            })
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The source a clone reported: its commit and recipe.
#[derive(Debug)]
pub struct Cloned {
    pub commit: String,
    pub recipe: Option<Vec<u8>>,
}

pub fn parse_clone(code: i32, stdout: &[u8], stderr: &[u8]) -> Result<Cloned> {
    ensure!(
        code == 0,
        "cloning failed (exit {code}): {}",
        String::from_utf8_lossy(stderr)
            .chars()
            .take(2000)
            .collect::<String>()
    );
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines();
    let commit = lines.next().unwrap_or_default().trim().to_owned();
    ensure!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "the clone reported no commit"
    );
    let recipe = match lines.next().map(str::trim) {
        Some("NONE") | None => None,
        Some(encoded) => {
            use base64::Engine;
            Some(base64::engine::general_purpose::STANDARD.decode(encoded)?)
        }
    };
    Ok(Cloned { commit, recipe })
}

/// The `<dir> <base64>` lines of [`ENVIRONMENTS`].
pub fn parse_environments(stdout: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    use base64::Engine;
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (dir, encoded) = line.split_once(' ').unwrap_or((line, ""));
            Ok((
                dir.to_owned(),
                base64::engine::general_purpose::STANDARD.decode(encoded.trim())?,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_come_from_bundles_without_a_network_or_credential() {
        for script in [CLONE, MIRROR] {
            let fetches: Vec<&str> = script.lines().filter(|l| l.contains(" fetch ")).collect();
            assert_eq!(fetches.len(), 1, "{script}");
            // From the bundle file, the exact commit, no tags.
            assert!(
                fetches[0].contains("\"$bundle\" \"+refs/commit/$commit:refs/commit/$commit\"")
            );
            assert!(fetches[0].contains("--no-tags"));
            for remote in [
                "https://",
                "credential.helper",
                "TOKEN",
                "extraHeader",
                " clone ",
            ] {
                assert!(!script.contains(remote), "{remote} in {script}");
            }
            // The commit is shallow before the fetch, so no history is needed.
            assert!(script.find("/shallow\"").unwrap() < script.find(" fetch ").unwrap());
            assert!(script.contains("rm -f"), "the bundle is removed");
        }
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A one-commit-deep bundle of `commit`, as Studio serves it.
    fn bundle(source: &std::path::Path, commit: &str, path: &std::path::Path) {
        let bare = path.with_extension("git");
        git(
            source,
            &["init", "--quiet", "--bare", bare.to_str().unwrap()],
        );
        let url = format!("file://{}", source.display());
        let refspec = format!("+{commit}:refs/commit/{commit}");
        git(&bare, &["fetch", "--quiet", "--depth=1", &url, &refspec]);
        let reference = format!("refs/commit/{commit}");
        git(
            &bare,
            &[
                "bundle",
                "create",
                "--quiet",
                path.to_str().unwrap(),
                &reference,
            ],
        );
    }

    #[test]
    fn clone_checks_out_a_bundle_commit_with_its_id() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        std::fs::create_dir(&source).unwrap();
        git(&source, &["init", "--quiet"]);
        let mut commits = Vec::new();
        for n in 1..=2 {
            std::fs::write(source.join("file"), n.to_string()).unwrap();
            git(&source, &["add", "file"]);
            git(&source, &["commit", "--quiet", "-m", "c"]);
            commits.push(git(&source, &["rev-parse", "HEAD"]));
        }
        let root = fixture.path().join("repos");
        for (commit, wanted) in [(&commits[0], commits[0].as_str()), (&commits[1], "-")] {
            let path = fixture.path().join("source.bundle");
            bundle(&source, commit, &path);
            let output = std::process::Command::new("/bin/sh")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    CLONE,
                    "sh",
                    path.to_str().unwrap(),
                    "app",
                    wanted,
                    "-",
                ])
                .arg(&root)
                .output()
                .unwrap();
            let cloned = parse_clone(
                output.status.code().unwrap_or(-1),
                &output.stdout,
                &output.stderr,
            )
            .unwrap();
            assert_eq!(&cloned.commit, commit);
            assert!(cloned.recipe.is_none());
            assert!(!path.exists(), "the bundle is removed");
            assert_eq!(git(&root.join("app"), &["rev-parse", "HEAD"]), *commit);
        }
    }

    #[test]
    fn fingerprint_and_paths_match_the_cli_builder() {
        // Same values as packages/system/src/snapshot.rs: the CLI and the owner
        // must agree, or every owner build would look changed.
        let recipe = "ARG BASE\nFROM ${BASE}\nCOPY Cargo.toml Cargo.lock /tmp/deps/\nCOPY --from=x /a /b\nCOPY src ./src\n";
        assert_eq!(
            context_paths(recipe).unwrap(),
            ["Cargo.lock", "Cargo.toml", "src"]
        );
        assert_eq!(context_paths("COPY . /app\n"), None);
        assert_ne!(fingerprint("a", b"r", "s"), fingerprint("ar", b"", "s"));
        assert!(fingerprint("a", b"r", "s").starts_with("sha256:"));
    }

    #[test]
    fn clone_output_is_parsed_strictly() {
        let commit = "a".repeat(40);
        let parsed = parse_clone(0, format!("{commit}\nQVJHIEJBU0UK\n").as_bytes(), b"").unwrap();
        assert_eq!(parsed.commit, commit);
        assert_eq!(parsed.recipe.as_deref(), Some(&b"ARG BASE\n"[..]));
        assert!(
            parse_clone(0, format!("{commit}\nNONE\n").as_bytes(), b"")
                .unwrap()
                .recipe
                .is_none()
        );
        assert!(parse_clone(0, b"main\nNONE\n", b"").is_err());
        assert!(parse_clone(128, b"", b"fatal").is_err());
        assert!(safe("org/repo") && !safe("a;b") && !safe("$(x)") && !safe(""));
        assert_eq!(directory("org/hello-node"), "hello-node");
        assert_eq!(
            parse_environments(b"notes Q0FSR09fSE9NRT0veAo=\n").unwrap(),
            [("notes".to_owned(), b"CARGO_HOME=/x\n".to_vec())]
        );
    }

    #[test]
    fn git_dependencies_are_github_repositories_at_pinned_commits() {
        let commit = "e80e0f11666539fc51ce999662c6070df11f51ed";
        let lines = format!(
            "git+https://github.com/gethamster/adam.git?rev={commit}#{commit}\n\
             git+https://github.com/gethamster/adam?branch=main#{commit}\n\
             git+ssh://git@github.com/o/web.git#{}\n\
             git+https://github.com/o/$(x)#{commit}\n\
             git+https://github.com/o/short#abc\n",
            "A".repeat(40)
        );
        assert_eq!(
            parse_git_dependencies(lines.as_bytes()),
            [
                GitDependency {
                    repository: "gethamster/adam".into(),
                    commit: commit.into()
                },
                GitDependency {
                    repository: "o/web".into(),
                    commit: "a".repeat(40)
                },
            ]
        );
        assert!(!system_sandbox_recipe::binds_context(
            "RUN --mount=type=bind,from=gitdeps,target=/gitdeps make"
        ));
        assert!(!system_sandbox_recipe::binds_context(
            "RUN --mount=type=secret,id=github_token make"
        ));
        assert!(system_sandbox_recipe::binds_context(
            "RUN --mount=target=/s make"
        ));
    }

    #[test]
    fn stage_environments_merge_and_conflicts_name_both_repositories() {
        let stages = [
            (
                "notes".to_owned(),
                b"CARGO_HOME=/sandbox/.cargo\n# c\n".to_vec(),
            ),
            (
                "web".to_owned(),
                b"CARGO_HOME=/sandbox/.cargo\nNPM_CONFIG_CACHE=/sandbox/.npm\n".to_vec(),
            ),
        ];
        assert_eq!(
            merge_env(&stages).unwrap(),
            "CARGO_HOME=/sandbox/.cargo\nNPM_CONFIG_CACHE=/sandbox/.npm\n"
        );
        let conflict = [
            stages[0].clone(),
            ("web".to_owned(), b"CARGO_HOME=/opt/cargo\n".to_vec()),
        ];
        let error = merge_env(&conflict).unwrap_err().to_string();
        assert!(
            error.contains("CARGO_HOME") && error.contains("notes") && error.contains("web"),
            "{error}"
        );
        assert_eq!(merge_env(&[]).unwrap(), "");
    }
}
