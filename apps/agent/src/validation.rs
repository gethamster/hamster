//! Validation commands executed and recorded by the thread environment's runtime.
//!
//! The Delivery model names a command; this module runs it in the code workspace
//! and records what actually happened: argv, exit code, the git revisions it ran
//! against and the toolchain that ran it. A missing toolchain is recorded without
//! running anything, so it surfaces before completion instead of being described
//! as a pass. Studio accepts a completion only when it cites passing records.
use crate::client::StudioClient;
use anyhow::{Context, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The same minimal search path coding sessions get.
pub const SANDBOX_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_TAIL: usize = 4000;
const MAX_ARGS: usize = 64;

/// Run one validation command in this thread's code workspace.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Run {
    /// Stable ID; a retry with the same ID and command returns the original record.
    pub operation_id: String,
    /// The command as argv, e.g. ["npm","test"] or ["python3","-m","pytest"].
    pub command: Vec<String>,
    /// An absolute checkout path returned by repository_checkout.
    #[serde(default)]
    pub directory: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub commit: String,
    /// The commit's tree: its content, whatever history led to it. Empty in a record
    /// stored before trees were recorded.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tree: String,
    pub dirty: bool,
}

/// What the runtime observed. Every field is produced here, never by the model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub operation_id: String,
    pub command: Vec<String>,
    pub exit_code: Option<i32>,
    pub missing_toolchain: Option<String>,
    pub revisions: BTreeMap<String, Revision>,
    pub environment: Value,
    pub output_tail: String,
    pub started_at: u64,
    pub finished_at: u64,
}

impl Record {
    pub fn passed(&self) -> bool {
        self.exit_code == Some(0) && self.missing_toolchain.is_none()
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The executable `program` resolves to on `path`, if any.
pub fn resolve(program: &str, path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        let p = PathBuf::from(program);
        return executable(&p).then_some(p);
    }
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|p| executable(p))
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("PATH", SANDBOX_PATH)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Commit, tree and tracked-file cleanliness (test caches and other untracked
/// output do not count) of the workspace repository, or of each repository
/// directly under it when the workspace holds several.
pub fn revisions(workspace: &Path) -> BTreeMap<String, Revision> {
    let repositories: Vec<PathBuf> = if workspace.join(".git").exists() {
        vec![workspace.into()]
    } else {
        std::fs::read_dir(workspace)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join(".git").exists())
            .collect()
    };
    repositories
        .into_iter()
        .filter_map(|repo| {
            let commit = git(&repo, &["rev-parse", "HEAD"])?.trim().to_owned();
            let tree = git(&repo, &["rev-parse", "HEAD^{tree}"])?.trim().to_owned();
            let dirty = !git(&repo, &["status", "--porcelain", "--untracked-files=no"])?
                .trim()
                .is_empty();
            Some((
                repo.display().to_string(),
                Revision {
                    commit,
                    tree,
                    dirty,
                },
            ))
        })
        .collect()
}

fn tail(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars[chars.len().saturating_sub(OUTPUT_TAIL)..]
        .iter()
        .collect()
}

/// A toolchain the command needed but the environment lacks, read from the
/// conventional "not found" exits. ponytail: heuristic over shell and Python
/// messages; add patterns when another runtime reports missing tools differently.
fn missing_from_output(exit: Option<i32>, output: &str, program: &str) -> Option<String> {
    if exit == Some(127) {
        let named = output.lines().find_map(|line| {
            let line = line.trim();
            line.strip_suffix(": command not found")
                .or_else(|| line.strip_suffix(": not found"))
                .and_then(|rest| rest.rsplit(": ").next())
                .map(str::to_owned)
        });
        return Some(named.unwrap_or_else(|| program.to_owned()));
    }
    if exit.is_some_and(|c| c != 0) {
        return output.lines().find_map(|line| {
            line.split("No module named ")
                .nth(1)
                .map(|m| m.trim().trim_matches(['\'', '"']).to_owned())
        });
    }
    None
}

async fn version(program: &Path) -> Option<String> {
    let run = tokio::process::Command::new(program)
        .arg("--version")
        .env_clear()
        .envs(crate::sandbox_env::command_env(None, std::env::vars()))
        .env("PATH", SANDBOX_PATH)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(VERSION_TIMEOUT, run)
        .await
        .ok()?
        .ok()?;
    let text = [out.stdout, out.stderr].concat();
    String::from_utf8_lossy(&text)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().chars().take(200).collect())
}

fn os() -> String {
    let pretty = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_owned())
        });
    format!(
        "{} ({} {})",
        pretty.unwrap_or_else(|| std::env::consts::OS.into()),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn valid(input: &Run) -> anyhow::Result<()> {
    let id = &input.operation_id;
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.')),
        "Use a bounded operation ID"
    );
    ensure!(
        !input.command.is_empty()
            && input.command.len() <= MAX_ARGS
            && !input.command[0].trim().is_empty()
            && input
                .command
                .iter()
                .all(|a| !a.contains('\0') && a.len() <= 4096),
        "Provide the validation command as a bounded argv list"
    );
    Ok(())
}

fn record_path(root: &Path, id: &str) -> PathBuf {
    root.join("validations").join(format!("{id}.json"))
}

fn load(root: &Path, id: &str) -> anyhow::Result<Option<Record>> {
    match std::fs::read(record_path(root, id)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn store(root: &Path, record: &Record) -> anyhow::Result<()> {
    let path = record_path(root, &record.operation_id);
    let dir = path.parent().context("validation state path")?;
    std::fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{}.tmp", record.operation_id));
    std::fs::write(&temporary, serde_json::to_vec(record)?)?;
    std::fs::File::open(&temporary)?.sync_all()?;
    std::fs::rename(temporary, path)?;
    Ok(())
}

/// Execute `input` in `workspace` (state under `root`) with `trace` added to its
/// environment, and record the outcome.
/// A replay of the same operation returns the stored record without rerunning.
pub async fn run(
    root: &Path,
    workspace: &Path,
    path: &str,
    trace: &[(String, String)],
    input: &Run,
) -> anyhow::Result<Record> {
    valid(input)?;
    let directory = input.directory.as_deref().unwrap_or(workspace);
    ensure!(
        directory == workspace
            || (directory.parent() == Some(workspace)
                && directory
                    .symlink_metadata()
                    .is_ok_and(|entry| entry.is_dir())
                && directory.join(".git").is_dir()),
        "Use a repository path returned by repository_checkout"
    );
    let working_directory = directory.display().to_string();
    if let Some(prior) = load(root, &input.operation_id)? {
        ensure!(
            prior.command == input.command
                && prior.environment["workingDirectory"] == working_directory,
            "This operation ID already names a different validation command or directory"
        );
        return Ok(prior);
    }
    let revisions = revisions(workspace);
    let program = &input.command[0];
    let started_at = now();
    let mut environment = json!({"os":os(),"workingDirectory":working_directory,"path":path});
    let (exit_code, missing_toolchain, output) = match resolve(program, path) {
        None => (None, Some(program.clone()), String::new()),
        Some(executable) => {
            environment["toolchain"] = json!(executable.display().to_string());
            environment["toolchainVersion"] = json!(version(&executable).await);
            let child = tokio::process::Command::new(&executable)
                .args(&input.command[1..])
                .current_dir(directory)
                .env_clear()
                .envs(crate::sandbox_env::command_env(
                    Some(&root.join("home")),
                    std::env::vars(),
                ))
                .envs(trace.iter().cloned())
                .env("PATH", path)
                .env("CI", "1")
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output();
            // ponytail: output is buffered whole, then trimmed to its tail; stream
            // to a file if test suites start printing hundreds of megabytes.
            match tokio::time::timeout(TIMEOUT, child).await {
                Ok(out) => {
                    let out = out.context("Start the validation command")?;
                    let text =
                        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
                    let code = out.status.code();
                    match missing_from_output(code, &text, program) {
                        Some(tool) => (None, Some(tool), text),
                        None => (code, None, text),
                    }
                }
                Err(_) => {
                    environment["timedOut"] = json!(true);
                    (
                        None,
                        None,
                        format!("Timed out after {}s", TIMEOUT.as_secs()),
                    )
                }
            }
        }
    };
    let record = Record {
        operation_id: input.operation_id.clone(),
        command: input.command.clone(),
        exit_code,
        missing_toolchain,
        revisions,
        environment,
        output_tail: tail(&output),
        started_at,
        finished_at: now(),
    };
    store(root, &record)?;
    Ok(record)
}

/// Refuse to cite a run whose code revisions no longer match the workspace:
/// evidence from before the final change does not validate it.
pub fn ensure_current(root: &Path, workspace: &Path, ids: &[String]) -> anyhow::Result<()> {
    let current = revisions(workspace);
    for id in ids {
        let record = load(root, id)?
            .with_context(|| format!("Validation run {id} was not recorded in this environment"))?;
        if !record.passed() {
            match &record.missing_toolchain {
                Some(tool) => bail!(
                    "Validation run {id} did not run: `{tool}` is not installed in this environment"
                ),
                None => bail!(
                    "Validation run {id} did not pass (exit code {:?})",
                    record.exit_code
                ),
            }
        }
        ensure!(
            record.revisions == current,
            "Validation run {id} ran against {:?}, but the workspace is now at {:?}; rerun validation on the current revision",
            record.revisions,
            current
        );
    }
    Ok(())
}

/// Tool entry: run, then record the observed execution in System.
pub async fn execute(client: StudioClient, input: Run) -> anyhow::Result<Value> {
    let binding = crate::minion::binding()?
        .filter(|b| b.kind == "thread")
        .context("Validation runs only inside a thread environment")?;
    let (root, workspace) = crate::coding::sandbox_dirs();
    let trace = crate::coding::validation_trace(binding.thread_id, std::env::vars());
    let record = run(&root, &workspace, SANDBOX_PATH, &trace, &input).await?;
    let mut report = serde_json::to_value(&record)?;
    report["generation"] = json!(binding.generation);
    client.execute("team.validation", report).await?;
    let mut result = serde_json::to_value(&record)?;
    result["passed"] = json!(record.passed());
    result["note"] = json!(match &record.missing_toolchain {
        Some(tool) => format!(
            "`{tool}` is not installed in this thread's environment, so nothing was validated. Record that with team_progress and ask; do not complete."
        ),
        None if record.passed() => {
            "Recorded. Cite this operationId in team_complete validationRuns.".into()
        }
        None => "The command did not pass. Fix the cause and run validation again.".into(),
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validation_runs_in_one_checkout_and_rejects_a_different_retry_directory() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("repos");
        let first = workspace.join("first");
        let second = workspace.join("second");
        for directory in [&first, &second] {
            std::fs::create_dir_all(directory.join(".git")).unwrap();
        }
        let input = Run {
            operation_id: "check-first".into(),
            command: vec!["pwd".into()],
            directory: Some(first.clone()),
        };
        let record = run(temp.path(), &workspace, SANDBOX_PATH, &[], &input)
            .await
            .unwrap();
        assert!(record.passed());
        assert_eq!(
            record.environment["workingDirectory"],
            first.to_str().unwrap()
        );
        let retry = Run {
            directory: Some(second),
            ..input
        };
        assert!(
            run(temp.path(), &workspace, SANDBOX_PATH, &[], &retry)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn validation_commands_get_the_trace_context() {
        const THREAD: &str = "6f1c2a4e-0b7d-4c55-9a3e-2d8f1b6c7e90";
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("app");
        std::fs::create_dir_all(&workspace).unwrap();
        let input = Run {
            operation_id: "trace-thread".into(),
            command: vec![
                "sh".into(),
                "-c".into(),
                "printf %s \"$OSS_VERDICT_TRACE_THREAD\"".into(),
            ],
            directory: None,
        };
        let trace = [("OSS_VERDICT_TRACE_THREAD".to_owned(), THREAD.to_owned())];
        let record = run(temp.path(), &workspace, SANDBOX_PATH, &trace, &input)
            .await
            .unwrap();
        assert!(record.passed());
        assert_eq!(record.output_tail, THREAD);
    }

    #[test]
    fn a_revision_stored_before_trees_loads_and_reports_unchanged() {
        let stored = json!({"commit": "a".repeat(40), "dirty": false});
        let revision: Revision = serde_json::from_value(stored.clone()).unwrap();
        assert!(revision.tree.is_empty());
        assert_eq!(serde_json::to_value(&revision).unwrap(), stored);
    }

    #[test]
    fn missing_toolchain_is_read_from_not_found_exits() {
        assert_eq!(
            missing_from_output(Some(127), "sh: 1: pytest: not found\n", "sh").as_deref(),
            Some("pytest")
        );
        assert_eq!(
            missing_from_output(Some(127), "bash: pytest: command not found", "bash").as_deref(),
            Some("pytest")
        );
        assert_eq!(
            missing_from_output(
                Some(1),
                "/usr/bin/python3: No module named pytest",
                "python3"
            )
            .as_deref(),
            Some("pytest")
        );
        assert_eq!(missing_from_output(Some(1), "1 failed", "npm"), None);
        assert_eq!(
            missing_from_output(Some(0), "No module named x", "npm"),
            None
        );
    }
}
