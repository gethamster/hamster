//! A copy of an Our Git repository on another Git host. Our Git owns the base
//! branch: Studio pushes it there after each merge, fast-forward only, and never
//! reads a change back. The host's access token stays in the project secret store.
use super::{export_cache, export_errors, git::hardened, our_git::merge_tip};
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    net::{IpAddr, SocketAddr},
    process::Stdio,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

/// Fallback polling cadence for retries, recovery, and multi-replica changes.
const FALLBACK_TICK: Duration = Duration::from_secs(15);
/// Cadence for lightweight `merge_tip` checks that detect out-of-band Our Git pushes.
const OOB_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Maximum concurrent base-branch and pull request export tasks.
const MAX_CONCURRENCY: usize = 6;

/// Event-driven wakeup for the source export worker.
static EXPORT_WAKE: LazyLock<Arc<Notify>> = LazyLock::new(|| Arc::new(Notify::new()));

/// Wake the source export worker immediately when an export target is saved,
/// a base-branch merge lands, or a submission changes state.
pub(crate) fn wake() {
    EXPORT_WAKE.notify_one();
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;

/// Maximum bytes of `git` stderr inspected for error classification.
const STDERR_LIMIT: usize = 8192;

#[derive(Debug)]
pub(super) struct GitOutput {
    pub(super) code: i32,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Github,
    Gitlab,
    Bitbucket,
    Gitea,
}

impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Bitbucket => "bitbucket",
            Self::Gitea => "gitea",
        }
    }

    pub(super) fn parse(name: &str) -> Option<Self> {
        [Self::Github, Self::Gitlab, Self::Bitbucket, Self::Gitea]
            .into_iter()
            .find(|kind| kind.name() == name)
    }

    /// The user name each host expects beside an access token over HTTPS.
    fn user(self) -> &'static str {
        match self {
            Self::Github => "x-access-token",
            Self::Gitlab => "oauth2",
            Self::Bitbucket => "x-token-auth",
            Self::Gitea => "token",
        }
    }

    pub(super) fn authorization(self, token: &str) -> String {
        use base64::Engine;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{}:{token}", self.user()))
        )
    }
}

/// cargo dev opts in to a Git host on this machine; only a loopback-bound,
/// local-origin Studio honors it, as for webhooks.
pub(super) fn development(state: &AppState) -> bool {
    studio_core::env::var("STUDIO_DEV_SOURCE_EXPORT").as_deref() == Ok("loopback")
        && state.config.bind.ip().is_loopback()
        && url::Url::parse(state.config.origin()).is_ok_and(|origin| loopback_host(&origin))
}

fn loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// An HTTPS repository address with no credential in it.
pub(super) fn parse_remote(remote: &str, development: bool) -> AppResult<url::Url> {
    let invalid = || {
        AppError::Invalid(
            "Enter the repository's HTTPS address, for example https://gitlab.com/team/app.git."
                .into(),
        )
    };
    if remote.len() > 2048 {
        return Err(invalid());
    }
    let url = url::Url::parse(remote).map_err(|_| invalid())?;
    if url.scheme().starts_with("http") && (!url.username().is_empty() || url.password().is_some())
    {
        return Err(AppError::Invalid(
            concat!("The address has a user name or password. Remove it and enter only the repository's HTTPS address, for example https://gitlab.com/team/app.git. Enter the access token in ", studio_core::product_name!(), ", not in the address.").into(),
        ));
    }
    let scheme =
        url.scheme() == "https" || (development && url.scheme() == "http" && loopback_host(&url));
    if !scheme
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path().len() < 2
        || url.host_str().is_some_and(|host| host.ends_with('.'))
    {
        return Err(invalid());
    }
    Ok(url)
}

/// The checks on an address that need no network: a literal address must be public, and a
/// host name must have a domain. A host name's addresses are checked by `vetted` when the
/// access token is saved.
pub(super) fn public_host(url: &url::Url, development: bool) -> AppResult<()> {
    let refused = || {
        AppError::Invalid(
            concat!(
                studio_core::product_name!(),
                " cannot reach this address. Use a public Git host."
            )
            .into(),
        )
    };
    let public = match url.host().ok_or_else(refused)? {
        url::Host::Domain(host) => {
            development || (!host.eq_ignore_ascii_case("localhost") && host.contains('.'))
        }
        url::Host::Ipv4(ip) => allowed(ip.into(), development),
        url::Host::Ipv6(ip) => allowed(ip.into(), development),
    };
    public.then_some(()).ok_or_else(refused)
}

fn allowed(ip: IpAddr, development: bool) -> bool {
    crate::webhooks::is_public(ip) || (development && ip.is_loopback())
}

/// Every address the host has must be public. For a host name, the one checked address
/// to connect to, so a second lookup cannot change it; an address needs none.
pub(super) async fn vetted(url: &url::Url, development: bool) -> AppResult<Option<SocketAddr>> {
    let refused = || {
        AppError::Invalid(
            concat!(
                studio_core::product_name!(),
                " cannot reach this address. Use a public Git host."
            )
            .into(),
        )
    };
    let port = url.port_or_known_default().ok_or_else(refused)?;
    let literal = |ip: IpAddr| allowed(ip, development).then_some(None).ok_or_else(refused);
    let host = match url.host().ok_or_else(refused)? {
        url::Host::Domain(host) => host,
        url::Host::Ipv4(ip) => return literal(ip.into()),
        url::Host::Ipv6(ip) => return literal(ip.into()),
    };
    let addresses: Vec<SocketAddr> =
        tokio::time::timeout(QUICK, tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?
            .collect();
    if !addresses
        .iter()
        .all(|address| allowed(address.ip(), development))
    {
        return Err(refused());
    }
    let address = addresses
        .iter()
        .find(|address| address.is_ipv4())
        .or(addresses.first());
    address.copied().map(Some).ok_or_else(refused)
}

/// The Git setting that pins a host name to its checked address.
pub(super) async fn pinned(url: &url::Url, development: bool) -> AppResult<Option<String>> {
    Ok(vetted(url, development).await?.map(|address| {
        let ip = match address.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        let host = url.host_str().unwrap_or_default();
        format!("http.curloptResolve={host}:{}:{ip}", address.port())
    }))
}

/// `args` behind the pin, when the host has one.
pub(super) fn with_pin<'a>(pin: &'a Option<String>, args: &[&'a str]) -> Vec<&'a str> {
    let mut all: Vec<&str> = pin.iter().flat_map(|pin| ["-c", pin.as_str()]).collect();
    all.extend(args);
    all
}

/// The limit for a command that only lists branches, and for a fetch or a push.
pub(super) const QUICK: Duration = Duration::from_secs(30);
pub(super) const TRANSFER: Duration = Duration::from_secs(600);

/// One `git` command in `directory`; its exit code, stdout, and bounded stderr.
/// Raw stderr is only used for internal classification in `export_errors` and is never
/// stored or shown to users.
pub(super) async fn git(
    directory: &std::path::Path,
    authorization: &str,
    limit: Duration,
    args: &[&str],
) -> AppResult<GitOutput> {
    let output = tokio::time::timeout(
        // ponytail: ten minutes for a fetch or a push; raise it if large repositories time out.
        limit,
        hardened(directory, Some(authorization))
            // A host that accepts the connection and then sends nothing ends the command.
            .args([
                "-c",
                "http.lowSpeedLimit=1000",
                "-c",
                "http.lowSpeedTime=30",
            ])
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| {
        AppError::Unavailable(
            concat!(
                studio_core::product_name!(),
                " timed out while talking to the remote Git host. Try again in a few minutes."
            )
            .into(),
        )
    })?
    .map_err(|error| AppError::Internal(error.into()))?;
    let stderr_len = output.stderr.len().min(STDERR_LIMIT);
    Ok(GitOutput {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr[..stderr_len]).into_owned(),
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Pushed {
    Current(String),
    Diverged,
    Failed(String),
}

/// Push the base branch to the other host without force. The other host's branch is
/// read first: a host Hamster cannot read fails at once, and a branch that already has
/// the Our Git tip needs no fetch. When a push is needed, objects are fetched
/// incrementally into the repository's persistent bare Git cache under its per-repo mutex.
async fn push(
    repository_id: Uuid,
    our_remote: &str,
    branch: &str,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    development: bool,
) -> AppResult<Pushed> {
    let pin = pinned(remote, development).await?;
    let theirs = kind.authorization(token);
    let scratch = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
    let target = format!("refs/heads/{branch}");
    let listed = git(
        scratch.path(),
        &theirs,
        QUICK,
        &with_pin(&pin, &["ls-remote", remote.as_str(), &target]),
    )
    .await?;
    if listed.code != 0 {
        return Ok(Pushed::Failed(export_errors::classify_git_push(
            &listed.stderr,
            "",
        )));
    }
    let tip = merge_tip(our_remote, branch).await?;
    if listed.stdout.split_whitespace().next() == Some(tip.as_str()) {
        return Ok(Pushed::Current(tip));
    }
    let cache = export_cache::lock(repository_id).await;
    let tip =
        export_cache::fetch_into_cache(&cache, our_remote, &target, "refs/heads/export").await?;
    let pushed = git(
        cache.path(),
        &theirs,
        TRANSFER,
        &with_pin(
            &pin,
            &[
                "push",
                "--porcelain",
                remote.as_str(),
                &format!("refs/heads/export:{target}"),
            ],
        ),
    )
    .await;
    export_cache::finish_use(cache).await;
    let pushed = pushed?;
    Ok(outcome(pushed.code, &pushed.stdout, &pushed.stderr, tip))
}

/// Git reports a branch it would not fast-forward as `[rejected]`; a host that
/// refuses the push itself reports `[remote rejected]`, which is a failure.
fn outcome(code: i32, porcelain: &str, stderr: &str, tip: String) -> Pushed {
    if code == 0 {
        Pushed::Current(tip)
    } else if porcelain
        .lines()
        .any(|line| line.starts_with('!') && line.contains("\t[rejected]"))
    {
        Pushed::Diverged
    } else {
        Pushed::Failed(export_errors::classify_git_push(stderr, porcelain))
    }
}

fn projection(row: &sqlx::postgres::PgRow) -> Value {
    let state: String = row.get("state");
    let last_error: Option<String> = row.get("last_error");
    let detail = match state.as_str() {
        "diverged" => Some(last_error.unwrap_or_else(|| export_errors::DIVERGED.into())),
        "failed" => Some(last_error.unwrap_or_else(export_errors::push_failed)),
        _ => None,
    };
    // The base branch can be current while pull requests fail, for example with a
    // token that may push but not write pull requests.
    let pull_error: Option<String> = row.get("pull_error");
    let pulls = (row.get::<i64, _>("pulls_failing") > 0)
        .then(|| pull_error.unwrap_or_else(export_errors::pull_failed));
    json!({
        "repositoryId": row.get::<Uuid, _>("repository_id"),
        "kind": row.get::<String, _>("kind"),
        "remote": row.get::<String, _>("remote"),
        "state": state,
        "detail": detail,
        "pullRequestDetail": pulls,
        "pushedSha": row.get::<Option<String>, _>("pushed_sha"),
        "updatedAt": row.get::<chrono::DateTime<chrono::Utc>, _>("updated_at"),
    })
}

const COLUMNS: &str = "repository_id,kind,remote,state,last_error,pushed_sha,updated_at,
    (SELECT count(*) FROM source_export_pulls x
     WHERE x.repository_id=source_export_targets.repository_id AND x.failures>0) AS pulls_failing,
    (SELECT x.last_error FROM source_export_pulls x
     WHERE x.repository_id=source_export_targets.repository_id
       AND x.failures>0 AND x.last_error IS NOT NULL
     ORDER BY x.attempted_at DESC NULLS LAST LIMIT 1) AS pull_error";

/// The project's export targets, for Source status. No credential is in them.
pub(super) async fn targets(tx: &mut sqlx::PgConnection, project: Uuid) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM source_export_targets WHERE project_id=$1 ORDER BY created_at"
    ))
    .bind(project)
    .fetch_all(tx)
    .await?;
    Ok(rows.iter().map(projection).collect())
}

/// The repository must be an active Our Git repository of this project. The row lock
/// makes two first saves of one repository run one after the other.
async fn repository(
    tx: &mut sqlx::PgConnection,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
) -> AppResult<()> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT r.id FROM our_git_repositories r JOIN provider_connections c ON c.id=r.id
         JOIN projects p ON p.id=r.project_id
         WHERE r.id=$1 AND p.id=$2 AND p.org_id=$3 AND p.archived_at IS NULL
           AND c.library_id='our-git' AND c.state='active' FOR UPDATE OF r",
    )
    .bind(repository)
    .bind(project)
    .bind(org)
    .fetch_optional(tx)
    .await?;
    found.map(|_| ()).ok_or(AppError::NotFound)
}

/// An access token is printable ASCII, so it is safe in a request header.
pub(super) fn access_token(token: &str) -> AppResult<()> {
    if token.is_empty() || token.len() > 4096 || !token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(AppError::Invalid("Enter the access token.".into()));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Target {
    kind: Kind,
    remote: String,
    token: String,
}

/// Connect or replace the repository's export target. The token is checked against the
/// host before it is stored, so a wrong address or token fails here, not after a merge.
pub(super) async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<Target>,
) -> AppResult<Json<Value>> {
    save_in(
        &state,
        user,
        org,
        project,
        id,
        input.kind,
        &input.remote,
        &input.token,
    )
    .await
    .map(Json)
}

/// What `save` does, for a caller that already holds the member's identity.
#[allow(clippy::too_many_arguments)]
pub(super) async fn save_in(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    kind: Kind,
    remote: &str,
    token: &str,
) -> AppResult<Value> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    if !secret_store::available() {
        return Err(AppError::Unavailable(
            "This installation has no credential storage, so it cannot keep an access token for another Git host.".into(),
        ));
    }
    access_token(token)?;
    let development = development(state);
    let remote = parse_remote(remote, development)?;
    let pin = pinned(&remote, development).await?;
    let scratch = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
    let checked = git(
        scratch.path(),
        &kind.authorization(token),
        QUICK,
        &with_pin(&pin, &["ls-remote", "--heads", remote.as_str()]),
    )
    .await?;
    if checked.code != 0 {
        return Err(AppError::Invalid(export_errors::classify_git_read(
            &checked.stderr,
        )));
    }
    // A repository that is not this project's fails before any token is stored.
    repository(&mut *state.pool.acquire().await?, org, project, id).await?;
    let reference = secret_store::store(project, Uuid::new_v4(), token).await?;
    let stored = store(state, &user, org, project, id, kind, &remote, &reference).await;
    let revoke = match &stored {
        // The replaced token is unreachable now; a save that failed keeps the old one.
        Ok((_, prior)) => prior.clone(),
        Err(_) => Some(reference),
    };
    if let Some(unused) = revoke {
        // A failed revoke only leaves an unreachable token stored.
        if let Err(error) = secret_store::revoke(project, &unused).await {
            tracing::warn!(%error, "an unused source export token was not revoked");
        }
    }
    let value = stored?.0;
    wake();
    Ok(value)
}

/// Record the target in one transaction; returns it with the reference it replaced.
#[allow(clippy::too_many_arguments)]
async fn store(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    kind: Kind,
    remote: &url::Url,
    reference: &str,
) -> AppResult<(Value, Option<String>)> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    repository(&mut tx, org, project, id).await?;
    let prior: Option<String> = sqlx::query_scalar(
        "SELECT secret_reference FROM source_export_targets WHERE repository_id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    // The pull requests of a replaced target are on the old host. A new token for the
    // same repository keeps them, so they still close.
    sqlx::query(
        "DELETE FROM source_export_pulls x USING source_export_targets t
         WHERE x.repository_id=$1 AND t.repository_id=x.repository_id
           AND (t.kind<>$2 OR t.remote<>$3)",
    )
    .bind(id)
    .bind(kind.name())
    .bind(remote.as_str())
    .execute(&mut *tx)
    .await?;
    // A new token for the same remote clears pull request backoff and stale errors so
    // previously failing pull requests retry right away.
    sqlx::query(
        "UPDATE source_export_pulls SET failures=0,last_error=NULL,attempted_at=NULL,updated_at=now()
         WHERE repository_id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let row = sqlx::query(&format!(
        "INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by)
         VALUES($1,$2,$3,$4,$5,$6)
         ON CONFLICT(repository_id) DO UPDATE SET kind=excluded.kind,remote=excluded.remote,
           secret_reference=excluded.secret_reference,state='pending',last_error=NULL,pushed_sha=NULL,
           revision_sha=NULL,attempted_at=NULL,failures=0,claimed_until=NULL,updated_at=now()
         RETURNING {COLUMNS}"
    ))
    .bind(id)
    .bind(project)
    .bind(kind.name())
    .bind(remote.as_str())
    .bind(reference)
    .bind(user.user_id)
    .fetch_one(&mut *tx)
    .await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        user.user_id,
        project,
        "source.export.save",
        json!({"repositoryId":id,"kind":kind.name(),"remote":remote.as_str()}),
    )
    .await?;
    tx.commit().await?;
    Ok((projection(&row), prior))
}

pub(super) async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    remove_in(&state, user, org, project, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove the repository's export target and revoke its token. The repository on the
/// other host is not changed.
pub(super) async fn remove_in(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let reference: Option<String> = sqlx::query_scalar(
        "DELETE FROM source_export_targets t USING projects p
         WHERE t.repository_id=$1 AND t.project_id=$2 AND p.id=t.project_id AND p.org_id=$3
         RETURNING t.secret_reference",
    )
    .bind(id)
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    let reference = reference.ok_or(AppError::NotFound)?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        user.user_id,
        project,
        "source.export.remove",
        json!({"repositoryId":id}),
    )
    .await?;
    tx.commit().await?;
    if let Err(error) = secret_store::revoke(project, &reference).await {
        tracing::warn!(%error, "a removed source export token was not revoked");
    }
    export_cache::remove(id).await;
    Ok(())
}

/// Admin-only explicit one-shot force-with-lease push of Our Git's base branch to recover
/// a `diverged` remote target. Normal automatic reconciliation NEVER calls this function.
async fn force_push_base(
    repository_id: Uuid,
    our_remote: &str,
    branch: &str,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    development: bool,
) -> AppResult<(String, Option<String>)> {
    let pin = pinned(remote, development).await?;
    let theirs = kind.authorization(token);
    let scratch = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
    let target = format!("refs/heads/{branch}");
    let listed = git(
        scratch.path(),
        &theirs,
        QUICK,
        &with_pin(&pin, &["ls-remote", remote.as_str(), &target]),
    )
    .await?;
    if listed.code != 0 {
        return Err(AppError::Invalid(export_errors::classify_git_read(
            &listed.stderr,
        )));
    }
    let remote_sha = listed
        .stdout
        .split_whitespace()
        .next()
        .map(str::to_owned);
    let cache = export_cache::lock(repository_id).await;
    let tip =
        export_cache::fetch_into_cache(&cache, our_remote, &target, "refs/heads/export").await?;
    let lease_arg = match remote_sha.as_deref() {
        Some(sha) => format!("--force-with-lease={target}:{sha}"),
        None => format!("--force-with-lease={target}:"),
    };
    let pushed = git(
        cache.path(),
        &theirs,
        TRANSFER,
        &with_pin(
            &pin,
            &[
                "push",
                "--porcelain",
                &lease_arg,
                remote.as_str(),
                &format!("refs/heads/export:{target}"),
            ],
        ),
    )
    .await?;
    if pushed.code == 0 {
        Ok((tip, remote_sha))
    } else {
        Err(AppError::Invalid(export_errors::classify_git_force_push(
            &pushed.stderr,
            &pushed.stdout,
        )))
    }
}

pub(super) async fn force_sync(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    force_sync_in(&state, user, org, project, id)
        .await
        .map(Json)
}

/// Admin-only (`manage_org`) explicit recovery for a `diverged` export target: overwrites
/// the remote base branch with Our Git's current tip using `--force-with-lease`, resets the
/// target to `current`, and records a `source.export.force_sync` audit event.
pub(super) async fn force_sync_in(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let row = sqlx::query(
        "SELECT t.kind,t.remote,t.secret_reference,t.state,t.claimed_until,
                r.base_branch,c.public_config->>'remote' AS our_remote,
                latest.commit_sha AS latest_merged_sha
         FROM source_export_targets t
         JOIN our_git_repositories r ON r.id=t.repository_id AND r.selected
         JOIN projects p ON p.id=t.project_id AND p.archived_at IS NULL
         JOIN provider_connections c ON c.id=r.id AND c.library_id='our-git' AND c.state='active'
         LEFT JOIN LATERAL (
           SELECT m.commit_sha FROM source_merged_revisions m
           WHERE m.project_id=t.project_id AND m.provider='our_git'
             AND m.repository_id=t.repository_id::text
             AND m.branch_ref='refs/heads/'||r.base_branch
           ORDER BY m.observed_at DESC,m.id DESC LIMIT 1
         ) latest ON true
         WHERE t.repository_id=$1 AND t.project_id=$2 AND p.org_id=$3
         FOR UPDATE OF t",
    )
    .bind(id)
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;

    let current_state: String = row.get("state");
    if current_state != "diverged" {
        return Err(AppError::Conflict(
            "This remote repository is not diverged.".into(),
        ));
    }
    let claimed_until: Option<chrono::DateTime<chrono::Utc>> = row.get("claimed_until");
    if claimed_until.is_some_and(|until| until > chrono::Utc::now()) {
        return Err(AppError::Conflict(
            "A sync is already in progress for this remote repository. Try again in a moment."
                .into(),
        ));
    }
    let lease: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE source_export_targets
         SET claimed_until=now() + interval '15 minutes',updated_at=now()
         WHERE repository_id=$1
         RETURNING claimed_until",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    let kind_name: String = row.get("kind");
    let remote_str: String = row.get("remote");
    let secret_reference: String = row.get("secret_reference");
    let base_branch: String = row.get("base_branch");
    let our_remote: Option<String> = row.get("our_remote");
    let latest_merged_sha: Option<String> = row.get("latest_merged_sha");

    let push_outcome = async {
        let development = development(state);
        let kind = Kind::parse(&kind_name).ok_or(AppError::Forbidden)?;
        let remote_url = parse_remote(&remote_str, development)?;
        let our_remote = our_remote.ok_or(AppError::Forbidden)?;
        let token = secret_store::read(project, &secret_reference).await?;
        let (tip, replaced_remote_sha) = force_push_base(
            id,
            &our_remote,
            &base_branch,
            kind,
            &remote_url,
            &token,
            development,
        )
        .await?;
        Ok::<_, AppError>((kind, remote_url, tip, replaced_remote_sha))
    }
    .await;

    let (kind, remote_url, tip, replaced_remote_sha) = match push_outcome {
        Ok(ok) => ok,
        Err(error) => {
            let _ = sqlx::query(
                "UPDATE source_export_targets
                 SET claimed_until=NULL,attempted_at=now(),updated_at=now()
                 WHERE repository_id=$1 AND claimed_until=$2",
            )
            .bind(id)
            .bind(lease)
            .execute(&state.pool)
            .await;
            return Err(error);
        }
    };

    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let updated = sqlx::query(&format!(
        "UPDATE source_export_targets
         SET state='current',last_error=NULL,attempted_at=now(),updated_at=now(),
             claimed_until=NULL,failures=0,pushed_sha=$2,
             revision_sha=COALESCE($3,revision_sha)
         WHERE repository_id=$1 AND secret_reference=$4 AND claimed_until=$5
         RETURNING {COLUMNS}"
    ))
    .bind(id)
    .bind(&tip)
    .bind(&latest_merged_sha)
    .bind(&secret_reference)
    .bind(lease)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::Conflict(
            "The remote repository target changed during force-sync. Refresh and try again.".into(),
        )
    })?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        user.user_id,
        project,
        "source.export.force_sync",
        json!({
            "repositoryId": id,
            "kind": kind.name(),
            "remote": remote_url.as_str(),
            "pushedSha": tip,
            "replacedRemoteSha": replaced_remote_sha,
        }),
    )
    .await?;
    tx.commit().await?;
    wake();
    Ok(projection(&updated))
}

/// Drops the semaphore permit *before* waking the coordinator so a woken loop
/// is guaranteed to see the freed slot, even if the spawned task panics.
struct PermitWake {
    permit: Option<OwnedSemaphorePermit>,
    wake: Arc<Notify>,
}

impl Drop for PermitWake {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.wake.notify_one();
    }
}

struct FlagGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

/// Event-driven export worker with bounded concurrency, a 15-second fallback
/// tick for retries/recovery, and periodic lightweight out-of-band Our Git tip
/// detection.
pub(super) async fn run(state: &AppState) {
    run_with(
        state,
        EXPORT_WAKE.clone(),
        FALLBACK_TICK,
        OOB_CHECK_INTERVAL,
        MAX_CONCURRENCY,
    )
    .await;
}

pub(super) async fn run_with(
    state: &AppState,
    wake: Arc<Notify>,
    fallback_tick: Duration,
    oob_interval: Duration,
    max_concurrency: usize,
) {
    let semaphore = Arc::new(Semaphore::new(max_concurrency.max(1)));
    let oob_running = Arc::new(AtomicBool::new(false));
    let mut last_oob_check = tokio::time::Instant::now();
    let mut next_fallback = tokio::time::Instant::now() + fallback_tick;

    export_cache::schedule_sweep_if_due(Duration::ZERO, Some(state.pool.clone()));

    loop {
        // Register the wake listener *before* querying Postgres so a `wake()`
        // racing with our DB queries is never missed.
        let notified = wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        // Drain due base-branch exports and due PR updates in parallel up to
        // `max_concurrency`. Each claim sets a 30-minute Postgres lease before
        // returning, so concurrent tasks never fight over the same repo or PR.
        let mut base_empty = false;
        let mut pulls_empty = false;
        while !base_empty || !pulls_empty {
            let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                break;
            };
            if !base_empty {
                match claim_base(state).await {
                    Ok(Some(claimed)) => {
                        let task_state = state.clone();
                        let guard = PermitWake {
                            permit: Some(permit),
                            wake: wake.clone(),
                        };
                        tokio::spawn(async move {
                            let _guard = guard;
                            if let Err(error) = execute_base(&task_state, claimed).await {
                                tracing::warn!(%error, "a source export remains pending");
                            }
                        });
                        continue;
                    }
                    Ok(None) => base_empty = true,
                    Err(error) => {
                        tracing::warn!(%error, "a source export claim failed");
                        base_empty = true;
                    }
                }
            }
            if !pulls_empty {
                match super::export_pulls::claim(state).await {
                    Ok(Some(claimed)) => {
                        let task_state = state.clone();
                        let guard = PermitWake {
                            permit: Some(permit),
                            wake: wake.clone(),
                        };
                        tokio::spawn(async move {
                            let _guard = guard;
                            if let Err(error) =
                                super::export_pulls::execute(&task_state, claimed).await
                            {
                                tracing::warn!(
                                    %error,
                                    "a pull request on another Git host remains pending"
                                );
                            }
                        });
                        continue;
                    }
                    Ok(None) => pulls_empty = true,
                    Err(error) => {
                        tracing::warn!(%error, "a pull request export claim failed");
                        pulls_empty = true;
                    }
                }
            }
            drop(permit);
        }

        // Spawn a non-blocking periodic check for out-of-band Our Git pushes
        // on idle `'current'` targets.
        if last_oob_check.elapsed() >= oob_interval
            && oob_running
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            last_oob_check = tokio::time::Instant::now();
            let oob_state = state.clone();
            let oob_wake = wake.clone();
            let flag = FlagGuard {
                flag: oob_running.clone(),
            };
            tokio::spawn(async move {
                let _flag = flag;
                if let Err(error) = check_out_of_band_pushes(&oob_state, &oob_wake).await {
                    tracing::warn!(%error, "out-of-band Our Git export check failed");
                }
            });
        }

        // Run periodic cache maintenance (orphan pruning, idle-TTL, and LRU size-cap eviction)
        // in the background.
        export_cache::schedule_sweep_if_due(
            export_cache::sweep_interval(),
            Some(state.pool.clone()),
        );

        let now = tokio::time::Instant::now();
        if next_fallback <= now {
            next_fallback = now + fallback_tick;
        }
        let sleep_until = if oob_running.load(Ordering::Acquire) {
            next_fallback
        } else {
            next_fallback.min(last_oob_check + oob_interval)
        };
        let _ = tokio::time::timeout_at(sleep_until, notified).await;
    }
}

/// Lightweight check for commits pushed directly to Our Git's base branch outside a
/// Hamster merge. Compares each idle `'current'` target's Our Git tip via `merge_tip`
/// against `pushed_sha`; when the tip has moved, marks the target `'pending'` and wakes
/// the export worker so it mirrors fast-forward-only (preserving `diverged` detection).
pub(super) async fn check_out_of_band_pushes(state: &AppState, wake: &Notify) -> AppResult<usize> {
    let rows = sqlx::query(
        "SELECT t.repository_id,t.pushed_sha,r.base_branch,
                c.public_config->>'remote' AS our_remote
         FROM source_export_targets t
         JOIN our_git_repositories r ON r.id=t.repository_id AND r.selected
         JOIN projects p ON p.id=t.project_id AND p.archived_at IS NULL
         JOIN provider_connections c ON c.id=r.id AND c.state='active'
         WHERE t.state='current'
           AND (t.claimed_until IS NULL OR t.claimed_until < now())
         ORDER BY t.attempted_at NULLS FIRST",
    )
    .fetch_all(&state.pool)
    .await?;

    let mut marked = 0usize;
    for row in rows {
        let repository_id: Uuid = row.get("repository_id");
        let pushed_sha: Option<String> = row.get("pushed_sha");
        let base_branch: String = row.get("base_branch");
        let Some(our_remote) = row.get::<Option<String>, _>("our_remote") else {
            continue;
        };
        let tip = match merge_tip(&our_remote, &base_branch).await {
            Ok(tip) => tip,
            Err(error) => {
                tracing::warn!(
                    %error,
                    %repository_id,
                    "out-of-band Our Git tip check skipped for repository"
                );
                continue;
            }
        };
        if pushed_sha.as_deref() == Some(tip.as_str()) {
            continue;
        }
        let updated = sqlx::query(
            "UPDATE source_export_targets
             SET state='pending',updated_at=now()
             WHERE repository_id=$1
               AND state='current'
               AND pushed_sha IS NOT DISTINCT FROM $2
               AND (claimed_until IS NULL OR claimed_until < now())",
        )
        .bind(repository_id)
        .bind(&pushed_sha)
        .execute(&state.pool)
        .await?;
        if updated.rows_affected() > 0 {
            marked += 1;
        }
    }
    if marked > 0 {
        wake.notify_one();
    }
    Ok(marked)
}

/// Claim one due base-branch export row under a 30-minute lease using
/// `FOR UPDATE OF t SKIP LOCKED` so concurrent workers never claim the same repository.
async fn claim_base(state: &AppState) -> AppResult<Option<sqlx::postgres::PgRow>> {
    let row = sqlx::query(
        "WITH due AS (
           SELECT t.repository_id,r.base_branch,c.public_config->>'remote' AS our_remote,
                  latest.commit_sha
           FROM source_export_targets t
           JOIN our_git_repositories r ON r.id=t.repository_id AND r.selected
           JOIN projects p ON p.id=t.project_id AND p.archived_at IS NULL
           JOIN provider_connections c ON c.id=r.id AND c.state='active'
           LEFT JOIN LATERAL (
             SELECT m.commit_sha FROM source_merged_revisions m
             WHERE m.project_id=t.project_id AND m.provider='our_git'
               AND m.repository_id=t.repository_id::text
               AND m.branch_ref='refs/heads/'||r.base_branch
             ORDER BY m.observed_at DESC,m.id DESC LIMIT 1
           ) latest ON true
           WHERE (t.claimed_until IS NULL OR t.claimed_until < now())
             AND (t.state<>'current' OR latest.commit_sha IS DISTINCT FROM t.revision_sha)
             AND (t.state='pending' OR t.attempted_at IS NULL OR t.attempted_at <= now() - CASE t.state
                   WHEN 'diverged' THEN interval '10 minutes'
                   WHEN 'failed' THEN interval '30 seconds' * power(2, least(t.failures,7))
                   ELSE interval '0' END)
           ORDER BY t.attempted_at NULLS FIRST
           FOR UPDATE OF t SKIP LOCKED LIMIT 1
         )
         UPDATE source_export_targets t SET claimed_until=now() + interval '30 minutes'
         FROM due WHERE t.repository_id=due.repository_id
         RETURNING t.repository_id,t.project_id,t.kind,t.remote,t.secret_reference,
                   due.base_branch,due.our_remote,due.commit_sha",
    )
    .fetch_optional(&state.pool)
    .await?;
    Ok(row)
}

/// Execute one previously claimed base-branch export and release its lease.
async fn execute_base(state: &AppState, row: sqlx::postgres::PgRow) -> AppResult<()> {
    let pushed = attempt(&row, development(state)).await;
    let (state_name, tip, last_error) = match &pushed {
        Ok(Pushed::Current(tip)) => ("current", Some(tip.as_str()), None),
        Ok(Pushed::Diverged) => ("diverged", None, Some(export_errors::DIVERGED.to_owned())),
        Ok(Pushed::Failed(detail)) => ("failed", None, Some(detail.clone())),
        Err(error) => (
            "failed",
            None,
            Some(export_errors::classify_app_error(
                error,
                export_errors::push_failed,
            )),
        ),
    };
    // Only a completed push records the revision, so a failure is tried again. A target
    // that was replaced during the push keeps its new, pending state.
    sqlx::query(
        "UPDATE source_export_targets SET state=$2,last_error=$6,attempted_at=now(),updated_at=now(),
           claimed_until=NULL,failures=CASE WHEN $2='failed' THEN failures+1 ELSE 0 END,
           pushed_sha=COALESCE($3,pushed_sha),
           revision_sha=CASE WHEN $3 IS NULL THEN revision_sha ELSE $4 END
         WHERE repository_id=$1 AND secret_reference=$5",
    )
    .bind(row.get::<Uuid, _>("repository_id"))
    .bind(state_name)
    .bind(tip)
    .bind(row.get::<Option<String>, _>("commit_sha"))
    .bind(row.get::<String, _>("secret_reference"))
    .bind(last_error)
    .execute(&state.pool)
    .await?;
    pushed.map(|_| ())
}

/// A new target is pushed at once. After that, a push follows each merged revision or
/// out-of-band Our Git tip advance. A failed push is retried after one minute, then two,
/// up to about an hour; a diverged branch every ten minutes. The claim is a lease, so no
/// transaction is open during the push and a Studio that stops mid-push releases the
/// target when the lease ends.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn reconcile(state: &AppState) -> AppResult<()> {
    let Some(row) = claim_base(state).await? else {
        return Ok(());
    };
    execute_base(state, row).await
}

async fn attempt(row: &sqlx::postgres::PgRow, development: bool) -> AppResult<Pushed> {
    let kind = Kind::parse(row.get("kind")).ok_or(AppError::Forbidden)?;
    let remote = parse_remote(row.get("remote"), development)?;
    let our_remote: Option<String> = row.get("our_remote");
    let our_remote = our_remote.ok_or(AppError::Forbidden)?;
    let token = secret_store::read(row.get("project_id"), row.get("secret_reference")).await?;
    push(
        row.get("repository_id"),
        &our_remote,
        row.get("base_branch"),
        kind,
        &remote,
        &token,
        development,
    )
    .await
}
