//! Source-side Git operations never execute repository hooks or source code.
use crate::error::{AppError, AppResult};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

pub(super) struct Checkout {
    directory: tempfile::TempDir,
    token: String,
}
impl Checkout {
    pub async fn empty(remote: &str) -> AppResult<Self> {
        let token = our_git_token()?;
        let checkout = Self {
            directory: tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?,
            token,
        };
        checkout
            .run(&["init", "--bare", "--quiet"], None, None)
            .await?;
        checkout
            .run(&["remote", "add", "origin", remote], None, None)
            .await?;
        Ok(checkout)
    }
    pub async fn fetch(remote: &str, base: &str, branch: &str) -> AppResult<Self> {
        let checkout = Self::empty(remote).await?;
        checkout
            .run(
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--depth=1000",
                    "origin",
                    &format!("+refs/heads/{base}:refs/heads/base"),
                    &format!("+refs/heads/{branch}:refs/heads/submission"),
                ],
                None,
                None,
            )
            .await?;
        Ok(checkout)
    }
    /// An untouched delivery thread has no branch yet; it is not a source error.
    pub async fn fetch_if_exists(
        remote: &str,
        base: &str,
        branch: &str,
    ) -> AppResult<Option<Self>> {
        let checkout = Self::empty(remote).await?;
        let reference = format!("refs/heads/{branch}");
        let refs = checkout
            .run(&["ls-remote", "--heads", "origin", &reference], None, None)
            .await?;
        if refs.is_empty() {
            return Ok(None);
        }
        checkout
            .run(
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--depth=1000",
                    "origin",
                    &format!("+refs/heads/{base}:refs/heads/base"),
                    &format!("+{reference}:refs/heads/submission"),
                ],
                None,
                None,
            )
            .await?;
        Ok(Some(checkout))
    }
    /// Fetch a listing's live branches together, sharing their base and Git objects.
    pub async fn fetch_branches(
        remote: &str,
        base: &str,
        branches: &[String],
    ) -> AppResult<(Self, Vec<String>)> {
        let checkout = Self::empty(remote).await?;
        let references: Vec<String> = branches
            .iter()
            .map(|branch| format!("refs/heads/{branch}"))
            .collect();
        let mut arguments = vec!["ls-remote", "--heads", "origin"];
        arguments.extend(references.iter().map(String::as_str));
        let advertised = checkout.run(&arguments, None, None).await?;
        let present: Vec<String> = references
            .into_iter()
            .filter(|reference| {
                advertised.lines().any(|line| {
                    line.split_once('\t')
                        .is_some_and(|(_, name)| name == reference)
                })
            })
            .collect();
        if present.is_empty() {
            return Ok((checkout, present));
        }
        let mut arguments = vec![
            "fetch".to_owned(),
            "--quiet".to_owned(),
            "--no-tags".to_owned(),
            "--depth=1000".to_owned(),
            "origin".to_owned(),
            format!("+refs/heads/{base}:refs/heads/base"),
        ];
        arguments.extend(
            present
                .iter()
                .map(|reference| format!("+{reference}:{reference}")),
        );
        checkout
            .run(
                &arguments.iter().map(String::as_str).collect::<Vec<_>>(),
                None,
                None,
            )
            .await?;
        Ok((checkout, present))
    }
    pub fn path(&self) -> &Path {
        self.directory.path()
    }
    pub async fn run(
        &self,
        args: &[&str],
        input: Option<&str>,
        date: Option<&str>,
    ) -> AppResult<String> {
        let mut command = hardened(self.path(), Some(&format!("Bearer {}", self.token)));
        command
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(date) = date {
            command
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date);
        }
        let mut child = command.spawn().map_err(|e| AppError::Internal(e.into()))?;
        if let Some(input) = input {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(input.as_bytes())
                .await
                .map_err(|e| AppError::Internal(e.into()))?;
        }
        let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .map_err(|_| {
                AppError::Unavailable(
                    "Our Git operation timed out; retry the same submission.".into(),
                )
            })?
            .map_err(|e| AppError::Internal(e.into()))?;
        if !output.status.success() {
            return Err(AppError::Conflict(
                "Our Git revision changed or could not be read. Refresh before retrying.".into(),
            ));
        }
        if output.stdout.len() > 1024 * 1024 {
            return Err(AppError::Invalid(
                "Source review exceeds 1 MiB. Review this commit in your Git client.".into(),
            ));
        }
        String::from_utf8(output.stdout)
            .map(|value| value.trim().to_owned())
            .map_err(|e| AppError::Internal(e.into()))
    }
}

/// Studio's Our Git credential (the merge token).
pub(super) fn our_git_token() -> AppResult<String> {
    let token = studio_core::env::var("STUDIO_OUR_GIT_MERGE_TOKEN")
        .map_err(|_| AppError::Unavailable("Our Git merge access is not configured.".into()))?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(AppError::Unavailable(
            "Invalid Our Git merge credential.".into(),
        ));
    }
    Ok(token)
}

/// A `git` command in `directory` that reads no user or system configuration,
/// runs no hooks, never prompts, follows no redirect, refuses the `file` and
/// `ext` transports, and sends `authorization` (when given) as an HTTP header,
/// so the credential is never in a URL, the repository config or the arguments.
pub(super) fn hardened(directory: &Path, authorization: Option<&str>) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "System Source")
        .env("GIT_AUTHOR_EMAIL", "source@localhost")
        .env("GIT_COMMITTER_NAME", "System Source")
        .env("GIT_COMMITTER_EMAIL", "source@localhost");
    if let Some(authorization) = authorization {
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.extraHeader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("Authorization: {authorization}"),
            );
    }
    command.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "credential.helper=",
        "-c",
        "http.followRedirects=false",
        "-c",
        "protocol.file.allow=never",
        "-c",
        "protocol.ext.allow=never",
    ]);
    command
}
