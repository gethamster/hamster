//! Git bundles of exact commits for a snapshot build sandbox that holds no
//! source credential. Studio fetches each commit with its own credential (one
//! commit deep, so a bundle holds no history) into a temporary bare repository
//! and writes a bundle with `refs/commit/<commit>` for each commit. The sandbox
//! lists each commit as shallow and fetches from the bundle, so the commit IDs
//! (and so the recorded sources and fingerprints) are the same as a clone's.
use super::git::hardened;
use crate::error::{AppError, AppResult};
use std::{path::Path, path::PathBuf, process::Stdio, time::Duration};

/// The largest bundle Studio serves.
pub(crate) const MAX_BUNDLE: u64 = 4 * 1024 * 1024 * 1024;
/// The longest one git step (a fetch or the bundle) may take.
const STEP: Duration = Duration::from_secs(10 * 60);

/// The longest a read-only file check may take.
const FILE_CHECK: Duration = Duration::from_secs(60);

/// What a bundle holds.
pub(crate) enum Want<'a> {
    /// The commit at the tip of a branch.
    Branch(&'a str),
    /// These commits; one that cannot be fetched is left out.
    Commits(&'a [String]),
}

/// A bundle file. The temporary directory (and the file) is removed on drop.
pub(crate) struct Bundle {
    directory: tempfile::TempDir,
    /// The commits in the bundle, each as `refs/commit/<commit>`.
    pub commits: Vec<String>,
    pub size: u64,
}

impl Bundle {
    pub(crate) fn path(&self) -> PathBuf {
        self.directory.path().join("source.bundle")
    }
}

/// Fetches `want` from `remote` (sending `authorization` as the HTTP
/// `Authorization` header) and bundles it.
pub(crate) async fn create(
    remote: &str,
    authorization: Option<&str>,
    want: Want<'_>,
) -> AppResult<Bundle> {
    let directory = tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?;
    let repository = directory.path().join("repository");
    std::fs::create_dir(&repository).map_err(|e| AppError::Internal(e.into()))?;
    git(&repository, None, &["init", "--bare", "--quiet"]).await?;
    let mut commits = Vec::new();
    match want {
        Want::Branch(branch) => {
            git(
                &repository,
                authorization,
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--depth=1",
                    remote,
                    &format!("+refs/heads/{branch}:refs/heads/tip"),
                ],
            )
            .await?;
            let commit = git(
                &repository,
                None,
                &["rev-parse", "--verify", "refs/heads/tip^{commit}"],
            )
            .await?;
            git(
                &repository,
                None,
                &["update-ref", &format!("refs/commit/{commit}"), &commit],
            )
            .await?;
            commits.push(commit);
        }
        Want::Commits(wanted) => {
            let mut branches = false;
            for commit in wanted {
                let reference = format!("refs/commit/{commit}");
                let fetched = git(
                    &repository,
                    authorization,
                    &[
                        "fetch",
                        "--quiet",
                        "--no-tags",
                        "--depth=1",
                        remote,
                        &format!("+{commit}:{reference}"),
                    ],
                )
                .await
                .is_ok();
                // A remote that refuses a fetch by commit: its branches (no
                // tags), once, with the commit among them.
                if !fetched && !branches {
                    branches = true;
                    let _ = git(
                        &repository,
                        authorization,
                        &[
                            "fetch",
                            "--quiet",
                            "--no-tags",
                            remote,
                            "+refs/heads/*:refs/heads/*",
                        ],
                    )
                    .await;
                }
                if fetched
                    || git(
                        &repository,
                        None,
                        &["update-ref", &reference, &format!("{commit}^{{commit}}")],
                    )
                    .await
                    .is_ok()
                {
                    commits.push(commit.clone());
                }
            }
        }
    }
    if commits.is_empty() {
        return Err(AppError::NotFound);
    }
    let path = directory.path().join("source.bundle");
    let path_arg = path.to_string_lossy().into_owned();
    let references: Vec<String> = commits.iter().map(|c| format!("refs/commit/{c}")).collect();
    let mut args = vec!["bundle", "create", "--quiet", path_arg.as_str()];
    args.extend(references.iter().map(String::as_str));
    git(&repository, None, &args).await?;
    let size = std::fs::metadata(&path)
        .map_err(|e| AppError::Internal(e.into()))?
        .len();
    if size > MAX_BUNDLE {
        return Err(AppError::Invalid(
            "The repository is larger than a snapshot build can take.".into(),
        ));
    }
    Ok(Bundle {
        directory,
        commits,
        size,
    })
}

/// Whether `path` exists in `commit`, the tip of `branch` on `remote`: reads
/// the tip one commit deep into a temporary bare repository (no checkout, no
/// hooks) and lists the path in its tree. Read-only; fails when the branch tip
/// is no longer `commit`, so a caller retries instead of trusting a stale answer.
pub(crate) async fn has_file(
    remote: &str,
    authorization: Option<&str>,
    branch: &str,
    commit: &str,
    path: &str,
) -> AppResult<bool> {
    tokio::time::timeout(FILE_CHECK, async {
        let directory = tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?;
        let repository = directory.path();
        git(repository, None, &["init", "--bare", "--quiet"]).await?;
        git(
            repository,
            authorization,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--depth=1",
                remote,
                &format!("+refs/heads/{branch}:refs/heads/tip"),
            ],
        )
        .await?;
        let fetched = git(
            repository,
            None,
            &["rev-parse", "--verify", "refs/heads/tip^{commit}"],
        )
        .await?;
        if !fetched.eq_ignore_ascii_case(commit) {
            return Err(AppError::Unavailable(
                "The branch moved while Studio read it.".into(),
            ));
        }
        let listed = git(
            repository,
            None,
            &["ls-tree", "--name-only", &fetched, "--", path],
        )
        .await?;
        Ok(listed == path)
    })
    .await
    .map_err(|_| AppError::Unavailable("Reading the source timed out.".into()))?
}

/// Runs one hardened git step and returns its trimmed stdout (at most 64 KiB).
async fn git(repository: &Path, authorization: Option<&str>, args: &[&str]) -> AppResult<String> {
    let mut command = hardened(repository, authorization);
    // The round-trip tests fetch from a local fixture repository.
    #[cfg(test)]
    command.args(["-c", "protocol.file.allow=always"]);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn().map_err(|e| AppError::Internal(e.into()))?;
    let output = tokio::time::timeout(STEP, child.wait_with_output())
        .await
        .map_err(|_| AppError::Unavailable("Fetching the source timed out.".into()))?
        .map_err(|e| AppError::Internal(e.into()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::warn!(
            step = args.first().copied().unwrap_or_default(),
            stderr = %stderr.chars().take(500).collect::<String>(),
            "snapshot source git step failed"
        );
        return Err(AppError::Unavailable(
            "Studio could not fetch the source.".into(),
        ));
    }
    let stdout = &output.stdout[..output.stdout.len().min(64 * 1024)];
    Ok(String::from_utf8_lossy(stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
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
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// What the build sandbox does with a bundle (`CLONE`): the commit is
    /// shallow, the bundle's ref is fetched and checked out.
    fn clone(bundle: &Path, commit: &str, into: &Path) -> String {
        run(
            into.parent().unwrap(),
            &["init", "--quiet", into.to_str().unwrap()],
        );
        std::fs::write(into.join(".git/shallow"), format!("{commit}\n")).unwrap();
        run(
            into,
            &[
                "fetch",
                "--quiet",
                bundle.to_str().unwrap(),
                "+refs/commit/*:refs/commit/*",
            ],
        );
        run(
            into,
            &[
                "-c",
                "advice.detachedHead=false",
                "checkout",
                "--quiet",
                commit,
            ],
        );
        run(into, &["rev-parse", "HEAD"])
    }

    #[tokio::test]
    async fn a_file_check_reads_the_tip_and_fails_closed() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        std::fs::create_dir_all(source.join(".system")).unwrap();
        run(&source, &["init", "--quiet"]);
        std::fs::write(source.join("file"), "1").unwrap();
        run(&source, &["add", "file"]);
        run(&source, &["commit", "--quiet", "-m", "first"]);
        let without = run(&source, &["rev-parse", "HEAD"]);
        let remote = format!("file://{}", source.display());
        let recipe = ".system/sandbox.Dockerfile";
        assert!(
            !has_file(&remote, None, "main", &without, recipe)
                .await
                .unwrap()
        );
        std::fs::write(source.join(recipe), "FROM scratch").unwrap();
        run(&source, &["add", recipe]);
        run(&source, &["commit", "--quiet", "-m", "recipe"]);
        let with = run(&source, &["rev-parse", "HEAD"]);
        assert!(
            has_file(&remote, None, "main", &with, recipe)
                .await
                .unwrap()
        );
        // A stale commit, a missing branch and a missing remote are errors.
        assert!(
            has_file(&remote, None, "main", &without, recipe)
                .await
                .is_err()
        );
        assert!(
            has_file(&remote, None, "gone", &with, recipe)
                .await
                .is_err()
        );
        let missing = format!("file://{}", fixture.path().join("none").display());
        assert!(
            has_file(&missing, None, "main", &with, recipe)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_bundle_keeps_the_commit_ids_without_history() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        std::fs::create_dir(&source).unwrap();
        run(&source, &["init", "--quiet"]);
        let mut commits = Vec::new();
        for n in 1..=3 {
            std::fs::write(source.join("file"), n.to_string()).unwrap();
            run(&source, &["add", "file"]);
            run(
                &source,
                &["commit", "--quiet", "-m", &format!("commit {n}")],
            );
            commits.push(run(&source, &["rev-parse", "HEAD"]));
        }
        let remote = format!("file://{}", source.display());

        // The branch tip.
        let tip = create(&remote, None, Want::Branch("main")).await.unwrap();
        assert_eq!(tip.commits, [commits[2].clone()]);
        let out = fixture.path().join("tip");
        assert_eq!(clone(&tip.path(), &commits[2], &out), commits[2]);
        assert_eq!(std::fs::read_to_string(out.join("file")).unwrap(), "3");
        assert_eq!(run(&out, &["rev-list", "--count", "HEAD"]), "1");

        // Exact commits; an unknown one is left out.
        let unknown = "0".repeat(40);
        let wanted = [commits[0].clone(), unknown];
        let exact = create(&remote, None, Want::Commits(&wanted)).await.unwrap();
        assert_eq!(exact.commits, [commits[0].clone()]);
        let out = fixture.path().join("exact");
        assert_eq!(clone(&exact.path(), &commits[0], &out), commits[0]);
        assert_eq!(std::fs::read_to_string(out.join("file")).unwrap(), "1");

        // Nothing fetched: no bundle.
        let none = ["f".repeat(40)];
        assert!(matches!(
            create(&remote, None, Want::Commits(&none)).await,
            Err(AppError::NotFound)
        ));
    }
}
