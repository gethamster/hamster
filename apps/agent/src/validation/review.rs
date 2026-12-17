//! Checks-only validation of a prepared review checkout.
//!
//! This entry point never starts a coding session or modifies Git. Its caller must
//! prepare the checkout and must not dispatch it after review ends.
use super::*;

/// Verify exactly the revision Studio requested, including untracked files.
fn verify_checkout(directory: &Path, expected: &str) -> anyhow::Result<()> {
    ensure!(
        matches!(expected.len(), 40 | 64) && expected.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid review commit"
    );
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
    verify_checkout(directory, head)?;
    execute(client, command).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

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
