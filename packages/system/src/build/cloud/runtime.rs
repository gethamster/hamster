use super::{CONTEXT, NAMESPACE, Profile, REGISTRY, Request, registry, render};
use anyhow::{Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};
fn kube(args: &[&str], input: Option<&str>) -> Result<String> {
    let mut command = vec!["--context", CONTEXT, "--namespace", NAMESPACE];
    command.extend_from_slice(args);
    crate::cluster::command("kubectl", &command, input)
}
pub(super) trait Backend {
    fn command(&self, program: &str, args: &[&str]) -> Result<String> {
        crate::cluster::command(program, args, None)
    }
    fn archive(&self, repo: &Path, revision: &str, out: &Path) -> Result<(String, u64)> {
        super::super::source::archive(repo, revision, out)
    }
    fn archive_file(&self, repo: &Path, revision: &str, out: &Path) -> Result<()> {
        super::super::source::command(
            "git",
            &[
                "-C".into(),
                repo.to_string_lossy().into_owned(),
                "archive".into(),
                format!("--output={}", out.display()),
                revision.into(),
            ],
            None,
            false,
        )?;
        Ok(())
    }
    fn inspect(&self, reference: &str) -> Result<Value> {
        registry::inspect(reference)
    }
    fn existing(&self, reference: &str) -> Result<Option<String>> {
        super::tag::existing(reference)
    }
    fn kube(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        kube(args, input)
    }
    fn upload(&self, pod: &str, archive: &Path) -> Result<()> {
        let args = [
            "--context",
            CONTEXT,
            "-n",
            NAMESPACE,
            "exec",
            "-i",
            pod,
            "-c",
            "builder",
            "--",
            "sh",
            "-c",
            "cat > /source/source.tar && touch /source/ready",
        ]
        .map(str::to_owned);
        crate::bootstrap::runtime::process_stdin(
            "kubectl",
            &args,
            Duration::from_secs(300),
            Stdio::from(File::open(archive)?),
            1024 * 1024,
        )?;
        Ok(())
    }
}
struct Native;
impl Backend for Native {}
fn read_kube(backend: &impl Backend, args: &[&str]) -> Result<Value> {
    serde_json::from_str(&backend.kube(args, None)?)
        .map_err(|_| anyhow!("invalid cloud publisher status"))
}
fn save(path: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| {
            anyhow!("cloud evidence already exists or cannot be created; reconcile before retrying")
        })?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}
fn companion(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    value.into()
}
fn validate_source(request: &Request, profile: &Profile, backend: &impl Backend) -> Result<()> {
    if profile.name == "adam" {
        return Ok(());
    }
    let repo = request
        .repo
        .to_str()
        .ok_or_else(|| anyhow!("invalid source repository path"))?;
    let remote = backend.command("git", &["-C", repo, "remote", "get-url", "origin"])?;
    let ssh = format!(
        "git@github.com:{}.git",
        profile.source.split("github.com/").nth(1).unwrap()
    );
    ensure!(
        [
            profile.source.to_owned(),
            format!("{}.git", profile.source),
            ssh
        ]
        .contains(&remote),
        "source repository origin does not match approved profile"
    );
    backend.command(
        "git",
        &[
            "-C",
            repo,
            "merge-base",
            "--is-ancestor",
            profile.revision(request),
            "origin/main",
        ],
    )?;
    Ok(())
}
fn reject_generated(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        ensure!(
            entry.file_name() != "node_modules",
            "source archive contains generated local input"
        );
        if entry.file_type()?.is_dir() {
            reject_generated(&entry.path())?;
        }
    }
    Ok(())
}
pub(super) fn run(request: &Request, profile: &Profile) -> Result<Value> {
    run_with(request, profile, &Native)
}
pub(super) fn run_with(
    request: &Request,
    profile: &Profile,
    backend: &impl Backend,
) -> Result<Value> {
    let revision = profile.revision(request);
    if request.mode == "reuse" {
        let input = request
            .reuse_receipt
            .as_ref()
            .ok_or_else(|| anyhow!("reuse_receipt required"))?;
        let receipt = registry::verify_receipt(
            profile,
            &super::super::read_json(input)?,
            revision,
            |reference| backend.inspect(reference),
        )?;
        save(&request.receipt, &receipt)?;
        return Ok(receipt);
    }
    ensure!(
        request.reuse_receipt.is_none(),
        "reuse_receipt is only valid in reuse mode"
    );
    validate_source(request, profile, backend)?;
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("src");
    fs::create_dir(&source)?;
    let (_, epoch) = backend.archive(&request.repo, revision, &source)?;
    reject_generated(&source)?;
    if request.mode == "render" {
        let job = render::job(
            profile,
            revision,
            epoch,
            request.cache_only,
            "adam-image-build-preview",
        );
        if profile.name != "adam" {
            return Ok(job);
        }
        let mut items = render::resources();
        items.push(job);
        return Ok(json!({"apiVersion":"v1","kind":"List","items":items}));
    }
    ensure!(
        !request.receipt.exists(),
        "receipt already exists; reconcile it before publishing"
    );
    if profile.name != "adam"
        && !request.cache_only
        && let Some(digest) = backend.existing(&format!("{REGISTRY}/{}", profile.images[0].1))?
    {
        let receipt = json!({"profile":profile.name,"sourceRevision":revision,"cacheOnly":false,"images":{profile.images[0].0:digest},"existingTagReconciled":true});
        let receipt = registry::verify_receipt(profile, &receipt, revision, |reference| {
            backend.inspect(reference)
        })?;
        save(&request.receipt, &receipt)?;
        return Ok(receipt);
    }
    let archive = temp.path().join("source.tar");
    backend.archive_file(&request.repo, revision, &archive)?;
    publish_with(request, profile, epoch, &archive, backend)
}
pub(super) fn publish_with(
    request: &Request,
    profile: &Profile,
    epoch: u64,
    archive: &Path,
    backend: &impl Backend,
) -> Result<Value> {
    let owner = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("adam-image-build-{}", &owner[..12]);
    let start = Instant::now();
    save(
        &companion(&request.receipt, ".submission.json"),
        &json!({"job":name,"sourceRevision":profile.revision(request),"sourceDateEpoch":epoch,"cacheOnly":request.cache_only,"context":CONTEXT,"namespace":NAMESPACE}),
    )?;
    backend.kube(
        &[
            "create",
            "configmap",
            "adam-image-builder-lock",
            &format!("--from-literal=owner={owner}"),
        ],
        None,
    )?;
    // A failed create can still have reached the API: cleanup/reconciliation uses this unique job name.
    let result = (|| {
        backend.kube(
            &["create", "-f", "-"],
            Some(
                &render::job(
                    profile,
                    profile.revision(request),
                    epoch,
                    request.cache_only,
                    &name,
                )
                .to_string(),
            ),
        )?;
        let pod = wait_ready(&name, start, backend)?;
        let admitted = start.elapsed().as_secs_f64();
        backend.upload(&pod, archive)?;
        let log_interrupted = backend
            .kube(&["logs", "-f", &pod, "-c", "builder"], None)
            .is_err();
        let mut receipt = wait_complete(&pod, start, backend)?;
        ensure!(
            receipt["sourceRevision"] == profile.revision(request)
                && receipt["cacheOnly"] == request.cache_only,
            "builder receipt does not match submitted source or mode"
        );
        receipt["job"] = json!(name);
        receipt["admissionSeconds"] = json!(admitted);
        receipt["wallSeconds"] = json!(start.elapsed().as_secs_f64());
        receipt["logStreamInterrupted"] = json!(log_interrupted);
        if !request.cache_only {
            receipt = registry::verify_receipt(
                profile,
                &receipt,
                profile.revision(request),
                |reference| backend.inspect(reference),
            )?;
        }
        save(&request.receipt, &receipt)?;
        Ok(receipt)
    })();
    // Diagnostics must persist before deletion. If that fails, retain job and lock.
    diagnostics(&name, &request.receipt, backend)?;
    let stopped = stop(&name, backend);
    if stopped {
        let current = read_kube(
            backend,
            &["get", "configmap", "adam-image-builder-lock", "-o", "json"],
        )?;
        if current["data"]["owner"] == owner {
            backend.kube(&["delete", "configmap", "adam-image-builder-lock"], None)?;
        }
    } else {
        return Err(anyhow!(
            "builder stop uncertain; publisher lock retained; reconcile the recorded Job before reuse"
        ));
    }
    result
}
fn wait_ready(name: &str, start: Instant, backend: &impl Backend) -> Result<String> {
    while start.elapsed() < Duration::from_secs(900) {
        let state = read_kube(
            backend,
            &[
                "get",
                "pods",
                "-l",
                &format!("job-name={name}"),
                "-o",
                "json",
            ],
        )?;
        if let Some(items) = state["items"].as_array() {
            ensure!(items.len() <= 1, "publisher job has ambiguous pods");
            if let Some(pod) = items.first() {
                let ready = pod["status"]["containerStatuses"]
                    .as_array()
                    .is_some_and(|statuses| {
                        statuses
                            .iter()
                            .any(|s| s["name"] == "builder" && s["state"].get("running").is_some())
                    });
                if ready {
                    return pod["metadata"]["name"]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| anyhow!("publisher pod has no identity"));
                }
            }
        }
        thread::sleep(Duration::from_secs(5));
    }
    Err(anyhow!("builder container admission timed out"))
}
fn wait_complete(pod: &str, start: Instant, backend: &impl Backend) -> Result<Value> {
    while start.elapsed() < Duration::from_secs(3900) {
        let state = read_kube(backend, &["get", "pod", pod, "-o", "json"])?;
        if let Some(status) = state["status"]["containerStatuses"]
            .as_array()
            .and_then(|items| items.iter().find(|s| s["name"] == "builder"))
            && let Some(ended) = status["state"].get("terminated")
        {
            ensure!(
                ended["exitCode"] == 0,
                "image builder failed; inspect recorded diagnostics before retrying"
            );
            return serde_json::from_str(
                ended["message"]
                    .as_str()
                    .ok_or_else(|| anyhow!("builder receipt missing"))?,
            )
            .map_err(|_| anyhow!("invalid builder receipt"));
        }
        thread::sleep(Duration::from_secs(5));
    }
    Err(anyhow!("builder completion uncertain"))
}
fn diagnostics(name: &str, path: &Path, backend: &impl Backend) -> Result<()> {
    let job = read_kube(backend, &["get", "job", name, "-o", "json"])
        .unwrap_or(json!({"unavailable":true}));
    let pods = read_kube(
        backend,
        &[
            "get",
            "pods",
            "-l",
            &format!("job-name={name}"),
            "-o",
            "json",
        ],
    )
    .unwrap_or(json!({"items":[]}));
    let mut logs = serde_json::Map::new();
    if let Some(items) = pods["items"].as_array() {
        for pod in items {
            if let Some(name) = pod["metadata"]["name"].as_str() {
                for container in ["builder", "docker"] {
                    let output = backend.kube(
                        &[
                            "logs",
                            name,
                            "-c",
                            container,
                            "--tail=1000",
                            "--limit-bytes=262144",
                        ],
                        None,
                    );
                    logs.insert(
                        format!("{name}/{container}"),
                        match output {
                            Ok(text) => json!({"log":text}),
                            Err(_) => json!({"unavailable":true}),
                        },
                    );
                }
            }
        }
    }
    save(
        &companion(path, ".diagnostics.json"),
        &json!({"job":name,"logLimitBytes":262144,"jobStatus":job,"podStatus":pods,"containers":logs}),
    )
}
fn stop(name: &str, backend: &impl Backend) -> bool {
    let deleted = backend
        .kube(
            &[
                "delete",
                "job",
                name,
                "--ignore-not-found=true",
                "--wait=true",
                "--timeout=120s",
            ],
            None,
        )
        .is_ok();
    let _ = backend.kube(
        &[
            "wait",
            "--for=delete",
            "pod",
            "-l",
            &format!("job-name={name}"),
            "--timeout=120s",
        ],
        None,
    );
    let pods = read_kube(
        backend,
        &[
            "get",
            "pods",
            "-l",
            &format!("job-name={name}"),
            "-o",
            "json",
        ],
    );
    let missing = backend.kube(
        &["get", "job", name, "--ignore-not-found=true", "-o", "json"],
        None,
    );
    deleted
        && pods
            .ok()
            .and_then(|v| v["items"].as_array().map(Vec::is_empty))
            == Some(true)
        && missing.ok().is_some_and(|v| v.trim().is_empty())
}
