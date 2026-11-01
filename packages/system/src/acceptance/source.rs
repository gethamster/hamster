use super::{
    core::{Acceptance, read_json},
    gates::*,
    probe_support::execute,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "source_effect_tests.rs"]
mod effect_tests;
#[path = "source_recovery.rs"]
mod recovery;
#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;

impl Acceptance {
    pub(crate) fn seed(&mut self) -> Result<Value> {
        self.seed_with(&Native)
    }
    fn seed_with(&mut self, io: &impl SourceIo) -> Result<Value> {
        if self.scope == "standalone" {
            return self.verify_seed_with(io);
        }
        let started = Instant::now();
        let examples = crate::resources::examples()?;
        let source = examples.path().join(&self.project);
        let destination = self.state.join("repositories").join(&self.project);
        let commit = seed_repository(
            &destination,
            &source,
            &source.parent().unwrap().join("build.Dockerfile"),
        )?;
        io.register_git(self)?;
        let remote = format!(
            "http://127.0.0.1:{}/local/{}.git",
            self.base + 5,
            self.project
        );
        if io.git(&destination, &["remote"], None)?.is_empty() {
            io.git(&destination, &["remote", "add", "origin", &remote], None)?;
        }
        ensure!(
            io.git(&destination, &["remote", "get-url", "origin"], None)? == remote,
            "seed remote differs from this Local installation"
        );
        io.git(
            &destination,
            &["push", "origin", "main"],
            Some(&self.token("git_operator")?),
        )?;
        let tree = io.git(
            &destination,
            &["rev-parse", &format!("{commit}^{{tree}}")],
            None,
        )?;
        io.record(
            self,
            "seed",
            started,
            json!({"commit_sha":commit,"tree_sha":tree}),
        )
    }
    fn verify_seed_with(&mut self, io: &impl SourceIo) -> Result<Value> {
        let started = Instant::now();
        let repo = self.state.join("repositories/system");
        ensure!(
            repo.join(".git").is_dir(),
            "Studio system seed repository is missing"
        );
        ensure!(
            io.git(&repo, &["status", "--porcelain"], None)?.is_empty(),
            "Studio seed has uncommitted changes"
        );
        ensure!(
            io.git(&repo, &["branch", "--show-current"], None)? == "main",
            "Studio seed must be on main"
        );
        let head = io.git(&repo, &["rev-parse", "HEAD"], None)?;
        let remote = format!("http://127.0.0.1:{}/standalone/system.git", self.base + 5);
        let remote_main = io.git(
            &repo,
            &["ls-remote", &remote, "refs/heads/main"],
            Some(&self.token("git_operator")?),
        )?;
        ensure!(
            remote_main.split_whitespace().next() == Some(head.as_str()),
            "Studio seed and WALGIT main differ"
        );
        let seeded = read_json(&self.state.join("system-seed.json"))?;
        ensure!(
            seeded["project_id"] == self.project_id && seeded["seed_commit"] == head,
            "Studio seed receipt does not match the system source"
        );
        pinned_images(&fs::read_to_string(repo.join("Dockerfile"))?)?;
        let tree = io.git(&repo, &["rev-parse", "HEAD^{tree}"], None)?;
        io.record(
            self,
            "seed_verified",
            started,
            json!({"commit_sha":head,"tree_sha":tree}),
        )
    }
    pub(crate) fn workspace(&mut self) -> Result<Value> {
        self.workspace_with(&Native)
    }
    fn workspace_with(&mut self, io: &impl SourceIo) -> Result<Value> {
        let started = Instant::now();
        if self.scope == "standalone" {
            self.verify_seed_with(io)?;
        }
        ensure!(
            ["hello", "calculator", "notes", "system"].contains(&self.project.as_str()),
            "invalid workspace project"
        );
        let directory = format!("/workspace/{}", self.project);
        let remote = format!("http://deliver-bridge:8090/git/{}", self.project);
        let script = r#"set -eu; if [ -d "$1/.git" ]; then [ "$(git -C "$1" remote get-url origin)" = "$2" ]; else git clone "$2" "$1" >&2; fi; git -C "$1" rev-parse HEAD"#;
        let head = io.compose(
            self,
            &[
                "exec", "-T", "deliver", "sh", "-c", script, "--", &directory, &remote,
            ],
        )?;
        ensure!(
            valid_sha(&head),
            "workspace did not report a valid commit identity"
        );
        if self.scope == "standalone" {
            ensure!(
                self.identity()["commit_sha"] == head,
                "Studio workspace differs from seeded source"
            );
        }
        io.record(self, "workspace_ready", started, json!({"commit_sha":head}))
    }
    pub(crate) fn integrated_tree(&self, run: &str, commit: &str) -> Result<String> {
        self.integrated_tree_with(run, commit, &Native)
    }
    fn integrated_tree_with(&self, run: &str, commit: &str, io: &impl SourceIo) -> Result<String> {
        ensure!(
            valid_id(run) && ![".", ".."].contains(&run) && valid_sha(commit),
            "invalid integrated Run identity"
        );
        let directory = format!(
            "/data/horde/projects/{}/workspaces/{run}/integrated",
            self.project_id
        );
        let tree = io.compose(
            self,
            &[
                "exec",
                "-T",
                "deliver",
                "git",
                "-C",
                &directory,
                "rev-parse",
                &format!("{commit}^{{tree}}"),
            ],
        )?;
        ensure!(valid_sha(&tree), "could not verify merged Run tree");
        Ok(tree)
    }
}
fn output(command: Command) -> Result<String> {
    String::from_utf8(execute(command, Duration::from_secs(180))?)
        .map(|text| text.trim().to_owned())
        .map_err(|_| anyhow::anyhow!("invalid source command output"))
}
pub(crate) fn git(repo: &Path, arguments: &[&str], token: Option<&str>) -> Result<String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(arguments)
        .env("GIT_TERMINAL_PROMPT", "0");
    if let Some(token) = token {
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: Bearer {token}"),
            );
    }
    output(command)
}
fn compose(driver: &Acceptance, arguments: &[&str]) -> Result<String> {
    output(compose_command(driver, arguments))
}
fn compose_command(driver: &Acceptance, arguments: &[&str]) -> Command {
    let mut command = Command::new("docker");
    command
        .args([
            "compose",
            "--project-name",
            &format!("hamster-{}", driver.scope),
            "--file",
        ])
        .arg(driver.state.join("compose.json"))
        .args(arguments);
    command
}
pub(crate) fn seed_repository(destination: &Path, source: &Path, recipe: &Path) -> Result<String> {
    seed_repository_with_recipe(destination, source, Some(recipe))
}

pub(crate) fn seed_native_repository(destination: &Path, source: &Path) -> Result<String> {
    ensure!(
        !destination.is_symlink(),
        "native seed destination cannot be a symbolic link"
    );
    if !destination.exists() {
        ensure!(
            fs::symlink_metadata(source)?.is_dir(),
            "native seed source must be a real directory"
        );
    }
    seed_repository_with_recipe(destination, source, None)
}

fn seed_repository_with_recipe(
    destination: &Path,
    source: &Path,
    recipe: Option<&Path>,
) -> Result<String> {
    if destination.exists() {
        ensure!(
            destination.join(".git").is_dir(),
            "existing seed directory is not a Git repository"
        );
        ensure!(
            git(destination, &["status", "--porcelain"], None)?.is_empty(),
            "existing seed has uncommitted work; refusing to replace it"
        );
        return git(destination, &["rev-parse", "HEAD"], None);
    }
    fs::create_dir_all(destination)?;
    fs::set_permissions(destination, fs::Permissions::from_mode(0o700))?;
    copy_seed(source, destination)?;
    if let Some(recipe) = recipe {
        ensure!(
            !fs::symlink_metadata(recipe)?.file_type().is_symlink(),
            "seed cannot contain symbolic links"
        );
        fs::copy(recipe, destination.join("Dockerfile"))?;
    }
    git(destination, &["init", "-b", "main"], None)?;
    git(
        destination,
        &["config", "user.name", "Local acceptance"],
        None,
    )?;
    git(
        destination,
        &["config", "user.email", "local-acceptance@horde.invalid"],
        None,
    )?;
    git(destination, &["add", "."], None)?;
    git(
        destination,
        &[
            "commit",
            "-m",
            "feat: seed independently deployable example",
        ],
        None,
    )?;
    git(destination, &["rev-parse", "HEAD"], None)
}
fn copy_seed(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(!kind.is_symlink(), "seed cannot contain symbolic links");
        if [std::ffi::OsStr::new("target"), std::ffi::OsStr::new(".git")]
            .contains(&entry.file_name().as_os_str())
        {
            continue;
        }
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            fs::create_dir_all(&target)?;
            copy_seed(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
fn pinned_images(recipe: &str) -> Result<()> {
    let images = recipe
        .lines()
        .filter_map(|line| {
            let parts = line.split_whitespace().collect::<Vec<_>>();
            if (parts.len() == 2 || parts.len() == 4 && parts[2].eq_ignore_ascii_case("AS"))
                && parts[0].eq_ignore_ascii_case("FROM")
            {
                Some(parts[1])
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    ensure!(
        images.len() >= 2
            && images[0].starts_with("golang@sha256:")
            && images
                .last()
                .unwrap()
                .starts_with("gcr.io/distroless/static-debian12@sha256:")
            && valid_digest(images[0])
            && valid_digest(images.last().unwrap()),
        "Signals recipe requires pinned Go and distroless images"
    );
    Ok(())
}
fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn worker_directory(
    scope: &str,
    project: &str,
    run: &str,
    step: &str,
    inspection: &Value,
) -> Result<String> {
    ensure!(
        valid_id(run) && ![".", ".."].contains(&run),
        "invalid Run identity"
    );
    let steps = items(inspection, "steps")
        .iter()
        .filter(|item| item["name"] == step)
        .collect::<Vec<_>>();
    ensure!(
        steps.len() == 1 && steps[0]["state"] == "failed",
        "failed agent worker could not be identified"
    );
    let attempts = items(inspection, "attempts")
        .iter()
        .filter(|item| item["step"] == steps[0]["id"])
        .collect::<Vec<_>>();
    let latest = attempts
        .last()
        .ok_or_else(|| anyhow::anyhow!("failed implementation has no worker attempt"))?;
    ensure!(
        latest["state"] == "failed",
        "latest agent attempt is not failed"
    );
    let worker = text(latest, "worker")?;
    if scope == "local" {
        ensure!(
            uuid::Uuid::parse_str(worker).is_ok_and(|value| value.to_string() == worker),
            "invalid worker identity"
        );
    } else {
        ensure!(
            worker.len() <= 128
                && worker
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid worker identity"
        );
    }
    let workers = items(inspection, "workers")
        .iter()
        .filter(|item| item["id"] == worker && (scope != "local" || item["step"] == steps[0]["id"]))
        .collect::<Vec<_>>();
    ensure!(
        workers.len() == 1,
        "latest failed worker could not be identified"
    );
    if scope == "local" {
        ensure!(
            workers[0]["status"] == "failed" || workers[0]["status"] == "stopped",
            "latest failed worker is not stopped"
        );
    }
    let expected = format!("/workspace/.horde-workspaces/{project}/{run}/{worker}");
    ensure!(
        workers[0]["workspace"] == expected,
        "failed worker workspace is outside this Run"
    );
    Ok(expected)
}
trait SourceIo {
    fn git(&self, repo: &Path, args: &[&str], token: Option<&str>) -> Result<String> {
        git(repo, args, token)
    }
    fn compose(&self, driver: &Acceptance, args: &[&str]) -> Result<String> {
        compose(driver, args)
    }
    fn register_git(&self, driver: &Acceptance) -> Result<()> {
        crate::git_setup::register(&driver.scope, &driver.state).map(|_| ())
    }
    fn bridge(&self, driver: &Acceptance, operation: &str, payload: Value) -> Result<Value> {
        driver.bridge(operation, payload)
    }
    fn run_state(&self, driver: &Acceptance) -> Result<Value> {
        driver.run_state()
    }
    fn head(&self, driver: &Acceptance, workspace: &str) -> Result<String> {
        let head = self.compose(
            driver,
            &[
                "exec",
                "-T",
                "deliver",
                "git",
                "-C",
                workspace,
                "rev-parse",
                "HEAD^{commit}",
            ],
        )?;
        ensure!(
            valid_sha(&head),
            "failed worker Git head could not be verified"
        );
        Ok(head)
    }
    fn tree(&self, driver: &Acceptance, run: &str, commit: &str) -> Result<String> {
        driver.integrated_tree(run, commit)
    }
    fn record(
        &self,
        driver: &mut Acceptance,
        stage: &str,
        started: Instant,
        identity: Value,
    ) -> Result<Value> {
        driver.record(stage, started, identity)
    }
}
struct Native;
impl SourceIo for Native {}
