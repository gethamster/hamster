//! Source-side Git operations never execute repository hooks or source code.
use super::git_mirror;
use crate::error::{AppError, AppResult};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[cfg(test)]
static BRANCH_FETCH_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn branch_fetch_count() -> usize {
    BRANCH_FETCH_COUNT.load(std::sync::atomic::Ordering::SeqCst)
}

enum Storage {
    Ephemeral(tempfile::TempDir),
    Mirror(git_mirror::MirrorLease),
}

/// What a checkout in a persistent mirror needs from Studio's configuration. A test passes
/// its own, so tests that run side by side share no mirror cache and no credential.
#[derive(Clone)]
struct MirrorSettings {
    token: String,
    cache_root: PathBuf,
    fetch_depth: u64,
}
impl MirrorSettings {
    fn configured() -> AppResult<Self> {
        Ok(Self {
            token: our_git_token()?,
            cache_root: git_mirror::cache_root(),
            fetch_depth: git_mirror::fetch_depth(),
        })
    }
}

pub(super) struct Checkout {
    storage: Storage,
    /// Ephemeral `remote.origin.url` passed via `GIT_CONFIG_KEY_1` for persistent
    /// bare mirrors so remote URLs are never written to `<mirror>/config`.
    remote: Option<String>,
    token: String,
    /// Commits a cold mirror fetch asks for (`0`: all of them).
    fetch_depth: u64,
}
impl Checkout {
    pub async fn empty(remote: &str) -> AppResult<Self> {
        Self::empty_with_token(our_git_token()?, remote).await
    }

    async fn empty_with_token(token: String, remote: &str) -> AppResult<Self> {
        let checkout = Self {
            storage: Storage::Ephemeral(
                tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?,
            ),
            remote: None,
            token,
            fetch_depth: 0,
        };
        checkout
            .run(&["init", "--bare", "--quiet"], None, None)
            .await?;
        checkout
            .run(&["remote", "add", "origin", remote], None, None)
            .await?;
        Ok(checkout)
    }

    async fn mirror(settings: &MirrorSettings, remote: &str) -> AppResult<(Self, bool)> {
        let lease =
            git_mirror::lock_in_root(&settings.cache_root, remote, git_mirror::lock_timeout())
                .await?;
        let warm = git_mirror::is_initialized_bare(lease.path());
        if !warm {
            git_mirror::ensure_disk_headroom(lease.root(), lease.key()).await?;
            git_mirror::init_bare(lease.path()).await?;
        }
        let checkout = Self {
            storage: Storage::Mirror(lease),
            remote: Some(remote.to_owned()),
            token: settings.token.clone(),
            fetch_depth: settings.fetch_depth,
        };
        Ok((checkout, warm))
    }

    pub async fn fetch(remote: &str, base: &str, branch: &str) -> AppResult<Self> {
        Self::fetch_in(&MirrorSettings::configured()?, remote, base, branch).await
    }

    async fn fetch_in(
        settings: &MirrorSettings,
        remote: &str,
        base: &str,
        branch: &str,
    ) -> AppResult<Self> {
        let (mut checkout, warm) = Self::mirror(settings, remote).await?;
        checkout
            .fetch_refs_with_recovery(
                warm,
                &[
                    &format!("+refs/heads/{base}:refs/heads/base"),
                    &format!("+refs/heads/{branch}:refs/heads/submission"),
                ],
                true,
            )
            .await?;
        checkout.prune_local_ref("refs/heads/tip").await;
        checkout.finish_mirror_fetch(!warm).await;
        Ok(checkout)
    }

    /// Compare immutable submission heads in the same mirror used for raising changes.
    /// A head can be missing here when another replica saw its push.
    pub(super) async fn trial_merge(remote: &str, heads: [&str; 2]) -> AppResult<Vec<String>> {
        use super::landing;
        if !heads.iter().all(|sha| is_sha(sha)) {
            return Err(AppError::NotFound);
        }
        let (mut checkout, warm) = Self::mirror(&MirrorSettings::configured()?, remote).await?;
        let args = landing::merge_tree_args(&heads);
        let (mut code, mut output) = checkout.exit(&args, None, None).await?;
        // Git also exits 1 for a missing object. A real conflict prints a tree.
        if code > 1 || output.trim().is_empty() {
            checkout
                .fetch_refs_with_recovery(warm, &heads, false)
                .await?;
            (code, output) = checkout.exit(&args, None, None).await?;
        }
        checkout.finish_mirror_fetch(!warm).await;
        match landing::parse_merge_tree(code, &output)? {
            landing::Landing::Conflict(files) => Ok(files),
            _ => Ok(Vec::new()),
        }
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

    async fn fetch_refs_with_recovery(
        &self,
        warm: bool,
        refspecs: &[&str],
        count_branch_fetch: bool,
    ) -> AppResult<()> {
        #[cfg(test)]
        if count_branch_fetch {
            BRANCH_FETCH_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        #[cfg(not(test))]
        let _ = count_branch_fetch;

        if let Storage::Mirror(lease) = &self.storage {
            git_mirror::ensure_disk_headroom(lease.root(), lease.key()).await?;
        }

        let depth_arg = match self.fetch_depth {
            0 => None,
            depth => Some(format!("--depth={depth}")),
        };
        let mut options: Vec<&str> = vec!["--prune"];
        if !warm && let Some(depth) = depth_arg.as_deref() {
            options.push(depth);
        }

        match self.fetch_with_stderr(&options, refspecs).await? {
            Ok(()) => Ok(()),
            Err(stderr) => {
                let Storage::Mirror(lease) = &self.storage else {
                    return Err(AppError::Conflict(
                        "Our Git revision changed or could not be read. Refresh before retrying."
                            .into(),
                    ));
                };
                if !warm || !is_local_mirror_corruption(&stderr) {
                    return Err(AppError::Conflict(
                        "Our Git revision changed or could not be read. Refresh before retrying."
                            .into(),
                    ));
                }
                tracing::warn!(
                    mirror_key = %lease.key(),
                    stderr = %stderr.trim().chars().take(300).collect::<String>(),
                    "source git mirror appears locally corrupted; wiping mirror and retrying once"
                );
                git_mirror::init_bare(lease.path()).await?;
                let mut cold_options: Vec<&str> = vec!["--prune"];
                if let Some(depth) = depth_arg.as_deref() {
                    cold_options.push(depth);
                }
                match self.fetch_with_stderr(&cold_options, refspecs).await? {
                    Ok(()) => Ok(()),
                    Err(_) => Err(AppError::Conflict(
                        "Our Git revision changed or could not be read. Refresh before retrying."
                            .into(),
                    )),
                }
            }
        }
    }

    async fn prune_local_ref(&self, reference: &str) {
        let _ = self
            .exit(&["update-ref", "-d", reference], None, None)
            .await;
    }

    async fn finish_mirror_fetch(&mut self, cold: bool) {
        if let Storage::Mirror(lease) = &mut self.storage {
            git_mirror::touch_last_used(lease.path(), git_mirror::now_unix_secs()).await;
            let _ = git_mirror::record_use_and_check_gc_due(lease).await;
            if cold {
                lease.mark_immediate_sweep();
            }
        }
    }

    /// Fetch `refspecs` from origin. Our Git that can't be reached for a moment (a 5xx, a
    /// dropped connection) is tried twice more before the read reports it unavailable.
    async fn fetch_with(&self, options: &[&str], refspecs: &[&str]) -> AppResult<()> {
        match self.fetch_with_stderr(options, refspecs).await? {
            Ok(()) => Ok(()),
            Err(_) => Err(AppError::Conflict(
                "Our Git revision changed or could not be read. Refresh before retrying.".into(),
            )),
        }
    }

    async fn fetch_with_stderr(
        &self,
        options: &[&str],
        refspecs: &[&str],
    ) -> AppResult<Result<(), String>> {
        let mut args = vec!["fetch", "--quiet", "--no-tags"];
        args.extend_from_slice(options);
        args.push("origin");
        args.extend_from_slice(refspecs);
        let mut wait = Duration::from_millis(500);
        for attempt in 1..=FETCH_ATTEMPTS {
            match self.exit_with_stderr(&args, None, None).await {
                Err(AppError::Unavailable(_)) if attempt < FETCH_ATTEMPTS => {
                    tokio::time::sleep(wait).await;
                    wait *= 4;
                }
                Err(error) => return Err(error),
                Ok((0, _, _)) => return Ok(Ok(())),
                Ok((_, _, stderr)) => return Ok(Err(stderr)),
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
        Self::fetch_if_exists_in(&MirrorSettings::configured()?, remote, base, branch).await
    }

    async fn fetch_if_exists_in(
        settings: &MirrorSettings,
        remote: &str,
        base: &str,
        branch: &str,
    ) -> AppResult<Option<Self>> {
        let (mut checkout, mut warm) = Self::mirror(settings, remote).await?;
        let reference = format!("refs/heads/{branch}");
        let (code, refs, stderr) = checkout
            .exit_with_stderr(&["ls-remote", "--heads", "origin", &reference], None, None)
            .await?;
        let refs = if code == 0 {
            refs
        } else if let Storage::Mirror(lease) = &checkout.storage
            && warm
            && is_local_mirror_corruption(&stderr)
        {
            tracing::warn!(
                mirror_key = %lease.key(),
                stderr = %stderr.trim().chars().take(300).collect::<String>(),
                "source git mirror ls-remote hit local corruption; wiping mirror and retrying once"
            );
            git_mirror::init_bare(lease.path()).await?;
            warm = false;
            checkout
                .run(&["ls-remote", "--heads", "origin", &reference], None, None)
                .await?
        } else {
            return Err(AppError::Conflict(
                "Our Git revision changed or could not be read. Refresh before retrying.".into(),
            ));
        };
        if refs.is_empty() {
            // Prune any stale submission ref from a prior branch fetch without touching the mirror.
            checkout.prune_local_ref("refs/heads/submission").await;
            return Ok(None);
        }
        checkout
            .fetch_refs_with_recovery(
                warm,
                &[
                    &format!("+refs/heads/{base}:refs/heads/base"),
                    &format!("+{reference}:refs/heads/submission"),
                ],
                true,
            )
            .await?;
        checkout.prune_local_ref("refs/heads/tip").await;
        checkout.finish_mirror_fetch(!warm).await;
        Ok(Some(checkout))
    }
    /// The commits `branches` point at on `remote`, by branch name, read with `ls-remote`,
    /// which downloads no objects. A branch that does not exist is absent.
    /// It runs one `git` process in an empty directory: `ls-remote` needs no repository.
    pub async fn heads(remote: &str, branches: &[&str]) -> AppResult<HashMap<String, String>> {
        let checkout = Self {
            storage: Storage::Ephemeral(
                tempfile::tempdir().map_err(|e| AppError::Internal(e.into()))?,
            ),
            remote: None,
            token: our_git_token()?,
            fetch_depth: 0,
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
        match &self.storage {
            Storage::Ephemeral(directory) => directory.path(),
            Storage::Mirror(lease) => lease.path(),
        }
    }
    fn command(&self) -> Command {
        let mut command = hardened(self.path(), Some(&format!("Bearer {}", self.token)));
        if let Some(remote) = self.remote.as_deref() {
            command
                .env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_1", "remote.origin.url")
                .env("GIT_CONFIG_VALUE_1", remote);
        }
        command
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
        let (code, stdout, _) = self.exit_with_stderr(args, input, date).await?;
        Ok((code, stdout))
    }

    async fn exit_with_stderr(
        &self,
        args: &[&str],
        input: Option<&str>,
        date: Option<&str>,
    ) -> AppResult<(i32, String, String)> {
        let mut command = self.command();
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
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if code != 0 {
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
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            return Ok((code, text, stderr));
        }
        String::from_utf8(output.stdout)
            .map(|value| (0, value.trim().to_owned(), stderr))
            .map_err(|e| AppError::Internal(e.into()))
    }
}

impl Checkout {
    /// Run `git` and read at most `budget` bytes of what it writes, with whether it wrote
    /// more. Git is stopped once the budget is read, so a large patch costs no more than the
    /// budget. Output that is not UTF-8 is read with replacement characters.
    pub async fn read_bounded(&self, args: &[&str], budget: usize) -> AppResult<(String, bool)> {
        let mut command = self.command();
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

/// Whether a failed `git` command's stderr indicates genuine local mirror corruption
/// (broken `HEAD`/`config`, corrupt packfiles/objects, stale `.lock` files) rather than
/// a normal remote/caller error (missing remote ref, 401/403/404, invalid refspec, or
/// network/timeout failure).
///
/// Only genuine local corruption may wipe and re-initialize a repository's mirror.
pub(super) fn is_local_mirror_corruption(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    if [
        "couldn't find remote ref",
        "not a valid refspec",
        "invalid refspec",
        "the requested url returned error: 4",
        "authentication failed",
        "repository not found",
        "permission denied",
        "remote rejected",
        "non-fast-forward",
    ]
    .iter()
    .any(|non_corrupt| lower.contains(non_corrupt))
    {
        return false;
    }

    if lower.contains(".lock")
        && (lower.contains("unable to create") || lower.contains("file exists"))
    {
        return true;
    }

    [
        "not a git repository",
        "bad config",
        "corrupt",
        "bad object",
        "invalid object",
        "broken link",
        "unable to read",
        "packfile",
        "index-pack failed",
        "inflate returned",
        "data stream error",
        "loose object",
        "object file",
        "bad default revision",
        "missing blob",
        "missing tree",
        "missing commit",
        "cannot lock ref",
    ]
    .iter()
    .any(|sign| lower.contains(sign))
}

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
        "core.symlinks=false",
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
    branch_subjects_in(&MirrorSettings::configured()?, remote, branch).await
}

async fn branch_subjects_in(
    settings: &MirrorSettings,
    remote: &str,
    branch: &str,
) -> AppResult<HashMap<String, (String, Vec<String>, String)>> {
    let (mut checkout, warm) = Checkout::mirror(settings, remote).await?;
    let spec = format!("+refs/heads/{branch}:refs/heads/tip");
    checkout
        .fetch_refs_with_recovery(warm, &[&spec], false)
        .await?;
    checkout.finish_mirror_fetch(!warm).await;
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
pub(super) mod tests {
    use super::*;

    fn mirror_settings(cache: &tempfile::TempDir, token: &str) -> MirrorSettings {
        MirrorSettings {
            token: token.to_owned(),
            cache_root: cache.path().to_owned(),
            fetch_depth: git_mirror::DEFAULT_FETCH_DEPTH,
        }
    }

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
        let mirror_root = tempfile::tempdir().unwrap();
        let settings = mirror_settings(&mirror_root, "source-review-fixture");
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let remote = format!("http://{}/git/repo.git", closed.local_addr().unwrap());
        drop(closed);
        match Checkout::fetch_in(&settings, &remote, "main", "max/x").await {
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

    fn run_local_git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    struct MirrorHttpFixture {
        root: std::path::PathBuf,
        repo: std::path::PathBuf,
        expected_auth: String,
        bytes_sent: std::sync::Arc<std::sync::atomic::AtomicU64>,
        requests: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    async fn serve_git_http(
        root: std::path::PathBuf,
        repo: std::path::PathBuf,
        token: &str,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        std::sync::Arc<std::sync::atomic::AtomicU64>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use axum::{extract::State, response::IntoResponse};
        let bytes_sent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let state = std::sync::Arc::new(MirrorHttpFixture {
            root,
            repo,
            expected_auth: format!("Bearer {token}"),
            bytes_sent: bytes_sent.clone(),
            requests: requests.clone(),
        });

        async fn handler(
            State(state): State<std::sync::Arc<MirrorHttpFixture>>,
            request: axum::extract::Request,
        ) -> axum::response::Response {
            if request
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                != Some(state.expected_auth.as_str())
            {
                return axum::http::StatusCode::FORBIDDEN.into_response();
            }
            state
                .requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let method = request.method().as_str().to_owned();
            let path = request.uri().path().to_owned();
            let query = request.uri().query().unwrap_or("").to_owned();
            let content_type = request
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let body = axum::body::to_bytes(request.into_body(), 32 * 1024 * 1024)
                .await
                .unwrap();
            let state_bg = state.clone();
            let output = tokio::task::spawn_blocking(move || -> Vec<u8> {
                use std::io::Write;
                let exec_path = run_local_git(&state_bg.repo, &["--exec-path"]);
                let mut child =
                    std::process::Command::new(Path::new(&exec_path).join("git-http-backend"))
                        .env("GIT_PROJECT_ROOT", &state_bg.root)
                        .env("GIT_HTTP_EXPORT_ALL", "1")
                        .env("REQUEST_METHOD", method)
                        .env("QUERY_STRING", query)
                        .env("PATH_INFO", path.replace("/git/repo.git", "/repo.git"))
                        .env("CONTENT_TYPE", content_type)
                        .env("CONTENT_LENGTH", body.len().to_string())
                        .env("REMOTE_USER", "source")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("spawn git-http-backend");
                child.stdin.take().unwrap().write_all(&body).unwrap();
                child.wait_with_output().unwrap().stdout
            })
            .await
            .unwrap();

            let boundary = output
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .expect("CGI header boundary");
            let headers_raw = String::from_utf8_lossy(&output[..boundary]);
            let resp_body = output[boundary + 4..].to_vec();
            state
                .bytes_sent
                .fetch_add(resp_body.len() as u64, std::sync::atomic::Ordering::SeqCst);

            let mut status = axum::http::StatusCode::OK;
            let mut builder = axum::http::Response::builder();
            for line in headers_raw.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let k = k.trim();
                    let v = v.trim();
                    if k.eq_ignore_ascii_case("status") {
                        if let Some(code) = v.split_whitespace().next().and_then(|c| c.parse().ok())
                        {
                            status = axum::http::StatusCode::from_u16(code)
                                .unwrap_or(axum::http::StatusCode::OK);
                        }
                    } else {
                        builder = builder.header(k, v);
                    }
                }
            }
            builder
                .status(status)
                .body(axum::body::Body::from(resp_body))
                .unwrap()
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().fallback(handler).with_state(state),
            )
            .await
            .unwrap();
        });
        (
            format!("http://{addr}/git/repo.git"),
            server,
            bytes_sent,
            requests,
        )
    }

    fn build_multi_commit_bare_repo(
        commit_count: usize,
        file_bytes: usize,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
        String,
    ) {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().join("repo.git");
        let work = root.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        run_local_git(
            &bare,
            &["init", "--bare", "--initial-branch=main", "--quiet"],
        );
        run_local_git(&bare, &["config", "http.receivepack", "true"]);
        run_local_git(&work, &["init", "--initial-branch=main", "--quiet"]);

        // Create deterministic incompressible-ish content across commits so packfiles are non-trivial.
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for i in 0..commit_count {
            let mut content = String::with_capacity(file_bytes);
            while content.len() < file_bytes {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                content.push_str(&format!("{state:016x}"));
                if content.len().is_multiple_of(80) {
                    content.push('\n');
                }
            }
            let file_path = work.join(format!("src/module_{:03}.txt", i % 24));
            std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
            std::fs::write(&file_path, &content).unwrap();
            run_local_git(&work, &["add", "."]);
            run_local_git(&work, &["commit", "--quiet", "-m", &format!("commit {i}")]);
        }
        let base_sha = run_local_git(&work, &["rev-parse", "HEAD"]);
        run_local_git(
            &work,
            &[
                "push",
                "--quiet",
                bare.to_str().unwrap(),
                "main:refs/heads/main",
            ],
        );

        // Create a feature branch with 1 commit.
        run_local_git(&work, &["checkout", "--quiet", "-b", "feature/cache-test"]);
        std::fs::write(work.join("feature.txt"), "feature change 1\n").unwrap();
        run_local_git(&work, &["add", "feature.txt"]);
        run_local_git(&work, &["commit", "--quiet", "-m", "feature commit 1"]);
        let branch_sha = run_local_git(&work, &["rev-parse", "HEAD"]);
        run_local_git(
            &work,
            &[
                "push",
                "--quiet",
                bare.to_str().unwrap(),
                "feature/cache-test:refs/heads/feature/cache-test",
            ],
        );
        (root, bare, work, base_sha, branch_sha)
    }

    /// Eight open heads on one file. Six change the same line as the first
    /// and one changes only the last line.
    pub(crate) async fn conflicting_branches(
        root: &Path,
    ) -> (String, tokio::task::JoinHandle<()>, Vec<String>) {
        let bare = root.join("repo.git");
        run_local_git(root, &["init", "--bare", "repo.git"]);
        run_local_git(root, &["init", "--initial-branch=main"]);
        let path = root.join("prices.go");
        std::fs::write(&path, "first\nmiddle\nlast\n").unwrap();
        run_local_git(root, &["add", "prices.go"]);
        run_local_git(root, &["commit", "-m", "base"]);
        let mut heads = Vec::new();
        for n in 0..8 {
            let branch = format!("work-{n}");
            run_local_git(root, &["checkout", "-b", &branch, "main"]);
            let text = if n == 7 {
                "first\nmiddle\nnew\n".to_owned()
            } else {
                format!("new{n}\nmiddle\nlast\n")
            };
            std::fs::write(&path, text).unwrap();
            run_local_git(root, &["commit", "-am", &branch]);
            heads.push(run_local_git(root, &["rev-parse", "HEAD"]));
        }
        run_local_git(root, &["push", "--all", bare.to_str().unwrap()]);
        let (remote, server, ..) = serve_git_http(root.to_owned(), bare, "scope-fixture").await;
        (remote, server, heads)
    }

    #[tokio::test]
    async fn persistent_mirror_cold_warm_benchmark_concurrency_self_heal_and_no_credential_leak() {
        let (repo_root, bare, work, base_sha, branch_sha) =
            build_multi_commit_bare_repo(120, 48 * 1024);
        let mirror_root = tempfile::tempdir().unwrap();
        let token = "secret-mirror-token-9999";
        let settings = mirror_settings(&mirror_root, token);

        let (remote, server, bytes_sent, _requests) =
            serve_git_http(repo_root.path().to_path_buf(), bare.clone(), token).await;

        // 1. BEFORE baseline: legacy ephemeral TempDir + git init --bare + git fetch --depth=1000.
        bytes_sent.store(0, std::sync::atomic::Ordering::SeqCst);
        let legacy_start = std::time::Instant::now();
        {
            let legacy = Checkout::empty_with_token(token.to_owned(), &remote)
                .await
                .unwrap();
            legacy
                .fetch_with(
                    &["--depth=1000"],
                    &[
                        "+refs/heads/main:refs/heads/base",
                        "+refs/heads/feature/cache-test:refs/heads/submission",
                    ],
                )
                .await
                .unwrap();
            assert_eq!(
                legacy
                    .run(&["rev-parse", "refs/heads/base"], None, None)
                    .await
                    .unwrap(),
                base_sha
            );
            assert_eq!(
                legacy
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap(),
                branch_sha
            );
        }
        let legacy_ms = legacy_start.elapsed().as_secs_f64() * 1000.0;
        let legacy_bytes = bytes_sent.load(std::sync::atomic::Ordering::SeqCst);

        // 2. AFTER (cold persistent mirror init + first fetch).
        bytes_sent.store(0, std::sync::atomic::Ordering::SeqCst);
        let cold_start = std::time::Instant::now();
        let mirror_path = {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            assert_eq!(
                checkout
                    .run(&["rev-parse", "refs/heads/base"], None, None)
                    .await
                    .unwrap(),
                base_sha
            );
            assert_eq!(
                checkout
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap(),
                branch_sha
            );
            checkout.path().to_path_buf()
        };
        let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
        let cold_bytes = bytes_sent.load(std::sync::atomic::Ordering::SeqCst);

        // 3. AFTER (warm incremental fetch after 1 new commit pushed to branch).
        std::fs::write(work.join("feature.txt"), "feature change 2\n").unwrap();
        run_local_git(&work, &["add", "feature.txt"]);
        run_local_git(&work, &["commit", "--quiet", "-m", "feature commit 2"]);
        let branch_sha_2 = run_local_git(&work, &["rev-parse", "HEAD"]);
        run_local_git(
            &work,
            &[
                "push",
                "--quiet",
                bare.to_str().unwrap(),
                "feature/cache-test:refs/heads/feature/cache-test",
            ],
        );

        bytes_sent.store(0, std::sync::atomic::Ordering::SeqCst);
        let warm_delta_start = std::time::Instant::now();
        {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            assert_eq!(
                checkout
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap(),
                branch_sha_2
            );
        }
        let warm_delta_ms = warm_delta_start.elapsed().as_secs_f64() * 1000.0;
        let warm_delta_bytes = bytes_sent.load(std::sync::atomic::Ordering::SeqCst);

        // 4. AFTER (warm no-op fetch when refs unchanged, e.g. cache-miss diff read).
        bytes_sent.store(0, std::sync::atomic::Ordering::SeqCst);
        let warm_noop_start = std::time::Instant::now();
        {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            assert_eq!(
                checkout
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap(),
                branch_sha_2
            );
        }
        let warm_noop_ms = warm_noop_start.elapsed().as_secs_f64() * 1000.0;
        let warm_noop_bytes = bytes_sent.load(std::sync::atomic::Ordering::SeqCst);

        eprintln!(
            "BENCHMARK legacy_ephemeral_ms={legacy_ms:.1} legacy_bytes={legacy_bytes} \
             cold_mirror_ms={cold_ms:.1} cold_bytes={cold_bytes} \
             warm_delta_ms={warm_delta_ms:.1} warm_delta_bytes={warm_delta_bytes} \
             warm_noop_ms={warm_noop_ms:.1} warm_noop_bytes={warm_noop_bytes}"
        );

        // Warm incremental fetches must transfer dramatically fewer bytes than legacy ephemeral fetch.
        assert!(
            warm_delta_bytes * 20 < legacy_bytes,
            "expected warm delta bytes ({warm_delta_bytes}) to be <5% of legacy bytes ({legacy_bytes})"
        );
        assert!(
            warm_noop_bytes * 50 < legacy_bytes,
            "expected warm noop bytes ({warm_noop_bytes}) to be <2% of legacy bytes ({legacy_bytes})"
        );

        // 5. Credential & remote URL non-persistence check in mirror config.
        let config_text = std::fs::read_to_string(mirror_path.join("config")).unwrap();
        assert!(
            !config_text.contains(token),
            "token leaked into mirror config"
        );
        assert!(
            !config_text.contains("Authorization"),
            "auth header leaked into mirror config"
        );
        assert!(
            !config_text.contains(&remote),
            "remote URL leaked into mirror config"
        );
        assert!(
            !config_text.contains("127.0.0.1"),
            "host leaked into mirror config"
        );

        // Also verify branch_subjects uses the persistent mirror cleanly without leaking credentials.
        let subjects = branch_subjects_in(&settings, &remote, "feature/cache-test")
            .await
            .unwrap();
        assert_eq!(subjects[&branch_sha_2].0, "feature commit 2");
        let config_after_subjects = std::fs::read_to_string(mirror_path.join("config")).unwrap();
        assert!(!config_after_subjects.contains(token));
        assert!(!config_after_subjects.contains(&remote));

        // 6. Concurrent accesses to the same repo serialize cleanly with zero lockfile corruption.
        let mut handles = Vec::new();
        for _ in 0..6 {
            let settings = settings.clone();
            let remote_clone = remote.clone();
            let expected_base = base_sha.clone();
            let expected_head = branch_sha_2.clone();
            handles.push(tokio::spawn(async move {
                let checkout =
                    Checkout::fetch_in(&settings, &remote_clone, "main", "feature/cache-test")
                        .await
                        .unwrap();
                let got_base = checkout
                    .run(&["rev-parse", "refs/heads/base"], None, None)
                    .await
                    .unwrap();
                let got_head = checkout
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap();
                assert_eq!(got_base, expected_base);
                assert_eq!(got_head, expected_head);
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }

        // 7. Corrupted mirror self-healing (corrupt HEAD + corrupt config + stale lockfile).
        std::fs::write(mirror_path.join("HEAD"), "not a valid ref\n").unwrap();
        std::fs::write(mirror_path.join("config"), "[broken\n\tinvalid = \n").unwrap();
        std::fs::write(mirror_path.join("packed-refs.lock"), "stale").unwrap();
        {
            let healed = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            assert_eq!(
                healed
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap(),
                branch_sha_2
            );
            assert!(!mirror_path.join("packed-refs.lock").exists());
        }

        // Also verify fetch_if_exists self-heals a corrupt mirror and returns None for missing branch.
        std::fs::write(mirror_path.join("config"), "[broken\n").unwrap();
        let existing =
            Checkout::fetch_if_exists_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
        assert!(existing.is_some());
        drop(existing);
        let missing = Checkout::fetch_if_exists_in(&settings, &remote, "main", "no-such-branch")
            .await
            .unwrap();
        assert!(missing.is_none());

        server.abort();
    }

    #[test]
    fn corruption_detection_only_matches_genuine_local_corruption() {
        // Non-corruption errors must NEVER trigger a mirror wipe.
        assert!(!is_local_mirror_corruption(
            "fatal: couldn't find remote ref refs/heads/does-not-exist\n"
        ));
        assert!(!is_local_mirror_corruption(
            "fatal: couldn't find remote ref refs/heads/typo-branch\n"
        ));
        assert!(!is_local_mirror_corruption(
            "fatal: invalid refspec '+refs/heads/bad..name:refs/heads/submission'\n"
        ));
        assert!(!is_local_mirror_corruption(
            "remote: Repository not found.\nfatal: repository 'https://x/y.git/' not found\n"
        ));
        assert!(!is_local_mirror_corruption(
            "fatal: Authentication failed for 'https://x/y.git/'\n"
        ));
        assert!(!is_local_mirror_corruption(
            "error: The requested URL returned error: 403\n"
        ));
        assert!(!is_local_mirror_corruption(
            "error: The requested URL returned error: 404\n"
        ));

        // Genuine local repository/object/pack/config/lockfile corruption MUST trigger recovery.
        assert!(is_local_mirror_corruption(
            "fatal: not a git repository (or any of the parent directories): .git\n"
        ));
        assert!(is_local_mirror_corruption(
            "fatal: bad config line 1 in file ./config\n"
        ));
        assert!(is_local_mirror_corruption(
            "error: object file objects/ab/cd is empty\nfatal: loose object abcd is corrupt\n"
        ));
        assert!(is_local_mirror_corruption(
            "fatal: packfile objects/pack/pack-123.pack cannot be accessed\n"
        ));
        assert!(is_local_mirror_corruption(
            "fatal: Unable to create '/cache/abc/packed-refs.lock': File exists.\n"
        ));
        assert!(is_local_mirror_corruption(
            "error: bad object 1234567890abcdef\n"
        ));
    }

    #[tokio::test]
    async fn missing_branch_leaves_mirror_intact_without_cold_refetch() {
        let (repo_root, bare, _work, base_sha, branch_sha) =
            build_multi_commit_bare_repo(30, 16 * 1024);
        let mirror_root = tempfile::tempdir().unwrap();
        let token = "secret-missing-branch-token";
        let settings = mirror_settings(&mirror_root, token);

        let (remote, server, bytes_sent, _requests) =
            serve_git_http(repo_root.path().to_path_buf(), bare.clone(), token).await;

        // 1. Cold fetch warms the mirror.
        bytes_sent.store(0, std::sync::atomic::Ordering::SeqCst);
        let mirror_path = {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            assert_eq!(
                checkout
                    .run(&["rev-parse", "refs/heads/base"], None, None)
                    .await
                    .unwrap(),
                base_sha
            );
            checkout.path().to_path_buf()
        };
        let cold_bytes = bytes_sent.load(std::sync::atomic::Ordering::SeqCst);
        assert!(cold_bytes > 50_000, "cold fetch should transfer pack data");

        // Plant a sentinel file inside the mirror to prove the directory is NOT wiped.
        let sentinel = mirror_path.join(".mirror-intact-sentinel");
        std::fs::write(&sentinel, "still-here").unwrap();
        let head_meta_before = std::fs::metadata(mirror_path.join("HEAD")).unwrap();

        // 2. Requesting a missing/mistyped branch returns Conflict but leaves the mirror intact.
        let err = match Checkout::fetch_in(&settings, &remote, "main", "branch-that-does-not-exist")
            .await
        {
            Err(err) => err,
            Ok(_) => panic!("expected Conflict for missing branch"),
        };
        assert!(
            matches!(err, AppError::Conflict(_)),
            "expected Conflict for missing remote ref, got {err:?}"
        );
        assert!(
            sentinel.exists(),
            "missing remote ref must NOT wipe the mirror directory"
        );
        let head_meta_after = std::fs::metadata(mirror_path.join("HEAD")).unwrap();
        assert_eq!(
            head_meta_before.modified().unwrap(),
            head_meta_after.modified().unwrap(),
            "mirror HEAD should remain untouched after missing branch request"
        );

        // 3. Next valid fetch is still warm (no cold re-fetch).
        bytes_sent.store(0, std::sync::atomic::Ordering::SeqCst);
        {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            assert_eq!(
                checkout
                    .run(&["rev-parse", "refs/heads/submission"], None, None)
                    .await
                    .unwrap(),
                branch_sha
            );
        }
        let warm_bytes = bytes_sent.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            warm_bytes * 20 < cold_bytes,
            "expected warm fetch ({warm_bytes} B) after missing-branch error to avoid cold re-fetch ({cold_bytes} B)"
        );

        server.abort();
    }

    #[tokio::test]
    async fn cold_fetch_respects_depth_bound_and_prunes_force_pushed_or_deleted_refs() {
        let (repo_root, bare, work, _base_sha, _branch_sha) =
            build_multi_commit_bare_repo(25, 4 * 1024);
        let mirror_root = tempfile::tempdir().unwrap();
        let token = "secret-depth-prune-token";
        let settings = MirrorSettings {
            fetch_depth: 5,
            ..mirror_settings(&mirror_root, token)
        };

        let (remote, server, _bytes_sent, _requests) =
            serve_git_http(repo_root.path().to_path_buf(), bare.clone(), token).await;

        // 1. Cold fetch with depth=5 should bound commit history to <= 5 commits on base.
        let old_branch_sha = {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            let count: usize = checkout
                .run(&["rev-list", "--count", "refs/heads/base"], None, None)
                .await
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                count <= 5,
                "expected cold fetch depth bound <= 5 commits, got {count}"
            );
            assert!(
                checkout.path().join("shallow").exists(),
                "shallow boundary file should exist when repo exceeds depth bound"
            );
            checkout
                .run(&["rev-parse", "refs/heads/submission"], None, None)
                .await
                .unwrap()
        };

        // 2. Force-push feature/cache-test to a rewritten commit (replacing old_branch_sha).
        run_local_git(&work, &["reset", "--hard", "HEAD~1"]);
        std::fs::write(work.join("feature.txt"), "rewritten force-push content\n").unwrap();
        run_local_git(&work, &["add", "feature.txt"]);
        run_local_git(
            &work,
            &["commit", "--quiet", "-m", "rewritten feature commit"],
        );
        let rewritten_sha = run_local_git(&work, &["rev-parse", "HEAD"]);
        assert_ne!(rewritten_sha, old_branch_sha);
        run_local_git(
            &work,
            &[
                "push",
                "--force",
                "--quiet",
                bare.to_str().unwrap(),
                "feature/cache-test:refs/heads/feature/cache-test",
            ],
        );

        {
            let checkout = Checkout::fetch_in(&settings, &remote, "main", "feature/cache-test")
                .await
                .unwrap();
            let got = checkout
                .run(&["rev-parse", "refs/heads/submission"], None, None)
                .await
                .unwrap();
            assert_eq!(got, rewritten_sha);
        }

        // 3. Delete the remote branch; fetch_if_exists returns None and prunes stale submission ref.
        run_local_git(
            &work,
            &[
                "push",
                "--quiet",
                bare.to_str().unwrap(),
                ":refs/heads/feature/cache-test",
            ],
        );
        let gone = Checkout::fetch_if_exists_in(&settings, &remote, "main", "feature/cache-test")
            .await
            .unwrap();
        assert!(gone.is_none());

        let mirror_path =
            git_mirror::mirror_dir(mirror_root.path(), &git_mirror::mirror_key(&remote));
        let refs_output = run_local_git(&mirror_path, &["for-each-ref", "--format=%(refname)"]);
        assert!(
            !refs_output
                .lines()
                .any(|line| line == "refs/heads/submission"),
            "deleted branch ref should be pruned from mirror; refs={refs_output}"
        );

        server.abort();
    }
}
