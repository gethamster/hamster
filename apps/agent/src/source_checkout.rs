//! Check out one Studio-authorized repository without replacing an existing working tree.
use crate::{client::StudioClient, minion, provider_environment};
use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
use uuid::Uuid;

const ROOT: &str = "/sandbox/repos";
const HELPER: &str = "/usr/local/bin/system-agent";
const GITHUB_TOKEN: &str = "GITHUB_INSTALLATION_TOKEN";
const GITHUB_USER: &str = "GITHUB_USER_TOKEN";
const OUR_GIT_PREFIX: &str = "OUR_GIT_TOKEN_";
const CREDENTIAL_REQUEST_LIMIT: u64 = 4096;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    repository_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SubmitInput {
    /// The full commit SHA of the Thread's pushed head.
    head_sha: String,
    /// The Our Git repository, when the Thread has checked out more than one.
    #[serde(skip_serializing_if = "Option::is_none")]
    repository_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Checkout {
    repository: Repository,
    directory: String,
    #[serde(default)]
    git_author: Option<Author>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Repository {
    provider: Provider,
    repository_id: String,
    full_name: String,
    default_branch: String,
    remote: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Provider {
    Github,
    OurGit,
}

#[derive(Deserialize)]
struct Author {
    name: String,
    email: String,
}

impl Repository {
    fn transport(&self) -> Result<(String, String)> {
        let (owner, name) = self
            .full_name
            .split_once('/')
            .context("Invalid repository name")?;
        ensure!(
            safe_component(owner) && safe_component(name),
            "Invalid repository name"
        );
        match self.provider {
            Provider::Github => {
                self.repository_id
                    .parse::<u64>()
                    .context("Invalid GitHub repository ID")?;
                ensure!(self.remote.is_none(), "Unexpected GitHub remote");
                Ok((
                    format!("https://github.com/{}.git", self.full_name),
                    GITHUB_TOKEN.into(),
                ))
            }
            Provider::OurGit => {
                let id = Uuid::parse_str(&self.repository_id)
                    .context("Invalid Our Git repository ID")?;
                let remote = self.remote.as_ref().context("Missing Our Git remote")?;
                ensure!(
                    valid_our_git_remote(remote)
                        && remote.ends_with(&format!("/{}.git", self.full_name)),
                    "Invalid Our Git remote"
                );
                Ok((remote.clone(), format!("{OUR_GIT_PREFIX}{}", id.simple())))
            }
        }
    }
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && !value.starts_with('.')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn valid_branch(branch: &str) -> bool {
    branch.len() <= 255
        && !branch.starts_with('-')
        && !branch.contains("..")
        && branch
            .split('/')
            .all(|part| safe_component(part) && !part.ends_with(".lock"))
        && !branch.ends_with('.')
}

async fn git(command: &mut Command) -> Result<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(120),
        command
            .kill_on_drop(true)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output(),
    )
    .await
    .context("Git operation timed out")??;
    if !output.status.success() {
        bail!(
            "Git operation failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn local_git(directory: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(directory);
    command
}

/// Confirm that Source has the current branch's commit before reporting delivery.
pub(crate) async fn ensure_published(workspace: &Path) -> Result<()> {
    for directory in crate::validation::revisions(workspace).keys() {
        let directory = Path::new(directory);
        // The prepared local application deliberately has no Source remote.
        if directory.starts_with(ROOT) {
            ensure_repository_published(directory).await?;
        }
    }
    Ok(())
}

/// Like [`ensure_published`], for a workspace where every repository of the project was
/// checked out: a checkout the work never touched has nothing to publish.
///
/// Local stack, 12 November 2026: a project had two repositories and the change was in
/// one. Completion asked for a published thread branch in the other, so the coding session
/// pushed an empty one.
pub(crate) async fn ensure_changes_published(workspace: &Path) -> Result<()> {
    for directory in crate::validation::revisions(workspace).keys() {
        let directory = Path::new(directory);
        if directory.starts_with(ROOT) && !untouched(directory).await {
            ensure_repository_published(directory).await?;
        }
    }
    Ok(())
}

/// Whether the checkout has no commit beyond the branch it cloned and no local change.
async fn untouched(directory: &Path) -> bool {
    let ahead =
        git(local_git(directory).args(["rev-list", "--count", "refs/remotes/origin/HEAD..HEAD"]))
            .await;
    let changed = git(local_git(directory).args(["status", "--porcelain"])).await;
    matches!((ahead.as_deref(), changed.as_deref()), (Ok("0"), Ok("")))
}

/// Whether the checkout has `commit`, on any branch it fetched.
pub(crate) async fn has_commit(directory: &Path, commit: &str) -> bool {
    git(local_git(directory).args(["cat-file", "-e", &format!("{commit}^{{commit}}")]))
        .await
        .is_ok()
}

/// The commit the checkout is at.
pub(crate) async fn head(directory: &Path) -> Result<String> {
    git(local_git(directory).args(["rev-parse", "HEAD"])).await
}

/// The checkout's branch. `None` when it is detached.
pub(crate) async fn branch(directory: &Path) -> Option<String> {
    git(local_git(directory).args(["symbolic-ref", "--quiet", "--short", "HEAD"]))
        .await
        .ok()
}

/// The thread's own pushed branch, when it has work that the base does not and the checkout is
/// at another commit: a session that went back to the base for a screenshot would otherwise
/// have the base checked, and its work dropped. The remote is asked, and not the session's
/// report. `None` too for a repository that the thread only read.
pub(crate) async fn left_branch(directory: &Path, thread: Uuid) -> Result<Option<String>> {
    // The branch names Studio takes as this thread's (`team_work.rs`).
    let short = &thread.to_string()[..8];
    let refs = git(local_git(directory).args([
        "ls-remote",
        "--refs",
        "origin",
        &format!("refs/heads/system/{short}-*"),
        &format!("refs/heads/*{thread}*"),
    ]))
    .await
    .context("Cannot read the thread's branches on Source")?;
    let refs: Vec<_> = refs
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect();
    let head = head(directory).await?;
    if refs.iter().any(|(commit, _)| *commit == head) {
        return Ok(None);
    }
    // The project's base branch (`configure_checkout`).
    let base = git(local_git(directory).args(["symbolic-ref", "refs/remotes/origin/HEAD"])).await;
    let base = base
        .as_deref()
        .ok()
        .and_then(|base| base.strip_prefix("refs/remotes/origin/"));
    for (commit, name) in refs {
        git(local_git(directory).args(["fetch", "--quiet", "origin", name])).await?;
        if !adds_nothing(directory, base, commit).await? {
            return Ok(Some(name.trim_start_matches("refs/heads/").to_owned()));
        }
    }
    Ok(None)
}

/// Whether the base branch already has everything the checkout is at.
pub(crate) async fn already_merged(directory: &Path, base: Option<&str>) -> bool {
    adds_nothing(directory, base, "HEAD").await.unwrap_or(false)
}

/// Whether merging `commit` into `base` (the remote's default branch when unnamed),
/// as it is on the remote now, changes nothing. Studio has nothing to review then
/// (`source/submissions.rs`, `adds_nothing`). An error when the base cannot be read.
async fn adds_nothing(directory: &Path, base: Option<&str>, commit: &str) -> Result<bool> {
    let base = base.filter(|base| valid_branch(base)).unwrap_or("HEAD");
    git(local_git(directory).args(["fetch", "--quiet", "origin", base]))
        .await
        .context("Cannot read the base branch on Source")?;
    let tree = git(local_git(directory).args(["rev-parse", "FETCH_HEAD^{tree}"])).await?;
    let merged = git(local_git(directory).args([
        "merge-tree",
        "--write-tree",
        "--no-messages",
        "FETCH_HEAD",
        commit,
    ]))
    .await;
    Ok(merged.is_ok_and(|merged| merged == tree))
}

async fn ensure_repository_published(directory: &Path) -> Result<()> {
    let branch = git(local_git(directory).args(["symbolic-ref", "--quiet", "HEAD"]))
        .await
        .context("Completion requires a pushed branch, not a detached checkout")?;
    let commit = head(directory).await?;
    let remote = git(local_git(directory).args(["ls-remote", "--refs", "origin", &branch]))
        .await
        .context("Cannot verify the delivered branch on Source; preserve the work and report the blocked push")?;
    ensure!(
        remote
            .lines()
            .any(|line| line.split_once('\t') == Some((commit.as_str(), branch.as_str()))),
        "The current commit in {} is not published on origin's {branch}; push it before completing delivery",
        directory.display()
    );
    Ok(())
}

async fn checkout(input: &Checkout, thread: Uuid, root: &Path, restore: bool) -> Result<PathBuf> {
    let (remote, key) = input.repository.transport()?;
    ensure!(
        safe_component(&input.directory),
        "Invalid checkout directory"
    );
    ensure!(
        valid_branch(&input.repository.default_branch),
        "Invalid base branch"
    );
    tokio::fs::create_dir_all(root).await?;
    ensure!(
        tokio::fs::symlink_metadata(root).await?.is_dir(),
        "Invalid checkout root"
    );
    let target = root.join(&input.directory);
    if let Ok(metadata) = tokio::fs::symlink_metadata(&target).await {
        ensure!(metadata.is_dir(), "Checkout path is already occupied");
        let existing = git(local_git(&target).args(["remote", "get-url", "origin"])).await?;
        ensure!(
            existing == remote,
            "Checkout path belongs to another repository"
        );
        configure_checkout(&target, &remote, &key, &input.repository.default_branch).await?;
        return Ok(target);
    }
    // Clone off to the side so an interrupted fetch never leaves a partial checkout.
    let temporary = tempfile::Builder::new()
        .prefix(".checkout-")
        .tempdir_in(root)?;
    let directory = temporary.path().join("repository");
    let helper = format!("!{HELPER} source-credential {key}");
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "http.followRedirects=false",
            "-c",
            "credential.useHttpPath=true",
            "-c",
            "credential.helper=",
            "-c",
            &format!("credential.{remote}.helper={helper}"),
            "clone",
            "--quiet",
            "--branch",
            &input.repository.default_branch,
            "--",
            &remote,
        ])
        .arg(&directory);
    git(&mut command).await?;
    configure_checkout(&directory, &remote, &key, &input.repository.default_branch).await?;
    let our_git = matches!(input.repository.provider, Provider::OurGit);
    let author = input
        .git_author
        .as_ref()
        .map(|author| (author.name.as_str(), author.email.as_str()))
        .or(our_git.then_some(("System delivery", "delivery@localhost")));
    if let Some((name, email)) = author {
        ensure!(
            !name.chars().any(char::is_control) && !email.chars().any(char::is_control),
            "Invalid Git author"
        );
        git(local_git(&directory).args(["config", "user.name", name])).await?;
        git(local_git(&directory).args(["config", "user.email", email])).await?;
    }
    if our_git && !restore {
        let branch = format!("threads/{thread}");
        let tracking = format!("refs/remotes/origin/{branch}");
        let existing =
            git(local_git(&directory).args(["rev-parse", "--verify", "--quiet", &tracking])).await;
        if existing.is_ok() {
            git(local_git(&directory).args([
                "switch",
                "--quiet",
                "--track",
                &format!("origin/{branch}"),
            ]))
            .await?;
        } else {
            git(local_git(&directory).args(["switch", "--quiet", "--create", &branch])).await?;
        }
    }
    match tokio::fs::rename(&directory, &target).await {
        Ok(()) => Ok(target),
        Err(_) if target.is_dir() => {
            let existing = git(local_git(&target).args(["remote", "get-url", "origin"])).await?;
            ensure!(
                existing == remote,
                "Checkout path belongs to another repository"
            );
            Ok(target)
        }
        Err(error) => Err(error.into()),
    }
}

async fn configure_checkout(directory: &Path, remote: &str, key: &str, base: &str) -> Result<()> {
    git(local_git(directory).args([
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        &format!("refs/remotes/origin/{base}"),
    ]))
    .await?;
    let config_key = format!("credential.{remote}.helper");
    let helper = format!("!{HELPER} source-credential {key}");
    git(local_git(directory).args(["config", "--replace-all", &config_key, ""])).await?;
    git(local_git(directory).args(["config", "--add", &config_key, &helper])).await?;
    for (key, value) in [
        ("http.followRedirects", "false"),
        ("credential.useHttpPath", "true"),
    ] {
        git(local_git(directory).args(["config", "--replace-all", key, value])).await?;
    }
    Ok(())
}

/// How long a checkout waits for the owner to attach repository access.
const PREPARATION_WAIT: Duration = Duration::from_secs(180);

/// One checkout at a time per sandbox. Each Our Git checkout prepares a provider
/// profile and polls until the owner attaches it, all through the sandbox's few
/// relay workers; parallel checkouts saturate them and later calls time out.
static CHECKOUTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A relay or proxy that gave up before Studio answered (502-504). Checkout is
/// idempotent, so the same request is retried instead of failing the tool call.
pub(crate) fn transient(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .is_some_and(|error| matches!(error.status.as_u16(), 502..=504))
}

pub(crate) async fn run(client: StudioClient, input: Input) -> Result<Value> {
    let binding = minion::binding()?.context("This tool requires a Thread sandbox")?;
    let thread = binding.thread_id.context("Missing Thread ID")?;
    let args = serde_json::to_value(input)?;
    let _serial = CHECKOUTS.lock().await;
    let result = prepared(|| client.execute("team.source.checkout", args.clone())).await?;
    let input: Checkout = serde_json::from_value(result)?;
    let path = checkout(&input, thread, Path::new(ROOT), false).await?;
    Ok(json!({"path":path,"repository":input.repository.full_name}))
}

/// Ask for the checkout until Studio stops answering `pending`. The existing owner
/// reconciles provider attachment and publishes its receipt: it applies it on its next
/// check (up to 30 s), then syncs OpenShell providers; with several sandboxes booting
/// this took 90-130 s in production (2026-11-16).
async fn prepared<F>(mut ask: impl FnMut() -> F) -> Result<Value>
where
    F: std::future::Future<Output = Result<Value>>,
{
    let mut transient_retries = 0;
    let deadline = tokio::time::Instant::now() + PREPARATION_WAIT;
    while tokio::time::Instant::now() < deadline {
        let result = match ask().await {
            Ok(result) => result,
            Err(error) if transient(&error) && transient_retries < 5 => {
                transient_retries += 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            Err(error) => return Err(error),
        };
        if result["pending"] != true {
            return Ok(result);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    bail!("Repository access is still being prepared. Retry this checkout.")
}

/// Git receives an OpenShell placeholder. The gateway resolves it for the configured endpoint.
pub fn credential(args: &[String]) -> Result<()> {
    let [key, operation] = args else {
        bail!("Invalid Git credential request")
    };
    if operation != "get" {
        return Ok(());
    }
    let answer = authorized_token(key, std::io::stdin().lock());
    let why = no_credential(&answer);
    let token = answer.unwrap_or_default();
    if let Some(token) = token.filter(|value| {
        value
            .strip_prefix("openshell:resolve:env:")
            .is_some_and(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            })
    }) {
        let username = if key == GITHUB_TOKEN {
            "x-access-token"
        } else {
            "x"
        };
        println!("username={username}\npassword={token}");
    } else {
        // Git must stop even when another inherited credential helper is available.
        println!("quit=1");
        // Git passes this on, and says itself only that it was told to stop.
        eprintln!("{why}");
    }
    Ok(())
}

/// Why Git got no credential, in fixed words without an address. A Verdict check reads them
/// to name its cause (`validation::review`).
pub(crate) const CREDENTIAL_REFUSED: &str = "Studio refused this sandbox access to the repository.";
pub(crate) const CREDENTIAL_UNANSWERED: &str =
    "Studio did not answer for access to the repository.";
pub(crate) const CREDENTIAL_ABSENT: &str =
    "This sandbox has no usable credential for the repository.";

fn no_credential(answer: &Result<Option<String>>) -> &'static str {
    let asked = answer
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<reqwest::Error>());
    match asked {
        Some(error) if error.status() == Some(reqwest::StatusCode::FORBIDDEN) => CREDENTIAL_REFUSED,
        Some(_) => CREDENTIAL_UNANSWERED,
        None => CREDENTIAL_ABSENT,
    }
}

pub(crate) fn valid_github_path(path: &str) -> bool {
    path.strip_suffix(".git")
        .and_then(|name| name.split_once('/'))
        .is_some_and(|(owner, repository)| safe_component(owner) && safe_component(repository))
}

pub(crate) fn valid_our_git_remote(remote: &str) -> bool {
    remote.len() <= 2048
        && url::Url::parse(remote).is_ok_and(|url| {
            url.as_str() == remote
                && matches!(url.scheme(), "https" | "http")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url
                    .path()
                    .strip_prefix('/')
                    .and_then(|path| path.strip_suffix(".git"))
                    .is_some_and(|path| path.contains('/') && path.split('/').all(safe_component))
        })
}

pub(crate) fn valid_our_git_credential_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn credential_remote(key: &str, input: impl Read) -> Result<crate::system_relay::SourceRemote> {
    use crate::system_relay::SourceRemote;
    let mut body = String::new();
    input
        .take(CREDENTIAL_REQUEST_LIMIT + 1)
        .read_to_string(&mut body)?;
    ensure!(
        body.len() as u64 <= CREDENTIAL_REQUEST_LIMIT,
        "Git credential request exceeds the size limit"
    );
    let (mut protocol, mut host, mut path) = (None, None, None);
    for line in body.lines().take_while(|line| !line.is_empty()) {
        let (key, value) = line
            .split_once('=')
            .context("Invalid Git credential field")?;
        let field = match key {
            "protocol" => &mut protocol,
            "host" => &mut host,
            "path" => &mut path,
            _ => continue,
        };
        ensure!(
            field.replace(value).is_none(),
            "Duplicate Git credential field"
        );
    }
    let protocol = protocol.context("Missing Git credential protocol")?;
    let host = host.context("Missing Git credential host")?;
    let path = path.context("Missing Git credential path")?;
    if key == GITHUB_TOKEN {
        ensure!(
            protocol == "https" && host == "github.com" && valid_github_path(path),
            "Invalid GitHub repository"
        );
        return Ok(SourceRemote::Github { path: path.into() });
    }
    let credential_id = key
        .strip_prefix(OUR_GIT_PREFIX)
        .filter(|id| valid_our_git_credential_id(id))
        .context("Invalid Our Git credential key")?;
    ensure!(
        matches!(protocol, "http" | "https") && !host.contains(['/', '\\', '@', '?', '#']),
        "Invalid Our Git credential origin"
    );
    let our_git_remote = format!("{protocol}://{host}/{path}");
    ensure!(
        valid_our_git_remote(&our_git_remote),
        "Invalid Our Git repository"
    );
    Ok(SourceRemote::OurGit {
        our_git_remote,
        credential_id: credential_id.into(),
    })
}

fn authorized_token(key: &str, input: impl Read) -> Result<Option<String>> {
    let remote = credential_remote(key, input)?;
    let access = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(crate::system_relay::authorize_source(&remote))?;
    if key == GITHUB_TOKEN
        && access.can_write
        && let Some(user) = provider_environment::var(GITHUB_USER)?
    {
        return Ok(Some(user));
    }
    provider_environment::var(key)
}

pub fn restore(args: &[String]) -> Result<()> {
    let [path] = args else {
        bail!("Missing repository restore manifest")
    };
    let entries: Vec<Checkout> = serde_json::from_slice(&std::fs::read(path)?)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut failures = 0;
            for entry in entries {
                // Checkpoint restoration creates the recovered branch from the pristine clone.
                if let Err(error) = checkout(&entry, Uuid::nil(), Path::new(ROOT), true).await {
                    failures += 1;
                    eprintln!(
                        "Could not prepare {} for recovery: {error:#}",
                        entry.repository.full_name
                    );
                }
            }
            ensure!(
                failures == 0,
                "{failures} repositories could not be prepared for recovery"
            );
            Ok(())
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_relay_timeouts_are_retried() {
        let error = |status: u16| -> anyhow::Error {
            crate::client::CapabilityError {
                capability: "team.source.checkout".into(),
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                message: String::new(),
                code: None,
                retryable: None,
            }
            .into()
        };
        for status in [502, 503, 504] {
            assert!(super::transient(&error(status)), "{status}");
        }
        for status in [400, 403, 404, 409, 500] {
            assert!(!super::transient(&error(status)), "{status}");
        }
        assert!(!super::transient(&anyhow::anyhow!("network")));
    }

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test(start_paused = true)]
    async fn a_checkout_waits_out_a_slow_provider_attach() {
        // Production attach took 90-130 s; the old 30 polls gave up at about 30 s.
        let start = tokio::time::Instant::now();
        let ready = super::prepared(|| async move {
            Ok(if start.elapsed() < Duration::from_secs(120) {
                json!({"pending": true})
            } else {
                json!({"ready": true})
            })
        })
        .await
        .unwrap();
        assert_eq!(ready, json!({"ready": true}));

        let start = tokio::time::Instant::now();
        let error = super::prepared(|| async { Ok(json!({"pending": true})) })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("still being prepared"));
        assert!(start.elapsed() >= super::PREPARATION_WAIT);
    }

    #[tokio::test]
    async fn a_missing_credential_says_whether_studio_refused_it() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = axum::Router::new()
            .route(
                "/refused",
                axum::routing::get(|| async { axum::http::StatusCode::FORBIDDEN }),
            )
            .route(
                "/busy",
                axum::routing::get(|| async { axum::http::StatusCode::BAD_GATEWAY }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let ask = |path: &'static str| async move {
            let answer = async {
                reqwest::get(format!("http://{address}/{path}"))
                    .await?
                    .error_for_status()?;
                Ok(None)
            };
            no_credential(&answer.await)
        };
        assert_eq!(ask("refused").await, CREDENTIAL_REFUSED);
        assert_eq!(ask("busy").await, CREDENTIAL_UNANSWERED);
        server.abort();
        let _ = server.await;
        assert_eq!(ask("refused").await, CREDENTIAL_UNANSWERED);
        assert_eq!(no_credential(&Ok(None)), CREDENTIAL_ABSENT);
        assert_eq!(
            no_credential(&Err(anyhow::anyhow!("no file"))),
            CREDENTIAL_ABSENT
        );
        Ok(())
    }

    #[test]
    fn github_credential_requires_one_exact_https_repository_path() -> Result<()> {
        let valid = "protocol=https\nhost=github.com\npath=Org/repo.git\n\n";
        assert_eq!(
            serde_json::to_value(credential_remote(GITHUB_TOKEN, valid.as_bytes())?)?,
            json!({"path":"Org/repo.git"})
        );
        for invalid in [
            "protocol=http\nhost=github.com\npath=org/repo.git\n\n",
            "protocol=https\nhost=github.com:443\npath=org/repo.git\n\n",
            "protocol=https\nhost=api.github.com\npath=org/repo.git\n\n",
            "protocol=https\nhost=github.com\n\n",
            "protocol=https\nhost=github.com\npath=org/../repo.git\n\n",
            "protocol=https\nhost=github.com\npath=org/repo.git/other\n\n",
            "protocol=https\nhost=github.com\npath=org/repo%2fgit.git\n\n",
            "protocol=https\nhost=github.com\npath=org/repo.git\npath=org/other.git\n\n",
        ] {
            assert!(
                credential_remote(GITHUB_TOKEN, invalid.as_bytes()).is_err(),
                "{invalid:?}"
            );
        }
        let oversized = "x".repeat(CREDENTIAL_REQUEST_LIMIT as usize + 1);
        assert!(credential_remote(GITHUB_TOKEN, oversized.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn our_git_credential_preserves_the_exact_remote_and_alias() -> Result<()> {
        let id = "0123456789abcdef0123456789abcdef";
        let key = format!("{OUR_GIT_PREFIX}{id}");
        let valid = "protocol=http\nhost=[fd00::1]:8443\npath=git/owner/repo.git\n\n";
        assert_eq!(
            serde_json::to_value(credential_remote(&key, valid.as_bytes())?)?,
            json!({"ourGitRemote":"http://[fd00::1]:8443/git/owner/repo.git","credentialId":id})
        );
        assert!(credential_remote(&key.to_uppercase(), valid.as_bytes()).is_err());
        for invalid in [
            "protocol=ssh\nhost=git.example.test\npath=git/owner/repo.git\n\n",
            "protocol=https\nhost=git.example.test/git\npath=owner/repo.git\n\n",
            "protocol=https\nhost=user@git.example.test\npath=git/owner/repo.git\n\n",
            "protocol=https\nhost=git.example.test\npath=git/../owner/repo.git\n\n",
            "protocol=https\nhost=git.example.test\npath=git/owner/repo.git?query\n\n",
        ] {
            assert!(
                credential_remote(&key, invalid.as_bytes()).is_err(),
                "{invalid:?}"
            );
        }
        Ok(())
    }

    /// Dumb HTTP over real bare repositories exercises git clone without a gateway fixture.
    async fn serve(root: PathBuf) -> Result<(String, tokio::task::JoinHandle<()>)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let root = root.clone();
                tokio::spawn(async move {
                    let mut request = [0; 8192];
                    let Ok(size) = stream.read(&mut request).await else {
                        return;
                    };
                    let raw = String::from_utf8_lossy(&request[..size]);
                    let path = raw
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .split('?')
                        .next()
                        .unwrap_or_default()
                        .trim_start_matches('/');
                    let body = if path.split('/').all(safe_component) {
                        tokio::fs::read(root.join(path)).await.ok()
                    } else {
                        None
                    };
                    let (status, body) =
                        body.map_or(("404 Not Found", Vec::new()), |body| ("200 OK", body));
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(header.as_bytes()).await.is_ok() {
                        let _ = stream.write_all(&body).await;
                    }
                });
            }
        });
        Ok((origin, task))
    }

    async fn bare(root: &Path, name: &str) -> Result<()> {
        let work = tempfile::tempdir()?;
        git(local_git(work.path()).args(["init", "-q", "-b", "main"])).await?;
        std::fs::write(work.path().join("source.txt"), name)?;
        git(local_git(work.path()).args(["add", "source.txt"])).await?;
        git(local_git(work.path()).args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "Seed",
        ]))
        .await?;
        git(local_git(work.path()).args(["branch", "release"])).await?;
        let repository = root.join(format!("git/team/{name}.git"));
        std::fs::create_dir_all(repository.parent().context("test repository parent")?)?;
        git(Command::new("git")
            .args(["clone", "--bare"])
            .arg(work.path())
            .arg(&repository))
        .await?;
        git(local_git(&repository).arg("update-server-info")).await?;
        Ok(())
    }

    #[tokio::test]
    async fn completion_requires_the_current_commit_on_the_remote_branch() -> Result<()> {
        let host = tempfile::tempdir()?;
        let work = tempfile::tempdir()?;
        bare(host.path(), "published").await?;
        let remote = host.path().join("git/team/published.git");
        git(Command::new("git")
            .arg("clone")
            .arg(&remote)
            .arg(work.path()))
        .await?;
        ensure_repository_published(work.path()).await?;
        // A fresh checkout has nothing of its own to publish; a local edit or a commit has.
        assert!(untouched(work.path()).await);
        std::fs::write(work.path().join("draft.txt"), "not committed")?;
        assert!(!untouched(work.path()).await);
        std::fs::remove_file(work.path().join("draft.txt"))?;
        git(local_git(work.path()).args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "Unpublished change",
        ]))
        .await?;
        assert!(!untouched(work.path()).await);
        assert!(
            ensure_repository_published(work.path())
                .await
                .unwrap_err()
                .to_string()
                .contains("not published")
        );
        git(local_git(work.path()).args(["push", "origin", "HEAD"])).await?;
        ensure_repository_published(work.path()).await?;
        // A change that is on no base branch is for review; once it is merged, nothing is left.
        git(local_git(work.path()).args(["switch", "-qc", "thread"])).await?;
        std::fs::write(work.path().join("new.txt"), "new")?;
        git(local_git(work.path()).args(["add", "new.txt"])).await?;
        git(local_git(work.path()).args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "New",
        ]))
        .await?;
        assert_eq!(head(work.path()).await?.len(), 40);
        assert!(!already_merged(work.path(), Some("main")).await);
        assert!(!already_merged(work.path(), None).await);
        // The thread's work is pushed, and the checkout is back on the base: the work is named.
        let thread = Uuid::new_v4();
        let on_github = format!("system/{}-new", &thread.to_string()[..8]);
        for name in [format!("threads/{thread}"), on_github] {
            let pushed = format!("HEAD:refs/heads/{name}");
            git(local_git(work.path()).args(["push", "-q", "origin", &pushed])).await?;
            assert_eq!(left_branch(work.path(), thread).await?, None);
            for elsewhere in [["switch", "-q", "main"], ["checkout", "-q", "origin/main"]] {
                git(local_git(work.path()).args(elsewhere)).await?;
                assert!(untouched(work.path()).await);
                assert!(already_merged(work.path(), Some("main")).await);
                assert_eq!(left_branch(work.path(), thread).await?, Some(name.clone()));
                assert_eq!(left_branch(work.path(), Uuid::new_v4()).await?, None);
            }
            git(local_git(work.path()).args(["switch", "-q", "thread"])).await?;
            let gone = format!(":refs/heads/{name}");
            git(local_git(work.path()).args(["push", "-q", "origin", &gone])).await?;
        }
        let pushed = format!("HEAD:refs/heads/threads/{thread}");
        git(local_git(work.path()).args(["push", "-q", "origin", &pushed])).await?;
        git(local_git(work.path()).args(["push", "-q", "origin", "HEAD:main"])).await?;
        git(local_git(work.path()).args(["checkout", "-q", "HEAD~1"])).await?;
        assert_eq!(left_branch(work.path(), thread).await?, None, "merged");
        // A base that cannot be read says nothing about the branch.
        git(local_git(work.path()).args([
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/gone",
        ]))
        .await?;
        let unread = left_branch(work.path(), thread).await.unwrap_err();
        assert!(unread.to_string().contains("base branch"), "{unread:#}");
        git(local_git(work.path()).args(["switch", "-q", "thread"])).await?;
        assert!(already_merged(work.path(), Some("main")).await);
        assert!(!already_merged(work.path(), Some("no-such-branch")).await);
        git(local_git(work.path()).args(["switch", "-c", "unpublished-branch"])).await?;
        assert!(ensure_repository_published(work.path()).await.is_err());
        git(local_git(work.path()).args(["checkout", "--detach"])).await?;
        assert!(ensure_repository_published(work.path()).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn checks_out_siblings_on_demand_and_reuses_local_work() -> Result<()> {
        let host = tempfile::tempdir()?;
        let workspace = tempfile::tempdir()?;
        let (origin, server) = serve(host.path().to_owned()).await?;
        let request = |name: &str| Checkout {
            repository: Repository {
                provider: Provider::OurGit,
                repository_id: Uuid::new_v4().to_string(),
                full_name: format!("team/{name}"),
                default_branch: "release".into(),
                remote: Some(format!("{origin}/git/team/{name}.git")),
            },
            directory: name.into(),
            git_author: None,
        };
        let thread = Uuid::new_v4();
        bare(host.path(), "first").await?;
        let first = request("first");
        let path = checkout(&first, thread, workspace.path(), false).await?;
        assert_eq!(std::fs::read_to_string(path.join("source.txt"))?, "first");
        assert_eq!(
            git(local_git(&path).args(["symbolic-ref", "refs/remotes/origin/HEAD"])).await?,
            "refs/remotes/origin/release"
        );
        std::fs::write(path.join("source.txt"), "uncommitted edit")?;
        assert!(!workspace.path().join("second").exists());
        bare(host.path(), "second").await?;
        let second = checkout(&request("second"), thread, workspace.path(), false).await?;
        assert_eq!(path.parent(), second.parent());
        assert_eq!(
            std::fs::read_to_string(second.join("source.txt"))?,
            "second"
        );
        assert_eq!(
            checkout(&first, thread, workspace.path(), false).await?,
            path
        );
        assert_eq!(
            std::fs::read_to_string(path.join("source.txt"))?,
            "uncommitted edit"
        );
        assert_eq!(
            git(local_git(&path).args(["branch", "--show-current"])).await?,
            format!("threads/{thread}")
        );
        server.abort();
        Ok(())
    }
}
