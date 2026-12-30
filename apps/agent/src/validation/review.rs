//! Checks-only validation of a prepared review checkout.
//!
//! This entry point never starts a coding session, writes code, or pushes. Its caller
//! must not dispatch it after review ends.
use super::*;

fn valid_head(head: &str) -> bool {
    matches!(head.len(), 40 | 64) && head.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Why the commit to check could not be made ready. Studio turns the code into words for a
/// person. Git's own words stay here: they can hold an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// Files in the checkout were never committed. They can be the only copy.
    ChangedFiles,
    /// The repository refused the fetch, or Studio refused this sandbox its credential.
    Access,
    /// The sandbox holds no credential for the repository, as before its owner attached one.
    Credential,
    /// The commit did not arrive: no answer, a timeout, or a commit the repository lacks.
    Fetch,
    /// A Git command in the checkout failed.
    Git,
}

impl Cause {
    fn code(self) -> &'static str {
        match self {
            Self::ChangedFiles => "changed_files",
            Self::Access => "access",
            Self::Credential => "credential",
            Self::Fetch => "fetch",
            Self::Git => "git",
        }
    }
}

/// Why a check gave no result: the `reason` Studio knows and, for a checkout, its cause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Failure {
    reason: &'static str,
    cause: Option<Cause>,
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            cause: None,
        }
    }
}

impl From<Cause> for Failure {
    fn from(cause: Cause) -> Self {
        Self {
            reason: "checkout",
            cause: Some(cause),
        }
    }
}

const FETCH_TRIES: u32 = 3;
const FETCH_PAUSE: Duration = Duration::from_secs(2);

/// Use the frozen checkout only if it is clean. Fetch and detach without moving a branch;
/// never reset, overwrite or remove a person's files to make the checkout appear clean.
async fn prepare_checkout(directory: &Path, head: &str) -> Result<(), Cause> {
    if !valid_head(head) {
        return Err(Cause::Git);
    }
    ensure_clean(directory)?;
    if at_commit(directory, head)? {
        return Ok(());
    }
    let commit = format!("{head}^{{commit}}");
    if git(directory, &["cat-file", "-e", &commit]).is_none() {
        fetch(directory, head).await?;
    }
    // Without `--no-overwrite-ignore` Git replaces an ignored file the commit also has.
    git_step(
        directory,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "checkout",
            "--no-overwrite-ignore",
            "--detach",
            head,
        ],
    )
    .await
    .map_err(|said| {
        if said.contains("would be overwritten") {
            Cause::ChangedFiles
        } else {
            Cause::Git
        }
    })?;
    verify_checkout(directory, head)
}

/// Fetch one commit. Only a refusal is final at once: a repository may give no answer for a
/// moment, and a sandbox that just woke may get its credential a moment later.
async fn fetch(directory: &Path, head: &str) -> Result<(), Cause> {
    let mut attempt = 1;
    loop {
        let Err(said) = git_step(directory, &["fetch", "--no-tags", "origin", head]).await else {
            return Ok(());
        };
        let cause = fetch_cause(&said);
        if cause == Cause::Access || attempt == FETCH_TRIES {
            return Err(cause);
        }
        attempt += 1;
        tokio::time::sleep(FETCH_PAUSE).await;
    }
}

/// Why a fetch failed, from what Git and its credential helper wrote.
fn fetch_cause(said: &str) -> Cause {
    use crate::source_checkout::{CREDENTIAL_ABSENT, CREDENTIAL_UNANSWERED};
    let any = |signs: &[&str]| signs.iter().any(|sign| said.contains(sign));
    if any(&[CREDENTIAL_UNANSWERED]) {
        Cause::Fetch
    } else if any(&[CREDENTIAL_ABSENT]) {
        Cause::Credential
    } else if any(&[
        "told us to quit",
        "Authentication failed",
        "could not read Username",
        "could not read Password",
        "returned error: 401",
        "returned error: 403",
    ]) {
        Cause::Access
    } else {
        Cause::Fetch
    }
}

/// Run one Git command. A failure carries what Git wrote, only to find its cause.
async fn git_step(directory: &Path, args: &[&str]) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(directory)
        .args(args)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(60), cmd.output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => Err(String::from_utf8_lossy(&output.stderr).into_owned()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("timed out".into()),
    }
}

/// Nothing in the checkout is uncommitted, untracked files included.
fn ensure_clean(directory: &Path) -> Result<(), Cause> {
    let status = git(
        directory,
        &["status", "--porcelain", "--untracked-files=normal"],
    )
    .ok_or(Cause::Git)?;
    if status.trim().is_empty() {
        Ok(())
    } else {
        Err(Cause::ChangedFiles)
    }
}

fn at_commit(directory: &Path, expected: &str) -> Result<bool, Cause> {
    let head = git(directory, &["rev-parse", "HEAD"]).ok_or(Cause::Git)?;
    Ok(head.trim().eq_ignore_ascii_case(expected))
}

/// Verify exactly the revision Studio requested, including untracked files.
fn verify_checkout(directory: &Path, expected: &str) -> Result<(), Cause> {
    if !valid_head(expected) || !at_commit(directory, expected)? {
        return Err(Cause::Git);
    }
    ensure_clean(directory)
}

/// The branch the coding session left the checkout on.
fn current_branch(directory: &Path) -> Option<String> {
    git(directory, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map(|branch| branch.trim().to_owned())
        .filter(|branch| !branch.is_empty())
}

/// Give the checkout its branch back after a check, so work that starts again on this thread
/// can commit and push as before. A checkout that something moved or changed meanwhile stays
/// as it is.
async fn put_back(directory: &Path, branch: Option<&str>, head: &str) {
    let Some(branch) = branch else { return };
    if current_branch(directory).is_some() || verify_checkout(directory, head).is_err() {
        return;
    }
    let switched = git_step(
        directory,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "switch",
            "--no-overwrite-ignore",
            "--no-guess",
            branch,
        ],
    )
    .await;
    if switched.is_err() {
        tracing::warn!("The checkout stays on the checked commit after a Verdict check");
    }
}

/// Run the pinned contract only, returning the runtime-observed record for the
/// narrow completion operation; no model-authored validation fields are accepted.
async fn execute_review(
    status: &Value,
    attempt: &str,
    head: &str,
    replay: bool,
) -> Result<Value, Failure> {
    if !scope::required(status) {
        return Err("freeze".into());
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
    let branch = current_branch(directory);
    let report = check_commit(&root, &workspace, &command, status, directory, head).await;
    put_back(directory, branch.as_deref(), head).await;
    report
}

/// Bring the checkout to `head`, run the frozen contract there and save the record.
async fn check_commit(
    root: &Path,
    workspace: &Path,
    command: &Run,
    status: &Value,
    directory: &Path,
    head: &str,
) -> Result<Value, Failure> {
    prepare_checkout(directory, head).await?;
    let binding = crate::minion::binding()
        .map_err(|_| "unavailable")?
        .ok_or("unavailable")?;
    let trace = crate::coding::validation_trace(binding.thread_id, std::env::vars());
    let mut record = run_with_scope(root, workspace, SANDBOX_PATH, &trace, command, Some(status))
        .await
        .map_err(|_| "unavailable")?;
    record.environment["model"] = status["codingModel"].clone();
    record.environment["harness"] = status["codingAgent"].clone();
    store(root, &record).map_err(|_| "unavailable")?;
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
        Err(failure) => {
            let cause = failure.cause.map(Cause::code);
            tracing::warn!(
                reason = failure.reason,
                cause,
                "A Verdict check gave no result"
            );
            done["failure"] = json!(failure.reason);
            if let Some(cause) = cause {
                done["cause"] = json!(cause);
            }
        }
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
        // `worker_lock` does not wait. A review check tries again after ten seconds.
        crate::test_locks::wait_until_free(&root.path().join("verdict-refresh.lock"));
        assert!(worker_lock(root.path()).unwrap().is_some());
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

    /// A checkout as a coding session leaves it: on its branch, with one commit pushed to
    /// `origin`, which then moves on to a merge the checkout has never seen.
    struct Slept {
        root: tempfile::TempDir,
        merge: String,
    }

    impl Slept {
        fn new() -> Self {
            let slept = Self {
                root: tempfile::tempdir().unwrap(),
                merge: String::new(),
            };
            let origin = slept.root.path().join("origin");
            std::fs::create_dir(&origin).unwrap();
            run(&origin, &["init", "-q", "--initial-branch=main"]);
            std::fs::write(origin.join("kept"), "one").unwrap();
            std::fs::write(origin.join(".gitignore"), "local.env\n").unwrap();
            run(&origin, &["add", "."]);
            run(&origin, &["commit", "-qm", "first"]);
            run(&origin, &["branch", "work"]);
            run(
                slept.root.path(),
                &["clone", "-q", "--branch", "work", "origin", "checkout"],
            );
            std::fs::write(origin.join("local.env"), "from main").unwrap();
            run(&origin, &["add", "-f", "local.env"]);
            run(&origin, &["commit", "-qm", "main moved"]);
            run(&origin, &["checkout", "-q", "work"]);
            run(
                &origin,
                &["merge", "-q", "--no-ff", "-m", "Merge main", "main"],
            );
            let merge = run(&origin, &["rev-parse", "HEAD"]);
            Self { merge, ..slept }
        }

        fn checkout(&self) -> PathBuf {
            self.root.path().join("checkout")
        }
    }

    fn run(directory: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[tokio::test]
    async fn review_after_sleep_fetches_the_merge_and_gives_the_branch_back() {
        let slept = Slept::new();
        let checkout = slept.checkout();
        let before = run(&checkout, &["rev-parse", "work"]);
        let branch = current_branch(&checkout);
        assert_eq!(branch.as_deref(), Some("work"));
        assert_eq!(prepare_checkout(&checkout, &slept.merge).await, Ok(()));
        assert_eq!(run(&checkout, &["rev-parse", "HEAD"]), slept.merge);

        // Something a check or a person left there keeps the checkout where it is.
        std::fs::write(checkout.join("note"), "only copy").unwrap();
        put_back(&checkout, branch.as_deref(), &slept.merge).await;
        assert_eq!(current_branch(&checkout), None);
        assert_eq!(
            std::fs::read_to_string(checkout.join("note")).unwrap(),
            "only copy"
        );
        std::fs::remove_file(checkout.join("note")).unwrap();

        put_back(&checkout, branch.as_deref(), &slept.merge).await;
        assert_eq!(current_branch(&checkout).as_deref(), Some("work"));
        assert_eq!(run(&checkout, &["rev-parse", "HEAD"]), before);
    }

    #[tokio::test]
    async fn review_after_sleep_names_files_nobody_committed_and_keeps_them() {
        let slept = Slept::new();
        let checkout = slept.checkout();
        let asleep = run(&checkout, &["rev-parse", "HEAD"]);
        // Git ignores this file here, and the merge has one of the same name.
        std::fs::write(checkout.join("local.env"), "only copy").unwrap();
        assert_eq!(
            prepare_checkout(&checkout, &slept.merge).await,
            Err(Cause::ChangedFiles)
        );
        std::fs::write(checkout.join("note"), "only copy").unwrap();
        assert_eq!(
            prepare_checkout(&checkout, &slept.merge).await,
            Err(Cause::ChangedFiles)
        );
        for name in ["local.env", "note"] {
            assert_eq!(
                std::fs::read_to_string(checkout.join(name)).unwrap(),
                "only copy"
            );
        }
        assert_eq!(run(&checkout, &["rev-parse", "HEAD"]), asleep);
    }

    /// The state behind the repeated failures: the merge is on a repository that asks for a
    /// credential, and the helper answers as `source_checkout::credential` does when Studio
    /// refuses this sandbox.
    #[tokio::test]
    async fn review_after_sleep_names_refused_access_and_an_absent_repository() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let slept = Slept::new();
        let checkout = slept.checkout();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 8192];
                let _ = stream.read(&mut request).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let remote = format!("http://{address}/team/repo.git");
        run(&checkout, &["remote", "set-url", "origin", &remote]);
        run(
            &checkout,
            &["config", "credential.helper", "!echo quit=1; :"],
        );
        assert_eq!(
            prepare_checkout(&checkout, &slept.merge).await,
            Err(Cause::Access)
        );
        server.abort();
        let _ = server.await;
        assert_eq!(
            prepare_checkout(&checkout, &slept.merge).await,
            Err(Cause::Fetch)
        );
        assert_eq!(
            prepare_checkout(slept.root.path(), &slept.merge).await,
            Err(Cause::Git)
        );
        let quit = "fatal: credential helper '!helper' told us to quit";
        for (helper, cause) in [
            (crate::source_checkout::CREDENTIAL_REFUSED, Cause::Access),
            (crate::source_checkout::CREDENTIAL_ABSENT, Cause::Credential),
            (crate::source_checkout::CREDENTIAL_UNANSWERED, Cause::Fetch),
        ] {
            assert_eq!(fetch_cause(&format!("{helper}\n{quit}")), cause);
        }
        let failure = Failure::from(Cause::Access);
        assert_eq!(
            (failure.reason, failure.cause.map(Cause::code)),
            ("checkout", Some("access"))
        );
    }
}
