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

/// Run only the already-frozen task contract through the normal authenticated validation
/// channel. An absent or changed freeze is refused by `scope::command` / `execute`.
pub(crate) async fn execute_review(
    client: StudioClient,
    operation_id: String,
    head: &str,
) -> anyhow::Result<Value> {
    let status = client.execute("team.get", json!({})).await?;
    ensure!(
        scope::required(&status),
        "The original Verdict contract is unavailable or Verdict is off"
    );
    // Do not permit the command builder's pre-freeze fallback in a review run.
    scope::receipt(&status)?;
    let command = scope::command(&status, &[], Some(operation_id))?;
    let directory = command
        .directory
        .as_deref()
        .context("The frozen checkout is unavailable")?;
    prepare_checkout(directory, head).await?;
    execute(client, command).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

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
