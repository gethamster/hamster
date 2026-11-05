//! The owner's project snapshot builder.
//!
//! The owner claims one queued build at a time from Studio and runs it in a
//! short-lived `sb-<project>` sandbox placed from the pinned `snapshot-builder`
//! template on the Docker runtime. The sandbox clones the project's default
//! branch with the project's own source provider, builds
//! `.system/sandbox.Dockerfile` with the guest's Docker daemon on the runtime's
//! current thread-minion image, runs the recipe's optional offline check
//! (`/etc/system/sandbox.verify`, network off), and saves the snapshot and its
//! base to an image archive. The owner downloads the archive and hands it to
//! sandbox access, which verifies it, chooses the repository and pushes it with
//! its own credential; the owner then records the pushed image in Studio. No
//! registry credential is ever in the sandbox or the owner.
//!
//! A build whose recipe and copied files are unchanged on the same base (the
//! fingerprint) records the current snapshot again for the new commit, without
//! an image build.
use super::placement::{Authority, Create, Placement, SYSTEM_PLACEMENT_ACTOR};
use crate::openshell::runtime::Runtime;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc, time::Duration};
use system_sandbox_placement_policy::SandboxPolicy;
use uuid::Uuid;

/// The placement template of a build sandbox (sandbox access pins its policy).
pub const BUILDER_TEMPLATE: &str = "snapshot-builder";
const RECIPE: &str = ".system/sandbox.Dockerfile";
/// How often the owner asks Studio for a queued build.
const POLL: Duration = Duration::from_secs(20);
/// The longest image build (and offline check) the owner waits for. Studio's
/// lease (60 minutes) is longer, so a live build is never claimed twice.
const BUILD_TIMEOUT: Duration = Duration::from_secs(45 * 60);
/// The largest image archive the owner downloads; access refuses more.
const MAX_ARCHIVE: u64 = 24 * 1024 * 1024 * 1024;
/// How often a failed build sandbox placement is retried.
const PLACEMENT_RETRIES: u32 = 4;
/// The build log tail recorded with a failed build.
const LOG_TAIL: u64 = 16 * 1024;

/// What the owner needs to build its tenant's snapshots.
pub struct Builder {
    pub placement: Arc<dyn Placement>,
    pub identity: system_identity::ServiceClient,
    pub system_url: String,
    pub sandbox_access: String,
    pub sandbox_access_ca: Option<PathBuf>,
    pub policy: SandboxPolicy,
    pub docker_host: Option<String>,
    pub scratch: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Targets {
    runtimes: Vec<Target>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    runtime: Runtime,
    thread_image: String,
    #[serde(default)]
    snapshot_prefix: Option<String>,
    #[serde(default)]
    builder: bool,
}

/// One claimed build.
#[derive(Debug)]
struct Job {
    project: Uuid,
    organization: String,
    runtime: Runtime,
    trigger: Option<String>,
    current: Option<Value>,
    repository: Option<Value>,
    provider: Option<String>,
}

/// The source the build sandbox cloned.
struct Clone {
    commit: String,
    recipe: Option<Vec<u8>>,
}

fn journal(event: Value) {
    println!("{}", json!({"snapshot": event}));
}

fn runtime_name(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::Standard => "standard",
        Runtime::Docker => "docker",
    }
}

/// `sb-<first 12 hex of the project>-<3 random alphanumerics>`, within the
/// provider's 19 characters. Access pins a name to its first creation, so each
/// build sandbox gets a new name.
fn sandbox_name(project: Uuid) -> String {
    let random = Uuid::new_v4().simple().to_string();
    format!(
        "sb-{}-{}",
        &project.simple().to_string()[..12],
        &random[..3]
    )
}

/// The build sandbox an earlier (interrupted) owner left for a project.
#[derive(serde::Serialize, Deserialize)]
struct Placed {
    name: String,
    id: String,
}

/// The build-context paths the recipe reads, as `system snapshot build`
/// computes them (`packages/system/src/snapshot.rs`, `context_paths`); `None`
/// means the whole repository.
pub fn context_paths(recipe: &str) -> Option<Vec<String>> {
    let joined = recipe.replace("\\\n", " ");
    let mut paths = Vec::new();
    for line in joined.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((instruction, args)) = words.split_first() else {
            continue;
        };
        if line.contains("--mount") && line.contains("type=bind") {
            return None;
        }
        if !matches!(instruction.to_ascii_uppercase().as_str(), "COPY" | "ADD") {
            continue;
        }
        if args.iter().any(|arg| arg.starts_with("--from")) {
            continue;
        }
        let args: Vec<&str> = args
            .iter()
            .copied()
            .filter(|a| !a.starts_with("--"))
            .collect();
        let args: Vec<String> = match args.first() {
            Some(first) if first.starts_with('[') => serde_json::from_str(&args.join(" ")).ok()?,
            _ => args.iter().map(|a| a.to_string()).collect(),
        };
        let Some((_, sources)) = args.split_last() else {
            continue;
        };
        for source in sources {
            if source.starts_with("<<") || source.contains("://") {
                continue;
            }
            let path = source.trim_start_matches("./").trim_end_matches('/');
            if path.is_empty()
                || path == "."
                || path.starts_with('/')
                || path.split('/').any(|part| part == "..")
                || path.contains(['*', '?', '['])
            {
                return None;
            }
            paths.push(path.to_owned());
        }
    }
    paths.sort_unstable();
    paths.dedup();
    Some(paths)
}

/// The snapshot fingerprint: base image, recipe and the git objects of the
/// files it copies, each length-prefixed (as `system snapshot build`).
pub fn fingerprint(base: &str, recipe: &[u8], source: &str) -> String {
    let mut hasher = Sha256::new();
    for part in [base.as_bytes(), recipe, source.as_bytes()] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    format!("sha256:{:x}", hasher.finalize())
}

/// A path the sandbox scripts may name: no shell metacharacters.
fn safe(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@+=".contains(&b))
}

/// Clones the default branch and prints the commit, then the recipe (base64)
/// or `NONE`. Arguments: provider kind, repository, branch, remote.
const CLONE: &str = r#"set -eu
kind=$1 name=$2 branch=$3 remote=$4
rm -rf /sandbox/build && mkdir -p /sandbox/build/out
cd /sandbox/build
if [ "$kind" = github ]; then
  git -c credential.helper='!f() { test "$1" = get || exit 0; echo username=x-access-token; echo "password=$GITHUB_INSTALLATION_TOKEN"; }; f' \
    clone --quiet --depth 1 --branch "$branch" "https://github.com/$name.git" repo >&2
else
  git -c http.followRedirects=false -c "http.$remote.extraHeader=Authorization: Bearer $OUR_GIT_TOKEN" \
    clone --quiet --depth 1 --branch "$branch" "$remote" repo >&2
fi
git -C repo rev-parse HEAD
if git -C repo cat-file -e "HEAD:.system/sandbox.Dockerfile" 2>/dev/null; then
  git -C repo cat-file -p "HEAD:.system/sandbox.Dockerfile" | base64 | tr -d '\n'; echo
else
  echo NONE
fi
"#;

/// Prints `path=<git object>` for each argument (the empty path is the tree).
const OBJECTS: &str = r#"set -eu
for path in "$@"; do
  if [ -z "$path" ]; then rev=HEAD^{tree}; else rev="HEAD:$path"; fi
  printf '%s=%s\n' "$path" "$(git -C /sandbox/build/repo rev-parse --verify --quiet "$rev" || true)"
done
"#;

/// Builds the recipe on BASE, runs the offline check and saves the snapshot
/// with its base to out/image.tar. Exit 10: the build failed; 11: the offline
/// check failed. Its output is the build log. Arguments: base image, repository
/// directory name.
const BUILD: &str = r#"set -u
base=$1 name=$2
cd /sandbox/build
log=out/build.log
exec >"$log" 2>&1
export DOCKER_BUILDKIT=1
docker image inspect "$base" >/dev/null 2>&1 || docker pull --quiet "$base" || exit 10
docker tag "$base" system-snapshot-base:build || exit 10
platform=$(docker image inspect --format '{{.Os}}/{{.Architecture}}{{with .Variant}}/{{.}}{{end}}' "$base") || exit 10
echo "==> docker build ($platform)"
git -C repo archive --format=tar HEAD \
  | docker build --progress=plain --platform "$platform" --build-arg BASE=system-snapshot-base:build \
      -f .system/sandbox.Dockerfile -t system-snapshot:build - || exit 10
if docker run --rm --network none --entrypoint /bin/sh system-snapshot:build -c 'test -x /etc/system/sandbox.verify'; then
  echo "==> offline check: /etc/system/sandbox.verify (network none)"
  check=$(docker create --network none --workdir "/sandbox/repos/$name" --entrypoint /bin/sh system-snapshot:build \
    -c 'set -a; [ ! -f /etc/system/sandbox.env ] || . /etc/system/sandbox.env; set +a; exec /etc/system/sandbox.verify') || exit 11
  git -C repo archive --format=tar --prefix="$name/" HEAD | docker cp - "$check:/sandbox/repos/" || { docker rm -f "$check"; exit 11; }
  docker start --attach "$check"; status=$?
  docker rm -f "$check" >/dev/null
  [ "$status" -eq 0 ] || { echo "offline check failed ($status)"; exit 11; }
else
  echo "==> no /etc/system/sandbox.verify; offline check skipped"
fi
docker save -o out/image.tar system-snapshot:build system-snapshot-base:build || exit 10
docker image rm system-snapshot:build >/dev/null
docker builder prune --force --keep-storage 10GB >/dev/null 2>&1 || true
echo "==> saved"
"#;

impl Builder {
    fn access_http(&self) -> Result<reqwest::Client> {
        let mut client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10));
        if let Some(ca) = &self.sandbox_access_ca {
            client =
                client.add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(ca)?)?);
        }
        Ok(client.build()?)
    }

    async fn targets(&self) -> Result<Targets> {
        Ok(self
            .access_http()?
            .get(format!(
                "{}/v1/owner/snapshot-targets",
                self.sandbox_access.trim_end_matches('/')
            ))
            .timeout(Duration::from_secs(30))
            .bearer_auth(self.identity.bearer().await?)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn studio(&self, path: &str, body: Value) -> Result<Value> {
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()?
            .post(format!("{}{path}", self.system_url.trim_end_matches('/')))
            .bearer_auth(self.identity.bearer().await?)
            .json(&body)
            .send()
            .await?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        ensure!(
            status.is_success(),
            "Studio {path} returned {status}: {}",
            text.chars().take(300).collect::<String>()
        );
        Ok(serde_json::from_str(&text)?)
    }

    /// Claims and runs builds until the process stops.
    pub async fn run(self) {
        loop {
            match self.next().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    journal(json!({"event": "unavailable", "error": format!("{error:#}")}))
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Claims one build and runs it. `false` when nothing is queued.
    async fn next(&self) -> Result<bool> {
        let targets = self.targets().await?;
        // A build runs on a runtime whose sandboxes can run Docker builds: one
        // that sandbox access configures with the `snapshot-builder` placement.
        let builder = targets
            .runtimes
            .iter()
            .find(|target| target.builder)
            .map(|target| target.runtime);
        let runtimes: Vec<Value> = targets
            .runtimes
            .iter()
            .filter(|target| target.snapshot_prefix.is_some())
            .map(|target| {
                json!({"runtime": runtime_name(target.runtime), "baseImage": target.thread_image})
            })
            .collect();
        if runtimes.is_empty() {
            return Ok(false);
        }
        let claimed = self
            .studio(
                "/internal/project-snapshots/claim",
                json!({"runtimes": runtimes}),
            )
            .await?;
        let claim = &claimed["claim"];
        if claim.is_null() {
            return Ok(false);
        }
        let snapshot = &claim["snapshot"];
        let job = Job {
            project: snapshot["projectId"]
                .as_str()
                .context("claim project")?
                .parse()?,
            organization: claim["organizationId"]
                .as_str()
                .context("claim organization")?
                .to_owned(),
            runtime: serde_json::from_value(snapshot["runtime"].clone())?,
            trigger: snapshot["build"]["trigger"].as_str().map(str::to_owned),
            current: snapshot["current"]
                .as_object()
                .map(|_| snapshot["current"].clone()),
            repository: claim["repository"]
                .as_object()
                .map(|_| claim["repository"].clone()),
            provider: claim["provider"].as_str().map(str::to_owned),
        };
        let target = targets
            .runtimes
            .iter()
            .find(|target| target.runtime == job.runtime)
            .context("claimed runtime has no target")?
            .clone();
        journal(
            json!({"event": "claimed", "project": job.project, "runtime": runtime_name(job.runtime), "trigger": job.trigger}),
        );
        let outcome = match builder {
            Some(builder) => self.build(&job, &target, builder).await,
            None => Ok(
                json!({"status": "failed", "fingerprint": "unavailable", "sourceCommit": "0".repeat(40),
                "logTail": "No sandbox runtime on this installation can run Docker builds (sandbox access has no snapshot-builder placement)."}),
            ),
        };
        let record = match outcome {
            Ok(record) => record,
            Err(error) => {
                json!({"status": "failed", "fingerprint": "unknown", "sourceCommit": "0".repeat(40),
                       "logTail": format!("The snapshot build could not run: {error:#}")})
            }
        };
        let mut record = record;
        record["projectId"] = json!(job.project);
        record["runtime"] = json!(runtime_name(job.runtime));
        if let Some(trigger) = &job.trigger {
            record["trigger"] = json!(trigger);
        }
        journal(
            json!({"event": "recorded", "project": job.project, "status": record["status"], "image": record["image"]}),
        );
        self.studio("/internal/project-snapshots/record", record.clone())
            .await?;
        // Another runtime with the same thread image and snapshot repository gets
        // the same snapshot instead of a second build.
        if record["status"] == "ready" {
            for other in targets.runtimes.iter().filter(|other| {
                other.runtime != job.runtime
                    && other.thread_image == target.thread_image
                    && other.snapshot_prefix.is_some()
                    && other.snapshot_prefix == target.snapshot_prefix
            }) {
                let mut shared = record.clone();
                shared["runtime"] = json!(runtime_name(other.runtime));
                self.studio("/internal/project-snapshots/record", shared)
                    .await?;
                journal(
                    json!({"event": "recorded", "project": job.project, "runtime": runtime_name(other.runtime), "shared": true}),
                );
            }
        }
        Ok(true)
    }

    /// Runs `job` in a build sandbox and returns the record to send to Studio.
    async fn build(&self, job: &Job, target: &Target, builder: Runtime) -> Result<Value> {
        let (Some(repository), Some(provider)) = (&job.repository, &job.provider) else {
            return Ok(json!({"status": "none",
                "logTail": "The project has no repository, so there is no snapshot to build."}));
        };
        let authority = Authority {
            runtime: builder,
            actor: SYSTEM_PLACEMENT_ACTOR.into(),
            organization: job.organization.clone(),
            conversation: job.project.to_string(),
        };
        // A build sandbox an interrupted owner left for this project is deleted first.
        tokio::fs::create_dir_all(&self.scratch).await?;
        let placed = self
            .scratch
            .join(format!("{}.sandbox.json", job.project.simple()));
        if let Ok(bytes) = tokio::fs::read(&placed).await
            && let Ok(stale) = serde_json::from_slice::<Placed>(&bytes)
        {
            self.placement
                .delete(&authority, &stale.name, &stale.id)
                .await?;
            journal(
                json!({"event": "stale_deleted", "project": job.project, "sandbox": stale.name}),
            );
        }
        let providers = [provider.clone()];
        // Placement can fail briefly (a gateway or access restart); retry, with a
        // new name, before recording the build as failed.
        let mut attempt = 0;
        let (name, sandbox) = loop {
            let name = sandbox_name(job.project);
            let create = Create {
                request_id: None,
                name: &name,
                template: BUILDER_TEMPLATE,
                policy: &self.policy,
                providers: &providers,
                command: &["/bin/sleep", "infinity"],
            };
            match self.placement.create(&authority, &create).await {
                Ok(sandbox) => break (name, sandbox),
                Err(error) if attempt < PLACEMENT_RETRIES => {
                    attempt += 1;
                    journal(
                        json!({"event": "placement_retry", "project": job.project, "error": format!("{error:#}")}),
                    );
                    tokio::time::sleep(Duration::from_secs(15)).await;
                }
                Err(error) => return Err(error),
            }
        };
        tokio::fs::write(
            &placed,
            serde_json::to_vec(&Placed {
                name: name.clone(),
                id: sandbox.id.clone(),
            })?,
        )
        .await?;
        journal(json!({"event": "placed", "project": job.project, "sandbox": name}));
        let result = self
            .in_sandbox(job, target, repository, &authority, &name, &sandbox.id)
            .await;
        match self.placement.delete(&authority, &name, &sandbox.id).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(&placed).await;
            }
            Err(error) => journal(
                json!({"event": "delete_failed", "sandbox": name, "error": format!("{error:#}")}),
            ),
        }
        result
    }

    async fn output(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        script: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<(i32, Vec<u8>, Vec<u8>)> {
        let mut command: Vec<String> =
            vec!["/bin/sh".into(), "-c".into(), script.into(), "sh".into()];
        command.extend(args.iter().map(|arg| arg.to_string()));
        if let Some(host) = &self.docker_host {
            command = [
                vec!["/usr/bin/env".into(), format!("DOCKER_HOST={host}")],
                command,
            ]
            .concat();
        }
        let mut stdout = Vec::new();
        let run = self
            .placement
            .run(
                authority,
                name,
                id,
                command,
                timeout,
                &mut stdout,
                1024 * 1024,
            )
            .await?;
        Ok((run.exit_code, stdout, run.stderr))
    }

    async fn in_sandbox(
        &self,
        job: &Job,
        target: &Target,
        repository: &Value,
        authority: &Authority,
        name: &str,
        id: &str,
    ) -> Result<Value> {
        let text = |key: &str| repository[key].as_str().unwrap_or_default().to_owned();
        let (full_name, branch, remote) = (text("fullName"), text("defaultBranch"), text("remote"));
        let kind = if repository["provider"] == "github" {
            "github"
        } else {
            "our_git"
        };
        ensure!(
            safe(&full_name) && safe(&branch) && (kind == "github" || safe(&remote)),
            "the project repository has an unsupported name"
        );
        let base = &target.thread_image;
        ensure!(safe(base), "the thread image reference is invalid");
        let (code, stdout, stderr) = self
            .output(
                authority,
                name,
                id,
                CLONE,
                &[kind, &full_name, &branch, &remote],
                Duration::from_secs(600),
            )
            .await?;
        let clone = parse_clone(code, &stdout, &stderr)?;
        let Some(recipe) = clone.recipe else {
            return Ok(json!({"status": "none", "sourceCommit": clone.commit}));
        };
        let paths = context_paths(&String::from_utf8_lossy(&recipe)).map(|mut paths| {
            paths.push(RECIPE.to_owned());
            paths
        });
        let whole = [String::new()];
        let paths = paths.as_deref().unwrap_or(&whole);
        ensure!(
            paths.iter().all(|path| path.is_empty() || safe(path)),
            "the recipe copies a path with unsupported characters"
        );
        let args: Vec<&str> = paths.iter().map(String::as_str).collect();
        let (code, stdout, stderr) = self
            .output(
                authority,
                name,
                id,
                OBJECTS,
                &args,
                Duration::from_secs(120),
            )
            .await?;
        ensure!(
            code == 0,
            "reading the source failed: {}",
            String::from_utf8_lossy(&stderr)
        );
        let fingerprint = fingerprint(base, &recipe, &String::from_utf8_lossy(&stdout));
        let current = job.current.as_ref();
        if let Some(current) = current
            && current["fingerprint"] == fingerprint.as_str()
            && current["baseImage"] == base.as_str()
            && current["image"].is_string()
        {
            journal(
                json!({"event": "unchanged", "project": job.project, "fingerprint": fingerprint}),
            );
            return Ok(
                json!({"status": "ready", "fingerprint": fingerprint, "sourceCommit": clone.commit,
                "image": current["image"], "baseImage": base,
                "logTail": "The recipe and the files it copies are unchanged on this base: no image build."}),
            );
        }
        let failed = |log: String| json!({"status": "failed", "fingerprint": fingerprint, "sourceCommit": clone.commit, "logTail": log});
        let repo_name = full_name.rsplit('/').next().unwrap_or("repo").to_owned();
        journal(json!({"event": "building", "project": job.project, "commit": clone.commit}));
        let (code, _, stderr) = self
            .output(
                authority,
                name,
                id,
                BUILD,
                &[base, &repo_name],
                BUILD_TIMEOUT,
            )
            .await?;
        if code != 0 {
            let (_, log, _) = self
                .output(
                    authority,
                    name,
                    id,
                    &format!("tail -c {LOG_TAIL} /sandbox/build/out/build.log"),
                    &[],
                    Duration::from_secs(60),
                )
                .await?;
            let what = match code {
                11 => "The offline check (/etc/system/sandbox.verify, network off) failed",
                10 => "The image build failed",
                _ => "The build sandbox failed",
            };
            return Ok(failed(format!(
                "{what} (exit {code}).\n{}{}",
                String::from_utf8_lossy(&log),
                String::from_utf8_lossy(&stderr)
            )));
        }
        let archive = self.download(authority, name, id, job.project).await?;
        let pushed = self.upload(&archive, job).await;
        let _ = tokio::fs::remove_file(&archive).await;
        let image = match pushed {
            Ok(image) => image,
            Err(error) => {
                return Ok(failed(format!(
                    "Sandbox access refused the snapshot: {error:#}"
                )));
            }
        };
        Ok(
            json!({"status": "ready", "fingerprint": fingerprint, "sourceCommit": clone.commit,
            "image": image, "baseImage": base, "logTail": "Built, checked offline and pushed."}),
        )
    }

    /// Copies the build sandbox's image archive to the owner's scratch directory.
    async fn download(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        project: Uuid,
    ) -> Result<PathBuf> {
        tokio::fs::create_dir_all(&self.scratch).await?;
        let path = self.scratch.join(format!("{}.tar", project.simple()));
        let mut file = std::fs::File::create(&path)?;
        let run = self
            .placement
            .run(
                authority,
                name,
                id,
                vec!["/bin/cat".into(), "/sandbox/build/out/image.tar".into()],
                Duration::from_secs(30 * 60),
                &mut file,
                MAX_ARCHIVE,
            )
            .await?;
        file.sync_all()?;
        ensure!(
            run.exit_code == 0,
            "reading the image archive failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        Ok(path)
    }

    /// Hands the archive to sandbox access, which verifies and pushes it.
    async fn upload(&self, archive: &std::path::Path, job: &Job) -> Result<String> {
        let file = tokio::fs::File::open(archive).await?;
        let size = file.metadata().await?.len();
        let response = self
            .access_http()?
            .post(format!(
                "{}/v1/owner/project-snapshots",
                self.sandbox_access.trim_end_matches('/')
            ))
            .query(&[
                ("runtime", runtime_name(job.runtime)),
                ("project", &job.project.to_string()),
            ])
            .bearer_auth(self.identity.bearer().await?)
            .header(reqwest::header::CONTENT_LENGTH, size)
            .header(reqwest::header::CONTENT_TYPE, "application/x-tar")
            .body(reqwest::Body::from(file))
            .send()
            .await?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!(
                "{status} {}",
                body["error"]
                    .as_str()
                    .or(body.as_str())
                    .unwrap_or("refused")
            );
        }
        body["image"]
            .as_str()
            .map(str::to_owned)
            .context("access returned no image")
    }
}

fn parse_clone(code: i32, stdout: &[u8], stderr: &[u8]) -> Result<Clone> {
    ensure!(
        code == 0,
        "cloning the default branch failed (exit {code}): {}",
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
    Ok(Clone { commit, recipe })
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
