//! Checks-only validation of a prepared review checkout.
//!
//! This entry point never starts a coding session, writes code, or pushes. Its caller
//! must not dispatch it after review ends.
use super::*;

fn valid_head(head: &str) -> bool {
    matches!(head.len(), 40 | 64) && head.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Use the frozen checkout only if it is clean. Fetch and detach without moving a branch;
/// never reset or remove a person's files to make the checkout appear clean.
async fn prepare_checkout(directory: &Path, head: &str) -> anyhow::Result<()> {
    ensure!(valid_head(head), "Invalid review commit");
    let status = git(
        directory,
        &["status", "--porcelain", "--untracked-files=normal"],
    )
    .context("The review checkout could not be verified")?;
    ensure!(status.trim().is_empty(), "The review checkout is not clean");
    if verify_checkout(directory, head).is_ok() {
        return Ok(());
    }
    let commit = format!("{head}^{{commit}}");
    if git(directory, &["cat-file", "-e", &commit]).is_none() {
        git_step(directory, &["fetch", "--no-tags", "origin", head])
            .await
            .context("The requested review commit could not be fetched")?;
    }
    git_step(
        directory,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "checkout",
            "--detach",
            head,
        ],
    )
    .await
    .context("The requested review commit could not be checked out")?;
    verify_checkout(directory, head)
}

async fn git_step(directory: &Path, args: &[&str]) -> anyhow::Result<()> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), cmd.output())
        .await
        .context("Git timed out")??;
    ensure!(
        output.status.success(),
        "Git refused the checkout operation"
    );
    Ok(())
}

/// Verify exactly the revision Studio requested, including untracked files.
fn verify_checkout(directory: &Path, expected: &str) -> anyhow::Result<()> {
    ensure!(valid_head(expected), "Invalid review commit");
    let head = git(directory, &["rev-parse", "HEAD"])
        .context("The review checkout could not be verified")?;
    ensure!(
        head.trim().eq_ignore_ascii_case(expected),
        "The review checkout is not at the requested commit"
    );
    let status = git(
        directory,
        &["status", "--porcelain", "--untracked-files=normal"],
    )
    .context("The review checkout could not be verified")?;
    ensure!(status.trim().is_empty(), "The review checkout is not clean");
    Ok(())
}

/// Run the pinned contract only, returning the runtime-observed record for the
/// narrow completion operation; no model-authored validation fields are accepted.
async fn execute_review(
    status: &Value,
    attempt: &str,
    head: &str,
    replay: bool,
) -> Result<Value, &'static str> {
    if !scope::required(status) {
        return Err("freeze");
    }
    let receipt = scope::receipt(status).map_err(|_| "freeze")?;
    let (root, workspace) = crate::coding::sandbox_dirs();
    let command = scope::command(status, &[], Some(format!("verdict-refresh:{attempt}")))
        .map_err(|_| "freeze")?;
    let directory = command.directory.as_deref().ok_or("checkout")?;
    // An uncertain earlier attempt is never run a second time. Only a fully
    // recorded local result can be replayed to Studio under the same attempt.
    if replay {
        let prior = replay_record(&root, &command, head)?;
        scope::verify_freeze(&prior, receipt).map_err(|_| "freeze")?;
        let binding = crate::minion::binding()
            .map_err(|_| "unavailable")?
            .ok_or("unavailable")?;
        let mut report = serde_json::to_value(prior).map_err(|_| "unavailable")?;
        report["generation"] = json!(binding.generation);
        return Ok(report);
    }
    scope::snapshot(&root, status, &receipt["environment"]).map_err(|_| "freeze")?;
    prepare_checkout(directory, head)
        .await
        .map_err(|_| "checkout")?;
    let binding = crate::minion::binding()
        .map_err(|_| "unavailable")?
        .ok_or("unavailable")?;
    let trace = crate::coding::validation_trace(binding.thread_id, std::env::vars());
    let mut record = run_with_scope(
        &root,
        &workspace,
        SANDBOX_PATH,
        &trace,
        &command,
        Some(status),
    )
    .await
    .map_err(|_| "unavailable")?;
    record.environment["model"] = status["codingModel"].clone();
    record.environment["harness"] = status["codingAgent"].clone();
    store(&root, &record).map_err(|_| "unavailable")?;
    let mut report = serde_json::to_value(record).map_err(|_| "unavailable")?;
    report["generation"] = json!(binding.generation);
    Ok(report)
}

/// A resumed claim may return a completed local record, never start an uncertain
/// earlier command again. The record is written only after validation finishes.
fn require_recorded_replay(root: &Path, operation: &str, replay: bool) -> Result<(), &'static str> {
    if replay && load(root, operation).map_err(|_| "unavailable")?.is_none() {
        return Err("interrupted");
    }
    Ok(())
}

/// Reuse a complete record only when it names this command and clean head. This
/// path never invokes Git or the validation command.
fn replay_record(root: &Path, command: &Run, head: &str) -> Result<Record, &'static str> {
    require_recorded_replay(root, &command.operation_id, true)?;
    let prior = load(root, &command.operation_id)
        .map_err(|_| "unavailable")?
        .ok_or("interrupted")?;
    let key = command
        .directory
        .as_deref()
        .ok_or("unavailable")?
        .display()
        .to_string();
    let revision = prior.revisions.get(&key).ok_or("unavailable")?;
    if prior.operation_id != command.operation_id
        || prior.command != command.command
        || prior.environment["workingDirectory"] != key
        || revision.dirty
        || !revision.commit.eq_ignore_ascii_case(head)
    {
        return Err("unavailable");
    }
    if verdict_command(&prior.command) {
        scope::verify_replay(&prior).map_err(|_| "unavailable")?;
    }
    Ok(prior)
}

/// Only one worker in the sandbox may claim or execute at a time, including if
/// a second agent process starts under the same generation binding.
fn worker_lock(root: &Path) -> std::io::Result<Option<std::fs::File>> {
    std::fs::create_dir_all(root)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("verdict-refresh.lock"))?;
    if file.try_lock().is_err() {
        return Ok(None);
    }
    Ok(Some(file))
}

/// Poll only the thread's own bound queue outside a model turn. Studio authorizes each
/// claim and completion against this generation; no coding session is started.
pub fn start() {
    if !crate::minion::thread_minion() {
        return;
    }
    let spawn = std::thread::Builder::new().name("verdict-refresh".into()).spawn(|| {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        runtime.block_on(async {
            let Ok(Some(session)) = crate::minion::session() else { return };
            let Ok(client) = StudioClient::from_minion_session(&session) else { return };
            loop {
                let (root, _) = crate::coding::sandbox_dirs();
                match worker_lock(&root) {
                    Ok(Some(_lock)) => if let Err(error) = poll(&client).await {
                        tracing::warn!(failure = %format!("{error:#}"), "Verdict refresh could not be polled");
                    },
                    Ok(None) => {},
                    Err(error) => tracing::warn!(%error, "Verdict refresh lock is unavailable"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        });
    });
    if let Err(error) = spawn {
        tracing::warn!(%error, "Verdict refresh could not start");
    }
}

async fn poll(client: &StudioClient) -> anyhow::Result<()> {
    let claimed = client
        .execute("team.verdict_refresh.claim", json!({}))
        .await?;
    let job = &claimed["job"];
    if job.is_null() {
        return Ok(());
    }
    let submission = job["submissionId"]
        .as_str()
        .context("Missing refresh submission")?;
    let attempt = job["attemptId"]
        .as_str()
        .context("Missing refresh attempt")?;
    let head = job["head"].as_str().context("Missing refresh head")?;
    let result = execute_review(&claimed["status"], attempt, head, job["replay"] == true).await;
    let mut done = json!({"submissionId":submission,"attemptId":attempt});
    match result {
        Ok(record) => done["record"] = record,
        Err(reason) => done["failure"] = json!(reason),
    }
    client
        .execute("team.verdict_refresh.complete", done)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn repeated_review_claim_requires_a_saved_result_and_a_single_worker() {
        let root = tempfile::tempdir().unwrap();
        let first = worker_lock(root.path()).unwrap().unwrap();
        assert!(worker_lock(root.path()).unwrap().is_none());
        assert_eq!(
            require_recorded_replay(root.path(), "attempt", true),
            Err("interrupted")
        );
        assert_eq!(
            require_recorded_replay(root.path(), "attempt", false),
            Ok(())
        );
        let record = Record {
            operation_id: "attempt".into(),
            command: vec!["fixture".into()],
            exit_code: Some(0),
            missing_toolchain: None,
            revisions: BTreeMap::new(),
            environment: json!({}),
            verdict_payload: None,
            output_tail: String::new(),
            started_at: 1,
            finished_at: 2,
        };
        store(root.path(), &record).unwrap();
        assert_eq!(
            require_recorded_replay(root.path(), "attempt", true),
            Ok(())
        );
        drop(first);
        // Not `worker_lock`, which does not wait: a program another test starts at this
        // moment holds a copy of the released lock until it runs. A review check tries
        // again after ten seconds.
        let released = std::fs::File::open(root.path().join("verdict-refresh.lock")).unwrap();
        released.lock().unwrap();
    }

    #[tokio::test]
    async fn review_repeated_claim_does_not_execute_again() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let sentinel = workspace.path().join("would-run-again");
        let input = Run {
            operation_id: "saved-attempt".into(),
            command: vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("touch {}", sentinel.display()),
            ],
            directory: Some(workspace.path().to_owned()),
            frozen_contract_path: None,
        };
        let record = Record {
            operation_id: input.operation_id.clone(),
            command: input.command.clone(),
            exit_code: Some(0),
            missing_toolchain: None,
            revisions: BTreeMap::from([(
                workspace.path().display().to_string(),
                Revision {
                    commit: "abc".into(),
                    tree: "tree".into(),
                    dirty: false,
                },
            )]),
            environment: json!({"workingDirectory":workspace.path()}),
            verdict_payload: None,
            output_tail: "recorded".into(),
            started_at: 1,
            finished_at: 2,
        };
        store(root.path(), &record).unwrap();
        assert_eq!(
            replay_record(root.path(), &input, "abc")
                .unwrap()
                .output_tail,
            "recorded"
        );
        assert!(replay_record(root.path(), &input, "different").is_err());
        let replay = run_with_scope(
            root.path(),
            workspace.path(),
            SANDBOX_PATH,
            &[],
            &input,
            None,
        )
        .await
        .unwrap();
        assert_eq!(replay.output_tail, "recorded");
        assert!(
            !sentinel.exists(),
            "a repeated claim must not run its command again"
        );
    }

    #[tokio::test]
    async fn review_refuses_a_trusted_scope_run_without_a_verdict_on_both_replay_paths()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let head = "c".repeat(40);
        let pin = "a".repeat(64);
        let environment = json!({
            "workingDirectory":workspace.path(),"verdictTrusted":true,
            "verdictScope":pin,"verdictStoreSha256":"b".repeat(64)
        });
        let status = json!({
            "verdictMode":"enforce",
            "scopeBinding":{"scope":{"path":"task.md","contentSha256":pin},
                "verdictContract":{"project":"shop","source":"chief_request"}},
            "validationRuns":[{"operationId":format!("scope-freeze:{pin}"),
                "command":["/sandbox/.system-agent/bin/oss-verdict","freeze","--contract","/sandbox/knowledge/task.md"],
                "exitCode":0,"environment":environment}]
        });
        let input = scope::command(&status, &[], Some("verdict-refresh:saved".into()))?;
        for verdict_payload in [None, Some(json!({"verdicts":[],"reports":[]}))] {
            let record = Record {
                operation_id: input.operation_id.clone(),
                command: input.command.clone(),
                exit_code: Some(0),
                missing_toolchain: None,
                revisions: BTreeMap::from([(
                    workspace.path().display().to_string(),
                    Revision {
                        commit: head.clone(),
                        tree: "d".repeat(40),
                        dirty: false,
                    },
                )]),
                environment: environment.clone(),
                verdict_payload,
                output_tail: "recorded".into(),
                started_at: 1,
                finished_at: 2,
            };
            store(root.path(), &record)?;
            let path = record_path(root.path(), &input.operation_id);
            let saved = std::fs::read(&path)?;
            let replay = replay_record(root.path(), &input, &head);
            let cached = run_with_scope(
                root.path(),
                workspace.path(),
                SANDBOX_PATH,
                &[],
                &input,
                Some(&status),
            )
            .await;
            // Even a failed execution would replace the stored result.
            assert_eq!(std::fs::read(path)?, saved);
            assert!(replay.is_err(), "review replay accepted an empty judgment");
            assert!(cached.is_err(), "cached run accepted an empty judgment");
        }
        Ok(())
    }

    #[tokio::test]
    async fn review_preparation_detaches_without_moving_the_branch_or_discarding_changes() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .output()
                .unwrap()
        };
        assert!(
            git(&["init", "-q", "--initial-branch=main"])
                .status
                .success()
        );
        std::fs::write(repo.path().join("tracked"), "one").unwrap();
        assert!(git(&["add", "tracked"]).status.success());
        assert!(git(&["commit", "-qm", "first"]).status.success());
        let first = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();
        std::fs::write(repo.path().join("tracked"), "two").unwrap();
        assert!(git(&["commit", "-qam", "second"]).status.success());
        let second = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();
        prepare_checkout(repo.path(), first.trim()).await.unwrap();
        assert_eq!(
            String::from_utf8(git(&["rev-parse", "main"]).stdout)
                .unwrap()
                .trim(),
            second.trim()
        );
        assert!(verify_checkout(repo.path(), first.trim()).is_ok());
        std::fs::write(repo.path().join("tracked"), "local work").unwrap();
        assert!(prepare_checkout(repo.path(), second.trim()).await.is_err());
        assert_eq!(
            std::fs::read_to_string(repo.path().join("tracked")).unwrap(),
            "local work"
        );
    }

    #[test]
    fn review_checkout_requires_the_requested_clean_commit() {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        std::fs::write(repo.path().join("tracked"), "one").unwrap();
        assert!(git(&["add", "tracked"]).status.success());
        assert!(git(&["commit", "-qm", "fixture"]).status.success());
        let head = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout).unwrap();
        assert!(verify_checkout(repo.path(), head.trim()).is_ok());
        assert!(verify_checkout(repo.path(), &"0".repeat(40)).is_err());
        std::fs::write(repo.path().join("untracked"), "change").unwrap();
        assert!(verify_checkout(repo.path(), head.trim()).is_err());
    }
}
