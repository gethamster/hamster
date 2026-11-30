//! Source-side Git operations never execute repository hooks or source code.
use crate::error::{AppError, AppResult};
use std::{collections::HashMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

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
            .fetch_refs(&[
                &format!("+refs/heads/{base}:refs/heads/base"),
                &format!("+refs/heads/{branch}:refs/heads/submission"),
            ])
            .await?;
        Ok(checkout)
    }

    /// Only `commits`, without their history or file contents: what `merge-tree` needs when
    /// the merge base is known. A file it reads is fetched when it reads it.
    pub async fn fetch_commits(remote: &str, commits: &[&str]) -> AppResult<Self> {
        let checkout = Self::empty(remote).await?;
        checkout
            .fetch_with(&["--depth=1", "--filter=blob:none"], commits)
            .await?;
        Ok(checkout)
    }

    async fn fetch_refs(&self, refspecs: &[&str]) -> AppResult<()> {
        self.fetch_with(&["--depth=1000"], refspecs).await
    }

    /// Fetch `refspecs` from origin. Our Git that can't be reached for a moment (a 5xx, a
    /// dropped connection) is tried twice more before the read reports it unavailable.
    async fn fetch_with(&self, options: &[&str], refspecs: &[&str]) -> AppResult<()> {
        let mut args = vec!["fetch", "--quiet", "--no-tags"];
        args.extend_from_slice(options);
        args.push("origin");
        args.extend_from_slice(refspecs);
        let mut wait = Duration::from_millis(500);
        for attempt in 1..=FETCH_ATTEMPTS {
            match self.run(&args, None, None).await {
                Err(AppError::Unavailable(_)) if attempt < FETCH_ATTEMPTS => {
                    tokio::time::sleep(wait).await;
                    wait *= 4;
                }
                outcome => return outcome.map(|_| ()),
            }
        }
        unreachable!("the last attempt returns")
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
            .fetch_refs(&[
                &format!("+refs/heads/{base}:refs/heads/base"),
                &format!("+{reference}:refs/heads/submission"),
            ])
            .await?;
        Ok(Some(checkout))
    }
    /// The commits `branches` point at on `remote`, by branch name, read with `ls-remote`,
    /// which downloads no objects. A branch that does not exist is absent.
    /// It runs one `git` process in an empty directory: `ls-remote` needs no repository.
    pub async fn heads(remote: &str, branches: &[&str]) -> AppResult<HashMap<String, String>> {
        let checkout = Self {
            directory: tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?,
            token: our_git_token()?,
        };
        let references: Vec<String> = branches
            .iter()
            .map(|branch| format!("refs/heads/{branch}"))
            .collect();
        let mut args = vec!["ls-remote", "--heads", "--", remote];
        args.extend(references.iter().map(String::as_str));
        let listed = checkout.run(&args, None, None).await?;
        Ok(listed
            .lines()
            .filter_map(|line| {
                let (sha, reference) = line.split_once('\t')?;
                Some((
                    reference.strip_prefix("refs/heads/")?.to_owned(),
                    sha.to_owned(),
                ))
            })
            .collect())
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
        match self.exit(args, input, date).await? {
            (0, output) => Ok(output),
            _ => Err(AppError::Conflict(
                "Our Git revision changed or could not be read. Refresh before retrying.".into(),
            )),
        }
    }

    /// Run `git` and return its exit code with its output, for commands such as
    /// `merge-tree` whose non-zero result is an answer rather than a failure.
    pub async fn exit(
        &self,
        args: &[&str],
        input: Option<&str>,
        date: Option<&str>,
    ) -> AppResult<(i32, String)> {
        let mut command = hardened(self.path(), Some(&format!("Bearer {}", self.token)));
        command
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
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
        let code = output.status.code().unwrap_or(-1);
        if code != 0 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let command = args.first().copied().unwrap_or_default();
            // Git's own words, so a failure says which step failed and why. The credential is
            // sent as a header from the environment, so it is never in this text.
            let said = stderr
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default();
            let said: String = said.chars().take(300).collect();
            if unreachable_remote(command, &stderr) {
                tracing::warn!(command, code, stderr = %said, "Our Git could not be reached");
                return Err(AppError::Unavailable(
                    "Our Git can't be reached right now. Try again in a minute.".into(),
                ));
            }
            if !said.is_empty() {
                tracing::debug!(command, code, stderr = %said, "A Git step answered no");
            }
        }
        if code != 0 {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            return Ok((code, text));
        }
        String::from_utf8(output.stdout)
            .map(|value| (0, value.trim().to_owned()))
            .map_err(|e| AppError::Internal(e.into()))
    }
}

impl Checkout {
    /// Run `git` and read at most `budget` bytes of what it writes, with whether it wrote
    /// more. Git is stopped once the budget is read, so a large patch costs no more than the
    /// budget. Output that is not UTF-8 is read with replacement characters.
    pub async fn read_bounded(&self, args: &[&str], budget: usize) -> AppResult<(String, bool)> {
        let mut command = hardened(self.path(), Some(&format!("Bearer {}", self.token)));
        command
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().map_err(|e| AppError::Internal(e.into()))?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let limit = u64::try_from(budget).unwrap_or(u64::MAX).saturating_add(1);
        let read = async {
            let mut bytes = Vec::new();
            (&mut stdout).take(limit).read_to_end(&mut bytes).await?;
            let cut = bytes.len() > budget;
            if cut {
                bytes.truncate(budget);
                drop(stdout);
                child.kill().await?;
                return Ok::<_, std::io::Error>((bytes, true, true));
            }
            let status = child.wait().await?;
            Ok((bytes, false, status.success()))
        };
        let (bytes, cut, success) = tokio::time::timeout(Duration::from_secs(60), read)
            .await
            .map_err(|_| {
                AppError::Unavailable("Our Git operation timed out; retry the same read.".into())
            })?
            .map_err(|e| AppError::Internal(e.into()))?;
        if !success {
            return Err(AppError::Conflict(
                "Our Git revision changed or could not be read. Refresh before retrying.".into(),
            ));
        }
        Ok((String::from_utf8_lossy(&bytes).into_owned(), cut))
    }

    /// A patch from `git <args>` as a review shows it: whole when it fits the budget, else
    /// its whole files that fit and a note for each of `paths` whose diff is too large to show.
    pub async fn patch(&self, args: &[&str], paths: &[&str]) -> AppResult<String> {
        let (read, cut) = self
            .read_bounded(args, super::patch_budget::PATCH_BUDGET)
            .await?;
        Ok(super::patch_budget::shown(&read, cut, paths)
            .trim()
            .to_owned())
    }

    /// A NUL-separated listing from `git <args>`, such as per-file counts: its whole entries
    /// within the budget.
    pub async fn listing(&self, args: &[&str]) -> AppResult<String> {
        let (read, cut) = self
            .read_bounded(args, super::patch_budget::STATS_BUDGET)
            .await?;
        Ok(super::patch_budget::whole_entries(&read, cut).to_owned())
    }
}

/// How many times a fetch is tried before Our Git is reported unavailable.
const FETCH_ATTEMPTS: u32 = 3;

/// Whether a failed `command` failed to reach Our Git rather than answering: a 5xx, a dropped
/// or refused connection, or a timeout. A refused push lease or a missing ref is an answer.
fn unreachable_remote(command: &str, stderr: &str) -> bool {
    if !matches!(command, "fetch" | "ls-remote" | "push") {
        return false;
    }
    let stderr = stderr.to_ascii_lowercase();
    [
        "the requested url returned error: 5",
        "unable to access",
        "rpc failed",
        "early eof",
        "remote end hung up",
        "could not resolve host",
        "connection refused",
        "connection reset",
        "connection timed out",
        "operation timed out",
        "failed to connect",
        "transfer closed",
        "http/2 stream",
        "gnutls",
        "ssl",
    ]
    .iter()
    .any(|sign| stderr.contains(sign))
}

/// Studio's Our Git credential (the merge token).
pub(super) fn our_git_token() -> AppResult<String> {
    let token = studio_core::env::var("STUDIO_OUR_GIT_MERGE_TOKEN")
        .map_err(|_| AppError::Unavailable("Our Git merge access is not configured.".into()))?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(AppError::Unavailable(
            "Studio cannot use the Our Git setup. Ask an administrator to check it.".into(),
        ));
    }
    Ok(token)
}

/// A `git` command in `directory` that reads no user or system configuration,
/// runs no hooks, never prompts, follows no redirect, refuses the `file` and
/// `ext` transports, and sends `authorization` (when given) as an HTTP header,
/// so the credential is never in a URL, the repository config or the arguments.
pub(crate) fn hardened(directory: &Path, authorization: Option<&str>) -> Command {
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
    command.args(super::our_git::internal_git_config());
    command
}

/// Recent subjects and changed paths on one branch. Commit text is untrusted.
/// ponytail: depth 80 covers the builds page; older commits stay unlabeled.
pub(crate) async fn branch_subjects(
    remote: &str,
    branch: &str,
) -> AppResult<HashMap<String, (String, Vec<String>, String)>> {
    if remote.is_empty()
        || remote.len() > 512
        || remote.chars().any(char::is_control)
        || !valid_branch(branch)
    {
        return Err(AppError::Invalid(
            "Studio cannot use this branch name. Enter a different branch.".into(),
        ));
    }
    let checkout = Checkout::empty(remote).await?;
    let spec = format!("+refs/heads/{branch}:refs/heads/tip");
    checkout
        .run(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--depth=80",
                "origin",
                &spec,
            ],
            None,
            None,
        )
        .await?;
    let log = checkout
        .run(
            &[
                "log",
                "--format=%H%x1f%s%x1e%an",
                "--name-only",
                "-n",
                "80",
                "refs/heads/tip",
            ],
            None,
            None,
        )
        .await?;
    Ok(parse_commit_log(&log))
}

fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 128
        && !branch.starts_with('-')
        && !branch.starts_with('/')
        && !branch.ends_with('/')
        && !branch.contains("..")
        && !branch.contains('@')
        && !branch.contains(':')
        && branch
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
}

pub(crate) fn parse_commit_log(log: &str) -> HashMap<String, (String, Vec<String>, String)> {
    let mut commits = HashMap::new();
    let mut current: Option<(String, String, Vec<String>, String)> = None;
    for line in log.lines() {
        if let Some((sha, rest)) = line.split_once('\u{1f}') {
            if let Some((sha, subject, files, author)) = current.take() {
                commits.insert(sha, (subject, files, author));
            }
            let (subject, author) = rest.split_once('\u{1e}').unwrap_or((rest, ""));
            if is_sha(sha) && !subject.is_empty() {
                current = Some((
                    sha.to_owned(),
                    subject.to_owned(),
                    Vec::new(),
                    author.to_owned(),
                ));
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let Some((_, _, files, _)) = current.as_mut() else {
            continue;
        };
        if files.len() < 30
            && line.len() <= 512
            && !line.starts_with('/')
            && !line.chars().any(char::is_control)
            && Path::new(line)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            files.push(line.to_owned());
        }
    }
    if let Some((sha, subject, files, author)) = current {
        commits.insert(sha, (subject, files, author));
    }
    commits
}

fn is_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fetch_that_cannot_reach_our_git_is_unavailable_and_an_answer_is_not() {
        let gateway = "error: RPC failed; HTTP 503 curl 22 The requested URL returned error: 503\nfatal: expected flush after ref listing";
        assert!(unreachable_remote("fetch", gateway));
        assert!(unreachable_remote(
            "ls-remote",
            "fatal: unable to access 'http://x/': Failed to connect"
        ));
        assert!(!unreachable_remote(
            "fetch",
            "fatal: couldn't find remote ref refs/heads/gone"
        ));
        assert!(!unreachable_remote(
            "push",
            " ! [rejected] main (stale info)"
        ));
        assert!(!unreachable_remote("merge-base", "fatal: early eof"));
    }

    /// Our Git that can't be reached is reported unavailable, after the fetch is tried again,
    /// never as a revision that changed.
    #[tokio::test]
    async fn a_fetch_from_our_git_that_is_down_is_unavailable() {
        let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
            "STUDIO_OUR_GIT_MERGE_TOKEN",
        ]);
        unsafe {
            std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
        }
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let remote = format!("http://{}/git/repo.git", closed.local_addr().unwrap());
        drop(closed);
        match Checkout::fetch(&remote, "main", "max/x").await {
            Err(AppError::Unavailable(message)) => assert!(message.contains("can't be reached")),
            Err(other) => panic!("expected unavailable, got {other:?}"),
            Ok(_) => panic!("expected unavailable, got a checkout"),
        }
    }

    #[test]
    fn commit_log_keeps_subject_and_paths() {
        let sha = "a".repeat(40);
        let other = "b".repeat(40);
        let log = format!(
            "{sha}\u{1f}fix: quote the decision\n\napps/studio/web/src/a.rs\n../escape\n{other}\u{1f}chore: tidy\n\n"
        );
        let commits = parse_commit_log(&log);
        assert_eq!(commits[&sha].0, "fix: quote the decision");
        assert_eq!(commits[&sha].1, vec!["apps/studio/web/src/a.rs".to_owned()]);
        assert_eq!(commits[&other].0, "chore: tidy");
        assert!(commits[&other].1.is_empty());
    }
}
