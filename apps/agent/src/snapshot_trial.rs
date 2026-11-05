//! `system_snapshot_trial`: Delivery's trial build of a repository's sandbox recipe.
//!
//! A trial builds and verifies the recipe at one pushed commit without changing the
//! snapshot threads use. The runtime, not the model, names the commit: the HEAD of
//! the repository's clone, which must be committed and pushed and must pass the
//! local recipe check first, so a trial never spends a build on a recipe Studio
//! would refuse.
//!
//! Wire contract (capability `team.snapshot_trial`, through the thread's System
//! session like every other Delivery tool). Studio resolves `repository` (the
//! clone's directory name under /sandbox/repos) to the thread project's linked
//! repository and answers with the trial record:
//!
//! ```json
//! {"operation":"start","operationId":"…","repository":"web","commit":"<40 hex>","runtime":"standard"}
//! {"operation":"inspect","trialId":"<uuid>"}
//! → {"trial":{"id","status":"requested"|"building"|"passed"|"failed","runtime","repositoryId",
//!             "commit","recipeSource":"repo","recipeSha256","logTail","requestedAt","startedAt","finishedAt"}}
//! ```
use crate::client::StudioClient;
use anyhow::{Context, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const CAPABILITY: &str = "team.snapshot_trial";
const REPOSITORIES: &str = "/sandbox/repos";
const LOG_TAIL: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Standard,
    Docker,
}

/// Start a trial build of one repository's recipe at its pushed HEAD, or inspect one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Input {
    /// Build and verify `.system/sandbox.Dockerfile` at the repository's current
    /// commit, which must be committed and pushed. Retry with the same operationId.
    Start {
        operation_id: String,
        /// The repository's directory name under /sandbox/repos.
        repository: String,
        /// The sandbox runtime to build for; standard unless the project uses Docker threads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime: Option<Runtime>,
    },
    /// Read a trial's state and log tail.
    Inspect { trial_id: String },
}

fn valid_operation(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn valid_repository(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl Input {
    /// Argument checks that need no sandbox.
    pub fn validate(&self) -> anyhow::Result<()> {
        match self {
            Self::Start {
                operation_id,
                repository,
                ..
            } => {
                ensure!(
                    valid_operation(operation_id),
                    "operationId must be 1-128 letters, digits, '-', '_', '.' or ':'"
                );
                ensure!(
                    valid_repository(repository),
                    "repository must be a directory name under /sandbox/repos, e.g. \"web\""
                );
            }
            Self::Inspect { trial_id } => {
                ensure!(
                    uuid::Uuid::parse_str(trial_id).is_ok(),
                    "trialId must be the id a started trial returned"
                );
            }
        }
        Ok(())
    }
}

fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("PATH", crate::validation::SANDBOX_PATH)
        .output()
        .context("git is required")?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The commit a trial builds: the clone's HEAD, committed, pushed, with a recipe
/// that passes the local check.
pub fn pushed_commit(clone: &Path) -> anyhow::Result<String> {
    ensure!(
        clone.join(".git").exists(),
        "{} is not a cloned repository",
        clone.display()
    );
    let commit = git(clone, &["rev-parse", "HEAD"])?;
    ensure!(
        git(clone, &["status", "--porcelain", "--untracked-files=no"])?.is_empty(),
        "The repository has uncommitted changes: commit and push the recipe first"
    );
    ensure!(
        !git(clone, &["branch", "--remotes", "--contains", &commit])?.is_empty(),
        "Commit {commit} is not pushed: push the branch first, the builder fetches it"
    );
    let recipe = git(
        clone,
        &[
            "show",
            &format!("{commit}:{}", system_sandbox_recipe::RECIPE_PATH),
        ],
    )
    .with_context(|| {
        format!(
            "Commit {commit} has no {}",
            system_sandbox_recipe::RECIPE_PATH
        )
    })?;
    let tree = system_sandbox_recipe::DirTree::open(clone)?;
    let report = system_sandbox_recipe::check(recipe.as_bytes(), Some(&tree));
    if !report.ok {
        bail!(
            "The recipe fails `system-agent recipe check`; fix it before a trial:\n{}",
            system_sandbox_recipe::human(&report)
        );
    }
    Ok(commit)
}

/// The request Studio receives for `input`, given the commit the runtime resolved.
pub fn request(input: &Input, commit: Option<&str>) -> Value {
    match input {
        Input::Start {
            operation_id,
            repository,
            runtime,
        } => json!({
            "operation": "start",
            "operationId": operation_id,
            "repository": repository,
            "commit": commit,
            "runtime": runtime.unwrap_or(Runtime::Standard),
        }),
        Input::Inspect { trial_id } => json!({"operation": "inspect", "trialId": trial_id}),
    }
}

/// The trial as the model sees it: the record with a bounded log tail.
pub fn result(response: Value) -> Value {
    let mut trial = response.get("trial").cloned().unwrap_or(response);
    if let Some(log) = trial.get("logTail").and_then(Value::as_str) {
        let chars: Vec<char> = log.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(LOG_TAIL)..]
            .iter()
            .collect();
        trial["logTail"] = Value::String(tail);
    }
    let note = match trial.get("status").and_then(Value::as_str) {
        Some("passed") => "The trial passed: cite its id in progress and open the pull request.",
        Some("failed") => {
            "The trial failed: steer the coding session with the log, push, and start a new trial with a new operationId."
        }
        _ => "The trial is running: inspect it again later with its id.",
    };
    json!({"trial": trial, "next": note})
}

pub async fn execute(client: StudioClient, input: Input) -> anyhow::Result<Value> {
    input.validate()?;
    let commit = match &input {
        Input::Start { repository, .. } => {
            let clone = PathBuf::from(REPOSITORIES).join(repository);
            Some(pushed_commit(&clone)?)
        }
        Input::Inspect { .. } => None,
    };
    let response = client
        .execute(CAPABILITY, request(&input, commit.as_deref()))
        .await?;
    Ok(result(response))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(value: Value) -> anyhow::Result<Input> {
        let input: Input = serde_json::from_value(value)?;
        input.validate()?;
        Ok(input)
    }

    #[test]
    fn validates_arguments() {
        let start =
            input(json!({"action":"start","operationId":"trial-1","repository":"web"})).unwrap();
        assert_eq!(
            request(&start, Some("a".repeat(40).as_str())),
            json!({"operation":"start","operationId":"trial-1","repository":"web",
                   "commit":"a".repeat(40),"runtime":"standard"})
        );
        let id = uuid::Uuid::new_v4().to_string();
        let inspect = input(json!({"action":"inspect","trialId":id})).unwrap();
        assert_eq!(
            request(&inspect, None),
            json!({"operation":"inspect","trialId":id})
        );
        for bad in [
            json!({"action":"start","operationId":"","repository":"web"}),
            json!({"action":"start","operationId":"x y","repository":"web"}),
            json!({"action":"start","operationId":"t","repository":"../etc"}),
            json!({"action":"start","operationId":"t","repository":".."}),
            json!({"action":"start","operationId":"t","repository":"a/b"}),
            json!({"action":"start","operationId":"t","repository":"web","commit":"abc"}),
            json!({"action":"start","operationId":"t","repository":"web","runtime":"kata"}),
            json!({"action":"inspect","trialId":"not-a-uuid"}),
            json!({"action":"build","operationId":"t"}),
        ] {
            assert!(input(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn bounds_the_log_and_says_what_to_do_next() {
        let shown =
            result(json!({"trial":{"id":"t","status":"failed","logTail":"x".repeat(9000)}}));
        assert_eq!(shown["trial"]["logTail"].as_str().unwrap().len(), LOG_TAIL);
        assert!(shown["next"].as_str().unwrap().contains("failed"));
        let passed = result(json!({"trial":{"id":"t","status":"passed"}}));
        assert!(passed["next"].as_str().unwrap().contains("passed"));
    }

    #[test]
    fn a_trial_needs_a_pushed_commit_with_a_checked_recipe() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote.git");
        let clone = dir.path().join("web");
        let run = |cwd: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(cwd)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "init.defaultBranch=main",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                status.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&status.stderr)
            );
        };
        run(dir.path(), &["init", "--bare", "remote.git"]);
        run(dir.path(), &["clone", remote.to_str().unwrap(), "web"]);
        std::fs::write(clone.join("go.mod"), "module x\n").unwrap();
        std::fs::write(clone.join("go.sum"), "").unwrap();
        std::fs::create_dir_all(clone.join(".system")).unwrap();
        std::fs::write(
            clone.join(system_sandbox_recipe::RECIPE_PATH),
            "ARG BASE\nFROM ${BASE}\nCOPY . /src\n",
        )
        .unwrap();
        run(&clone, &["add", "."]);
        run(&clone, &["commit", "-m", "recipe"]);
        let unpushed = pushed_commit(&clone).unwrap_err().to_string();
        assert!(unpushed.contains("not pushed"), "{unpushed}");
        run(&clone, &["push", "origin", "HEAD:main"]);
        run(&clone, &["fetch"]);
        let refused = pushed_commit(&clone).unwrap_err().to_string();
        assert!(refused.contains("copies-whole-tree"), "{refused}");
        std::fs::write(
            clone.join(system_sandbox_recipe::RECIPE_PATH),
            "ARG BASE\nFROM ${BASE}\nCOPY go.mod go.sum /tmp/deps/\nWORKDIR /sandbox\n",
        )
        .unwrap();
        let dirty = pushed_commit(&clone).unwrap_err().to_string();
        assert!(dirty.contains("uncommitted"), "{dirty}");
        run(&clone, &["commit", "-am", "fix"]);
        run(&clone, &["push", "origin", "HEAD:main"]);
        let commit = pushed_commit(&clone).unwrap();
        assert_eq!(commit.len(), 40);
    }
}
