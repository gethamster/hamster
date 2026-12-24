//! A single local executor survives session rotation. Only the heartbeat thread
//! knows how to reconnect. A job receives neither that token nor controller state.
use crate::key::MachineKey;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{StatusCode, blocking::Client};
use ring::signature::{ECDSA_P384_SHA384_ASN1, UnparsedPublicKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha384};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File},
    io::{Read, Write},
    os::unix::{
        fs::{DirBuilderExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const CHUNK: usize = 524_288;
const MAX: u64 = 2 * 1024 * 1024 * 1024;
const LOG: u64 = 4 * 1024 * 1024;
/// Retained outputs of earlier builds, in one archive.
const ARTIFACT_INPUTS: &str = "artifact-inputs.tar";

#[derive(Default)]
pub(super) struct Worker {
    token: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn busy(&self) -> bool {
        self.thread.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub(super) fn heartbeat(&mut self, origin: &str, id: Uuid, client: &Client, token: &str) {
        *self.token.lock().unwrap() = token.to_owned();
        if self.busy() {
            return;
        }
        let session = Session {
            url: format!("{origin}/api/v1/build-runners/jobs"),
            client: client.clone(),
            token: self.token.clone(),
            stop: self.stop.clone(),
            executor: Uuid::new_v4(),
            operation: None,
            until: None,
        };
        self.thread = Some(thread::spawn(move || {
            // Before asking for work: a lost build may be handed out again.
            let place = match Place::claim(&folder(id)) {
                Ok(place) => place,
                Err(error) => {
                    report(&format!("This Mac takes no build now. {error:#}"));
                    return;
                }
            };
            if session.run(id, &place).is_err() {
                report("The Mac stopped this build. Check the connection and the build details.");
            }
        }));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct Session {
    client: Client,
    url: String,
    token: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    executor: Uuid,
    operation: Option<Uuid>,
    until: Option<i64>,
}

/// macOS drops what a launch agent prints, so a message also goes to the system log.
fn report(message: &str) {
    eprintln!("{message}");
    let _ = Command::new("/usr/bin/logger")
        .arg(format!("Hamster build runner: {message}"))
        .status();
}

fn now() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64)
}

impl Session {
    fn call(&self, mut body: Value) -> Result<Value> {
        body["executor"] = json!(self.executor);
        body["operation_id"] = json!(self.operation);
        let started = SystemTime::now();
        loop {
            let left = self.until.unwrap_or(i64::MAX) - now()?;
            ensure!(!self.stop.load(Ordering::Acquire) && left > 0);
            let token = self.token.lock().unwrap().clone();
            let answer = self
                .client
                .post(&self.url)
                .bearer_auth(token)
                .json(&body)
                .timeout(Duration::from_secs(left.min(10) as u64))
                .send();
            match answer {
                Ok(response) if response.status().is_success() => {
                    let mut bytes = Vec::new();
                    if response
                        .take(1024 * 1024 + 1)
                        .read_to_end(&mut bytes)
                        .is_ok()
                    {
                        ensure!(bytes.len() <= 1024 * 1024);
                        return Ok(serde_json::from_slice(&bytes)?);
                    }
                    // A partial read retries the identical operation and offset.
                }
                Ok(response)
                    if response.status().is_client_error()
                        && response.status() != StatusCode::UNAUTHORIZED =>
                {
                    bail!("The assignment ended.")
                }
                _ => {}
            }
            ensure!(started.elapsed()? < Duration::from_secs(55));
            thread::sleep(Duration::from_secs(1));
        }
    }

    fn check(&mut self) -> Result<()> {
        let answer = self.call(json!({"type":"check"}))?;
        ensure!(answer["active"] == true);
        self.until = Some(
            answer["expires_at"]
                .as_i64()
                .context("The lease has no deadline.")?,
        );
        ensure!(self.until.unwrap() > now()?);
        Ok(())
    }

    fn run(mut self, id: Uuid, place: &Place) -> Result<()> {
        let next = self.call(json!({"type":"next"}))?;
        if next.is_null() {
            return Ok(());
        }
        let operation = serde_json::from_value(next["operation_id"].clone())?;
        self.operation = Some(operation);
        let key = hex::decode(text(&next, "signing_key")?)?;
        let envelope = self.call(json!({"type":"take"}))?;
        let payload = text(&envelope, "payload")?;
        UnparsedPublicKey::new(&ECDSA_P384_SHA384_ASN1, key)
            .verify(
                payload.as_bytes(),
                &hex::decode(text(&envelope, "signature")?)?,
            )
            .map_err(|_| anyhow::anyhow!("Studio could not verify this build."))?;
        let job: Job = serde_json::from_str(payload)?;
        ensure!(
            job.runner_id == id
                && job.operation_id == operation
                && job.manifest.platform == platform()
        );
        self.check()?;
        let mut files = BTreeMap::new();
        let mut logs = Vec::new();
        let result = self.build(&job, &place.work, &mut files, &mut logs);
        let outcome = match result {
            Ok(value) => value,
            Err(_) => {
                files.retain(|digest, _| logs.iter().any(|log| log["sha384"] == *digest));
                json!({"status":"failed","code":"native_build_failed"})
            }
        };
        self.check()?;
        let body = json!({"job_sha384":hex::encode(Sha384::digest(payload)),
            "execution":{"build_id":job.build_id,"outcome":outcome,"logs":logs}})
        .to_string();
        let signature = MachineKey::load(id)?.sign(body.as_bytes())?;
        let response = self.call(
            json!({"type":"result","result":{"payload":body,"signature":hex::encode(signature)}}),
        )?;
        for (digest, path) in files {
            let mut input = File::open(path)?;
            let mut offset = response["received"][&digest].as_u64().unwrap_or(0);
            use std::io::{Seek, SeekFrom};
            input.seek(SeekFrom::Start(offset))?;
            let mut buffer = vec![0; CHUNK];
            let size = input.metadata()?.len();
            while offset < size {
                let length = (size - offset).min(CHUNK as u64) as usize;
                input.read_exact(&mut buffer[..length])?;
                self.call(json!({"type":"output","sha384":digest,"offset":offset,
                    "data":STANDARD.encode(&buffer[..length])}))?;
                offset += length as u64;
            }
        }
        self.call(json!({"type":"finish"}))?;
        Ok(())
    }

    fn build(
        &mut self,
        job: &Job,
        root: &Path,
        files: &mut BTreeMap<String, PathBuf>,
        logs: &mut Vec<Value>,
    ) -> Result<Value> {
        let manifest = &job.manifest;
        let source = root.join("source");
        let bundles = root.join("bundles");
        for dir in ["source", "bundles", "home", "tmp", "target", "cargo"] {
            fs::create_dir(root.join(dir))?;
        }
        let mut remaining = MAX;
        for item in &manifest.files {
            ensure!(item.size <= remaining);
            remaining -= item.size;
            // A second file with either archive name already exists, so it fails here.
            let path = if ["source.tar", ARTIFACT_INPUTS].contains(&item.name.as_str()) {
                root.join(&item.name)
            } else {
                ensure!(
                    item.name.ends_with(".bundle") && safe(&item.name) && !item.name.contains('/')
                );
                bundles.join(&item.name)
            };
            let mut file = File::create_new(path)?;
            let mut digest = Sha384::new();
            let mut offset = 0;
            while offset < item.size {
                let reply =
                    self.call(json!({"type":"input","sha384":item.sha384,"offset":offset}))?;
                let chunk = STANDARD.decode(text(&reply, "data")?)?;
                ensure!(chunk.len() as u64 == (item.size - offset).min(CHUNK as u64));
                file.write_all(&chunk)?;
                digest.update(&chunk);
                offset += chunk.len() as u64;
            }
            ensure!(hex::encode(digest.finalize()) == item.sha384);
        }
        extract(&root.join("source.tar"), &source)?;
        verify_tree(&source, &manifest.tree_sha)?;
        for item in &manifest.files {
            let Some(name) = item.name.strip_suffix(".bundle") else {
                continue;
            };
            let commit = match &job.sources {
                _ if name == "source" => &job.source,
                Some(sources) => sources.get(name).context("Unknown source history.")?,
                None => continue,
            };
            verify_bundle(&bundles.join(&item.name), commit)?;
        }
        if manifest.has(|name| name == ARTIFACT_INPUTS) {
            let artifacts = root.join("artifact-inputs");
            fs::create_dir(&artifacts)?;
            extract(&root.join(ARTIFACT_INPUTS), &artifacts)?;
        }
        ensure!(safe(&manifest.recipe));
        let recipe: Recipe = serde_json::from_reader(File::open(source.join(&manifest.recipe))?)?;
        let native_path = manifest
            .variables
            .get("NATIVE_RECIPE")
            .map_or(".dagger/native.json", String::as_str);
        ensure!(safe(native_path));
        let native: Native = serde_json::from_reader(File::open(source.join(native_path))?)?;
        ensure!(
            recipe.schema_version == 1
                && recipe.module == "."
                && native.schema_version == 1
                && recipe.build == native.build_function.as_deref().unwrap_or("build")
                && safe(&native.artifacts)
                && manifest.required_checks.len() <= 64
        );
        let mut checks = vec![];
        for (i, name) in manifest.required_checks.iter().enumerate() {
            let function = recipe.checks.get(name).context("Unknown required check.")?;
            let commands = native
                .checks
                .get(function)
                .context("Missing native check.")?;
            let evidence = self.step(job, root, commands, &format!("check-{i}"), files, logs)?;
            checks.push(json!({"name":name,"passed":true,"evidence_sha384":evidence}));
        }
        self.step(job, root, &native.build, "build", files, logs)?;
        let out = source.join(&native.artifacts);
        ensure!(out.canonicalize()?.starts_with(source.canonicalize()?) && out.is_dir());
        let mut artifacts = Vec::new();
        let mut remaining = MAX;
        for entry in walkdir::WalkDir::new(&out).sort_by_file_name() {
            let entry = entry?;
            if entry.file_type().is_dir() {
                continue;
            }
            ensure!(
                entry.file_type().is_file()
                    && artifacts.len() < 1024
                    && entry.metadata()?.len() <= remaining
            );
            remaining -= entry.metadata()?.len();
            let path = entry.path();
            let name = path
                .strip_prefix(&out)?
                .to_str()
                .context("Invalid artifact name.")?;
            artifacts.push(receipt(name, path, files)?);
        }
        Ok(json!({"status":"succeeded","checks":checks,"artifacts":artifacts}))
    }

    fn step(
        &mut self,
        job: &Job,
        root: &Path,
        commands: &[Vec<String>],
        name: &str,
        files: &mut BTreeMap<String, PathBuf>,
        logs: &mut Vec<Value>,
    ) -> Result<String> {
        ensure!(!commands.is_empty());
        let path = root.join(format!("{name}.log"));
        let log = File::create_new(&path)?;
        log.lock()?; // Every process of the step shares it, see Place.
        let started = Instant::now();
        let sdk = installed_sdk();
        let mut passed = true;
        for args in commands {
            self.check()?;
            let (program, arguments) = args.split_first().context("Missing build command.")?;
            let mut command = Command::new(program);
            let home = PathBuf::from(std::env::var_os("HOME").context("No Mac user home.")?);
            command.args(arguments).current_dir(root.join("source")).env_clear()
                .env("PATH",format!("{}/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/nix/var/nix/profiles/default/bin",home.display()))
                .env("RUSTUP_HOME",home.join(".rustup")).env("HOME",root.join("home"))
                .env("CARGO_HOME",root.join("cargo")).env("TMPDIR",root.join("tmp"))
                .env("CARGO_TARGET_DIR",root.join("target")).env("CARGO_BUILD_JOBS","2").env("CARGO_INCREMENTAL","0")
                .env("RELEASE_SOURCE_IDENTITY",json!({"commit_sha":job.source,"tree_sha":job.manifest.tree_sha}).to_string())
                .stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log.try_clone()?).process_group(0);
            if let Some(path) = &sdk {
                command.env("SDKROOT", path);
            }
            // Keep local account and temporary source paths out of Rust outputs.
            command.env("CARGO_ENCODED_RUSTFLAGS", format!(
                "--remap-path-prefix={}=~\x1f--remap-path-prefix={}=/build\x1f--remap-path-prefix={}=/build",
                home.display(),root.display(),root.canonicalize()?.display()
            ));
            if job.manifest.has(|name| name.ends_with(".bundle")) {
                command.env(
                    "RELEASE_SOURCE_INPUTS",
                    root.join("bundles").canonicalize()?,
                );
            }
            if job.manifest.has(|name| name == ARTIFACT_INPUTS) {
                command.env(
                    "RELEASE_ARTIFACT_INPUTS",
                    root.join("artifact-inputs").canonicalize()?,
                );
            }
            for (key, value) in &job.manifest.variables {
                if key != "NATIVE_RECIPE" {
                    ensure!(
                        !matches!(
                            key.as_str(),
                            "HOME" | "PATH" | "TMPDIR" | "RUSTUP_HOME" | "SDKROOT" | "RUSTFLAGS"
                        ) && !["CARGO_", "RELEASE_", "AWS_", "DYLD_"]
                            .iter()
                            .any(|p| key.starts_with(p))
                    );
                    command.env(key, value);
                }
            }
            let mut process = Process(command.spawn()?);
            fs::write(root.join("group"), process.0.id().to_string())?;
            let mut checked = Instant::now();
            loop {
                ensure!(
                    started.elapsed().as_secs() < 3540
                        && log.metadata()?.len() <= LOG
                        && !self.stop.load(Ordering::Acquire)
                );
                if checked.elapsed() >= Duration::from_secs(3) {
                    self.check()?;
                    checked = Instant::now();
                }
                if let Some(status) = process.0.try_wait()? {
                    passed = status.success();
                    break;
                }
                thread::sleep(Duration::from_millis(150));
            }
            if !passed {
                break;
            }
        }
        ensure!(log.metadata()?.len() <= LOG);
        let record = receipt(&format!("logs/{name}.log"), &path, files)?;
        let digest = text(&record, "sha384")?.to_owned();
        logs.push(record);
        ensure!(passed);
        Ok(digest)
    }
}

/// Short, because a build puts Unix sockets below it, and macOS allows 104 bytes for their path.
fn folder(id: Uuid) -> PathBuf {
    std::env::temp_dir().join(format!("hb-{}", &id.simple().to_string()[24..]))
}

/// The one work folder of this runner. One attempt at a time owns it, also with a second copy
/// of the program. After a crash the processes of the earlier attempt may still run: each
/// holds the lock of its step's log, so the recorded group is theirs and not a reused number.
struct Place {
    work: PathBuf,
    _held: File,
}

impl Place {
    fn claim(folder: &Path) -> Result<Self> {
        let private = |path: &Path| DirBuilder::new().recursive(true).mode(0o700).create(path);
        private(folder)?;
        let held = File::create(folder.join("held"))?;
        held.try_lock().context("This Mac already runs a build.")?;
        let work = folder.join("w");
        if work.exists() {
            let group = fs::read_to_string(work.join("group")).unwrap_or_default();
            for entry in fs::read_dir(&work)? {
                let path = entry?.path();
                if path.extension().is_none_or(|kind| kind != "log") {
                    continue;
                }
                let log = File::open(&path)?;
                let started = Instant::now();
                while log.try_lock().is_err() {
                    ensure!(
                        started.elapsed() < Duration::from_secs(10),
                        "A process of an earlier build does not end. End the process that has {} open.",
                        path.display()
                    );
                    if let Ok(group) = group.parse() {
                        stop(group);
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
            clear(&work)?;
        }
        private(&work)?;
        Ok(Self { work, _held: held })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = clear(&self.work);
    }
}

/// Some tools, such as Go, leave read-only folders behind.
fn clear(work: &Path) -> Result<()> {
    if fs::remove_dir_all(work).is_err() {
        let _ = Command::new("/bin/chmod")
            .args(["-R", "u+rwX"])
            .arg(work)
            .stderr(Stdio::null())
            .status();
        fs::remove_dir_all(work)?;
    }
    Ok(())
}

/// To kill, group 0 is the runner's own group, and 1 is every process of the user. A number
/// above the range of a process number can wrap to either.
fn stoppable(group: u32) -> bool {
    i32::try_from(group).is_ok_and(|group| group > 1)
}

fn stop(group: u32) {
    if !stoppable(group) {
        return;
    }
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{group}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        // The recipe and children share a dedicated process group.
        stop(self.0.id());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn safe(name: &str) -> bool {
    !name.is_empty()
        && Path::new(name)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
}

fn extract(path: &Path, root: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(File::open(path)?);
    // Two names can be one file on a Mac. The second must fail, not replace the first.
    archive.set_overwrite(false);
    let mut remaining = MAX;
    let mut links = Vec::new();
    for (i, item) in archive.entries()?.enumerate() {
        let mut entry = item?;
        let kind = entry.header().entry_type();
        ensure!(
            i < 100_000
                && entry.size() <= remaining
                && (kind.is_dir() || kind.is_file() || kind.is_symlink())
        );
        ensure!(entry.path()?.components().all(
            |part| matches!(part,Component::Normal(value) if !value.eq_ignore_ascii_case(".git"))
        ));
        remaining -= entry.size();
        if kind.is_dir() {
            // Its mode is ignored: a read-only folder could not be removed after the job.
            fs::create_dir_all(root.join(entry.path()?))?;
        } else if kind.is_symlink() {
            let target = entry.link_name()?.context("A link has no target.")?;
            links.push((entry.path()?.into_owned(), target.into_owned()));
        } else {
            ensure!(entry.unpack_in(root)?);
        }
    }
    // Links come after every file and folder, so nothing is written through one. Their own
    // folders are made before the first link: a path through a link's name finds a real
    // folder there, and creating that link then fails, as it does for any used name.
    for (path, _) in &links {
        fs::create_dir_all(root.join(path).parent().context("A link has no folder.")?)?;
    }
    for (path, target) in &links {
        symlink(target, root.join(path))?;
    }
    for (path, _) in &links {
        follow(root, path)?;
    }
    Ok(())
}

/// Follows a link as the system does and fails at the first step outside `root`. Checking only
/// where it ends would accept a target that leaves the folder and comes back by its name.
fn follow(root: &Path, link: &Path) -> Result<()> {
    let mut place = root.to_owned();
    let mut links = 0;
    // The next step is last.
    let mut steps: Vec<PathBuf> = Vec::new();
    let add = |steps: &mut Vec<PathBuf>, path: &Path| {
        steps.extend(path.components().rev().map(|step| step.as_os_str().into()));
    };
    add(&mut steps, link);
    while let Some(step) = steps.pop() {
        match step.components().next() {
            None | Some(Component::CurDir) => {}
            Some(Component::ParentDir) => {
                ensure!(place != root, "A link leaves its folder.");
                place.pop();
            }
            Some(Component::Normal(name)) => {
                ensure!(!name.eq_ignore_ascii_case(".git"), "A link names .git.");
                let next = place.join(name);
                if fs::symlink_metadata(&next)?.is_symlink() {
                    links += 1;
                    ensure!(links <= 32, "A link does not end.");
                    add(&mut steps, &fs::read_link(&next)?);
                } else {
                    place = next;
                }
            }
            Some(_) => bail!("A link has an absolute target."),
        }
    }
    // Opening it must work too. The steps above accept `file/..`, which the system refuses.
    fs::metadata(root.join(link))?;
    Ok(())
}

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("/usr/bin/git")
        .args(args)
        .current_dir(folder)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("PATH", "/usr/bin:/bin")
        .output()?;
    ensure!(out.status.success());
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

/// The history a build may read is the approved commit and nothing beside it. Git computes
/// every object's name again when the build clones the bundle, so the commit fixes the content.
fn verify_bundle(bundle: &Path, commit: &str) -> Result<()> {
    let folder = bundle.parent().context("The bundle has no folder.")?;
    let name = bundle.to_str().context("Invalid bundle path.")?;
    ensure!(
        git(folder, &["bundle", "list-heads", name])? == format!("{commit} HEAD"),
        "The source history differs from the approved commit."
    );
    Ok(())
}

// Reproduce Releases' accepted tree from the credential-free archive. Neither
// global filters nor an inherited Git directory may influence the comparison.
fn verify_tree(source: &Path, expected: &str) -> Result<()> {
    let git = |args: &[&str]| git(source, args);
    git(&["init", "--quiet"])?;
    git(&["add", "--all", "--force", "--", "."])?;
    ensure!(git(&["write-tree"])? == expected);
    fs::remove_dir_all(source.join(".git"))?;
    Ok(())
}

// A newer SDK on disk can require a linker newer than the installed command
// line tools. Prefer the host OS SDK when present, otherwise let Xcode choose.
fn installed_sdk() -> Option<PathBuf> {
    let version = Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .env_clear()
        .output()
        .ok()?;
    let major = std::str::from_utf8(&version.stdout)
        .ok()?
        .split('.')
        .next()?
        .parse::<u32>()
        .ok()?;
    let path = PathBuf::from(format!(
        "/Library/Developer/CommandLineTools/SDKs/MacOSX{major}.sdk"
    ));
    path.is_dir().then_some(path)
}

fn platform() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "darwin/arm64"
    } else {
        "darwin/amd64"
    }
}
fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key].as_str().context("Missing signed build field.")
}
fn receipt(name: &str, path: &Path, files: &mut BTreeMap<String, PathBuf>) -> Result<Value> {
    let mut file = File::open(path)?;
    let mut hash = Sha384::new();
    let size = std::io::copy(&mut file, &mut hash)?;
    let digest = hex::encode(hash.finalize());
    files.insert(digest.clone(), path.to_owned());
    Ok(json!({"name":name,"size":size,"sha384":digest}))
}

#[derive(Deserialize)]
struct Job {
    operation_id: Uuid,
    runner_id: Uuid,
    source: String,
    /// The approved commit of each pinned source. Releases before this field did not name them.
    sources: Option<BTreeMap<String, String>>,
    build_id: String,
    manifest: Manifest,
}
#[derive(Deserialize)]
struct Manifest {
    platform: String,
    tree_sha: String,
    files: Vec<Input>,
    recipe: String,
    required_checks: Vec<String>,
    variables: BTreeMap<String, String>,
}
impl Manifest {
    fn has(&self, matches: impl Fn(&str) -> bool) -> bool {
        self.files.iter().any(|file| matches(&file.name))
    }
}
#[derive(Deserialize)]
struct Input {
    name: String,
    size: u64,
    sha384: String,
}
#[derive(Deserialize)]
struct Recipe {
    schema_version: u32,
    module: String,
    build: String,
    checks: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct Native {
    schema_version: u32,
    build_function: Option<String>,
    checks: BTreeMap<String, Vec<Vec<String>>>,
    build: Vec<Vec<String>>,
    artifacts: String,
}

#[cfg(test)]
#[path = "job/tests.rs"]
mod tests;
