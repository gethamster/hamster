//! Create only operation-owned repositories, then reuse Source enrollment.
use super::{git::Checkout, our_git};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Creation {
    operation_id: Uuid,
    name: String,
    #[serde(default = "default_branch")]
    base_branch: String,
    /// Copy this branch from a repository on another Git host, not a first commit.
    from: Option<super::import_remote::Import>,
}
fn default_branch() -> String {
    "main".into()
}

pub(super) fn available() -> bool {
    our_git::configured_base().is_some()
        && [
            "STUDIO_OUR_GIT_MERGE_TOKEN",
            "STUDIO_OUR_GIT_DELIVERY_TOKEN",
        ]
        .iter()
        .all(|name| studio_core::env::var_os(name).is_some_and(|value| !value.is_empty()))
}
fn name(input: &str) -> AppResult<String> {
    let name = input.trim().to_ascii_lowercase();
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || !name.as_bytes()[0].is_ascii_alphanumeric()
    {
        return Err(AppError::Invalid("Use a repository name of 1–64 letters, numbers, hyphens, or underscores, starting with a letter or number.".into()));
    }
    Ok(name)
}
fn credential(key: &str) -> AppResult<String> {
    let token = studio_core::env::var(key).map_err(|_| {
        AppError::Unavailable("Our Git is not configured for this installation.".into())
    })?;
    if token.is_empty() || token.len() > 65536 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(AppError::Unavailable(
            "Studio cannot use the Our Git setup. Ask an administrator to check it.".into(),
        ));
    }
    Ok(token)
}
struct Host {
    http: reqwest::Client,
    base: url::Url,
    token: String,
}
impl Host {
    fn new() -> AppResult<Self> {
        Self::at(our_git::installation_base()?)
    }
    /// The Our Git base a stored remote was enrolled under: the remote without
    /// its `<owner>/<repository>.git` tail, so a path prefix such as `/git/` is kept.
    fn for_remote(remote: &str, full_name: &str) -> AppResult<Self> {
        let invalid = || {
            AppError::Unavailable(
                "Studio cannot use the saved Our Git address. Reconnect the source in Settings."
                    .into(),
            )
        };
        let mut base = url::Url::parse(remote).map_err(|_| invalid())?;
        let path = base
            .path()
            .strip_suffix(&format!("{full_name}.git"))
            .filter(|prefix| prefix.ends_with('/'))
            .ok_or_else(invalid)?
            .to_owned();
        base.set_path(&path);
        Self::at(base)
    }
    fn at(base: url::Url) -> AppResult<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::Internal(e.into()))?;
        Ok(Self {
            http,
            base: our_git::internal_url(&base),
            token: credential("STUDIO_OUR_GIT_MERGE_TOKEN")?,
        })
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> AppResult<reqwest::Response> {
        let mut auth =
            reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                AppError::Unavailable(
                    "Studio cannot use the Our Git setup. Ask an administrator to check it.".into(),
                )
            })?;
        auth.set_sensitive(true);
        let url = self
            .base
            .join(path.trim_start_matches('/'))
            .map_err(|_| AppError::Invalid("Use a repository name of 1–64 letters, numbers, hyphens, or underscores, starting with a letter or number.".into()))?;
        let mut request = self
            .http
            .request(method, url)
            .header(reqwest::header::AUTHORIZATION, auth);
        if let Some(body) = body {
            request = request.json(body);
        }
        request.send().await.map_err(|_| {
            AppError::Unavailable("Our Git is unavailable. Retry this operation.".into())
        })
    }
    async fn json(&self, path: &str, token: &str) -> AppResult<Value> {
        let response = self.request(Method::GET, path, token, None).await?;
        Self::body(response).await
    }
    /// The repository's policy, or `None` when the host has no such repository.
    async fn policy(&self, path: &str) -> AppResult<Option<Value>> {
        let response = self.request(Method::GET, path, &self.token, None).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Self::body(response).await.map(Some)
    }
    async fn body(mut response: reqwest::Response) -> AppResult<Value> {
        if response.status() != StatusCode::OK {
            return Err(AppError::Unavailable(
                "Our Git refused the request. Ask an Our Git administrator to check your access."
                    .into(),
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| AppError::Unavailable("Our Git stopped responding. Try again.".into()))?
        {
            if bytes.len() + chunk.len() > 65536 {
                return Err(AppError::Unavailable(
                    "Our Git sent more data than Studio can read. Ask an administrator for help."
                        .into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| {
            AppError::Unavailable("Our Git sent a response Studio cannot read. Ask an administrator to check Our Git.".into())
        })
    }
    async fn principal(&self, token: &str) -> AppResult<String> {
        let value = self.json("api/v1/me", token).await?;
        let name = value["principal"].as_str().unwrap_or("");
        if value["anonymous"] != false || value["write"] != true || !literal_principal(name) {
            return Err(AppError::Unavailable(
                "Our Git cannot create the repository with this account. Ask an administrator to check the Our Git setup.".into(),
            ));
        }
        Ok(name.into())
    }
}
fn literal_principal(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('@')
        && !name.to_ascii_lowercase().starts_with("group:")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:.@".contains(&b))
}
/// The base branch: only the Source principal creates or advances it, nobody deletes
/// it, and no branch is force-pushed. `threads/*` is kept for delivery sandboxes: only the
/// delivery and Source principals create, move or delete it, so a member's push (the
/// `member` principal) is refused there by the Git service too.
fn rules(branch: &str, principal: &str, delivery: &str) -> Vec<Value> {
    let mut rules = rules_before_threads(branch, principal);
    rules.push(json!({"name":"system-source-threads","match":{"refs":["refs/heads/threads/**"]},"effect":{"protect":{"restricts":["create","update","delete"],"bypass":[principal,delivery]}}}));
    rules
}
/// The rules creation set before `system-source-threads` existed.
fn rules_before_threads(branch: &str, principal: &str) -> Vec<Value> {
    let base = format!("refs/heads/{branch}");
    vec![
        json!({"name":"system-source-main","match":{"refs":[base]},"effect":{"protect":{"restricts":["create","update"],"bypass":[principal]}}}),
        json!({"name":"system-source-no-delete","match":{"refs":[base]},"effect":{"protect":{"restricts":["delete"],"bypass":[]}}}),
        json!({"name":"system-source-no-force","match":{"refs":["refs/heads/**"]},"effect":{"protect":{"restricts":["force-push"],"bypass":[]}}}),
    ]
}
/// The Source principal of `policy` when it holds exactly the rules creation set before
/// `system-source-no-delete` existed (the base-branch rule also restricted deleting it), or
/// before `system-source-threads` existed, with one literal principal's bypass, and no other
/// rule or group. Studio records no
/// principal, so that bypass names whichever Source principal creation then used,
/// which may since have rotated.
fn legacy(policy: &Value, branch: &str) -> Option<String> {
    let principal = bypass_principal(policy)?;
    let legacy = [
        json!({"name":"system-source-main","match":{"refs":[format!("refs/heads/{branch}")]},"effect":{"protect":{"restricts":["create","update","delete"],"bypass":[principal]}}}),
        json!({"name":"system-source-no-force","match":{"refs":["refs/heads/**"]},"effect":{"protect":{"restricts":["force-push"],"bypass":[]}}}),
    ];
    let earlier = rules_before_threads(branch, &principal);
    [&legacy[..], &earlier[..]]
        .into_iter()
        .any(|rules| {
            protected(policy, rules)
                && policy["rules"]
                    .as_array()
                    .is_some_and(|found| found.len() == rules.len())
                && policy["groups"].as_array().is_some_and(Vec::is_empty)
        })
        .then_some(principal)
}
/// The one literal principal the base-branch rule of `policy` lets through.
fn bypass_principal(policy: &Value) -> Option<String> {
    policy["rules"]
        .as_array()?
        .iter()
        .find(|rule| rule["name"] == "system-source-main")?["effect"]["protect"]["bypass"]
        .as_array()
        .filter(|bypass| bypass.len() == 1)?[0]
        .as_str()
        .filter(|name| literal_principal(name))
        .map(str::to_owned)
}
fn protected(policy: &Value, expected: &[Value]) -> bool {
    policy["version"] == 1
        && expected.iter().all(|wanted| {
            let Some(found) = policy["rules"]
                .as_array()
                .and_then(|rules| rules.iter().find(|rule| rule["name"] == wanted["name"]))
            else {
                return false;
            };
            found["mode"].is_null()
                && found["match"]["refs"] == wanted["match"]["refs"]
                && ["principals", "paths"]
                    .iter()
                    .all(|key| found["match"][key].is_null() || found["match"][key] == json!([]))
                && found["effect"]["protect"]["restricts"]
                    == wanted["effect"]["protect"]["restricts"]
                && found["effect"]["protect"]["bypass"] == wanted["effect"]["protect"]["bypass"]
        })
}
/// What [`protect`] found and did.
#[derive(Debug, PartialEq, Eq)]
enum Protection {
    /// The host has no such repository.
    Absent,
    /// The policy already held [`rules`]; it was only read.
    Protected,
    /// An empty policy (`previous: None`), or the [`legacy`] rules written for
    /// `previous`, were replaced with [`rules`].
    Replaced { previous: Option<String> },
}

/// Protects a Studio-created repository's base branch: a protected policy stays, and
/// an empty one or the rules creation once set ([`legacy`]) get [`rules`]. Any other
/// policy is preserved as a conflict.
async fn protect(
    host: &Host,
    path: &str,
    branch: &str,
    principal: &str,
    delivery: &str,
) -> AppResult<Protection> {
    let policy_path = format!("{path}/policy");
    let required = rules(branch, principal, delivery);
    let Some(policy) = host.policy(&policy_path).await? else {
        return Ok(Protection::Absent);
    };
    if protected(&policy, &required) {
        return Ok(Protection::Protected);
    }
    let empty = policy["rules"].as_array().is_some_and(Vec::is_empty)
        && policy["groups"].as_array().is_some_and(Vec::is_empty);
    let previous = legacy(&policy, branch);
    if !empty && previous.is_none() {
        return Err(AppError::Conflict(
            "Repository policy changed. Existing rules were preserved.".into(),
        ));
    }
    let response = host
        .request(
            Method::PUT,
            &policy_path,
            &host.token,
            Some(&json!({"version":1,"groups":[],"rules":required})),
        )
        .await?;
    if !response.status().is_success()
        || !protected(&host.json(&policy_path, &host.token).await?, &required)
    {
        return Err(AppError::Unavailable(
            "Could not protect the repository. Retry this operation.".into(),
        ));
    }
    Ok(Protection::Replaced { previous })
}

/// How long a convergence pass waits before retrying repositories it could not reach.
const CONVERGE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// A repository Studio created (its connection's slot is `source-create-<id>`) whose
/// policy Studio has not checked since migration 0121: creation sets
/// `policy_checked_at` once it has protected the repository, and so does a pass.
const UNCHECKED: &str = "r.policy_checked_at IS NULL AND p.slot='source-create-'||r.id::text";

/// Gives repositories Studio created before migration 0121 the base-branch rules
/// creation now sets, through [`protect`]: the legacy rule is replaced, and any policy
/// an operator changed is preserved. Studio runs this after it starts, beside its other
/// work, until a pass leaves no repository [`UNCHECKED`]; then it stops, because
/// creation checks every later one itself. Once every repository has been checked, a
/// start costs one query.
pub async fn converge_policies(state: AppState) {
    let mut interval = tokio::time::interval(CONVERGE_RETRY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match converge_pass(&state.pool).await {
            Ok(pass) => {
                if pass != Convergence::default() {
                    tracing::info!(
                        protected = pass.protected,
                        rotated = pass.rotated,
                        preserved = pass.preserved,
                        absent = pass.absent,
                        pending = pass.pending,
                        "Checked the policies of Our Git repositories created before migration 0121"
                    );
                }
                if pass.pending == 0 {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Checking Our Git repository policies from before migration 0121 pending");
            }
        }
    }
}

/// One pass over the unchecked repositories: those now protected (`rotated` of them
/// held the legacy rule of a Source principal Studio no longer uses), those whose
/// changed policy was preserved, those the host no longer has, and those left
/// unchecked because the check failed (`pending`; the next pass retries them).
#[derive(Debug, Default, PartialEq, Eq)]
struct Convergence {
    protected: u64,
    rotated: u64,
    preserved: u64,
    absent: u64,
    pending: u64,
}

async fn converge_pass(pool: &sqlx::PgPool) -> AppResult<Convergence> {
    let repositories: Vec<(Uuid, String, String, Option<String>)> = sqlx::query_as(&format!(
        "SELECT r.id,r.full_name,r.base_branch,p.public_config->>'remote' FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE {UNCHECKED}"
    ))
    .fetch_all(pool)
    .await?;
    let mut pass = Convergence::default();
    for (id, full_name, branch, remote) in repositories {
        match converge_one(remote.as_deref().unwrap_or_default(), &full_name, &branch).await {
            Ok((
                principal,
                Protection::Replaced {
                    previous: Some(previous),
                },
            )) if previous != principal => {
                tracing::info!(repository_id = %id, previous_principal = %previous, %principal, "Replaced the legacy Our Git base-branch rule of a previous Source principal");
                pass.protected += 1;
                pass.rotated += 1;
            }
            Ok((_, Protection::Absent)) => pass.absent += 1,
            Ok(_) => pass.protected += 1,
            Err(AppError::Conflict(_)) => {
                tracing::warn!(repository_id = %id, "Our Git repository policy was changed; Studio preserved it");
                pass.preserved += 1;
            }
            Err(error) => {
                tracing::warn!(repository_id = %id, %error, "Our Git repository policy check pending");
                pass.pending += 1;
                continue;
            }
        }
        checked(pool, id).await?;
    }
    Ok(pass)
}

async fn checked(pool: &sqlx::PgPool, repository: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE our_git_repositories SET policy_checked_at=now() WHERE id=$1")
        .bind(repository)
        .execute(pool)
        .await?;
    Ok(())
}

/// The current Source principal, and what [`protect`] did with the repository's policy.
async fn converge_one(
    remote: &str,
    full_name: &str,
    branch: &str,
) -> AppResult<(String, Protection)> {
    let host = Host::for_remote(remote, full_name)?;
    let principal = host.principal(&host.token).await?;
    let delivery = host
        .principal(&credential("STUDIO_OUR_GIT_DELIVERY_TOKEN")?)
        .await?;
    let protection = protect(
        &host,
        &format!("/{full_name}/api"),
        branch,
        &principal,
        &delivery,
    )
    .await?;
    Ok((principal, protection))
}

pub(super) async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Creation>,
) -> AppResult<Json<Value>> {
    create_in(&state, user, org, project, input).await
}

impl Creation {
    /// A new repository with a first commit on `main`.
    pub(super) fn named(operation_id: Uuid, name: &str) -> Self {
        Self {
            operation_id,
            name: name.to_owned(),
            base_branch: default_branch(),
            from: None,
        }
    }

    /// The base branch the person named. Unset stays `main`.
    pub(super) fn on_branch(mut self, branch: &str) -> Self {
        self.base_branch = branch.to_owned();
        self
    }
}

/// What the HTTP handler runs; the System MCP runs it too, under the member's own authority.
pub(super) async fn create_in(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    input: Creation,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "git_merge")
        .await?;
    if input.operation_id.is_nil() {
        return Err(AppError::Invalid("Provide a creation operation ID.".into()));
    }
    let label = name(&input.name)?;
    if input.from.is_some() && !super::config::valid_branch(&input.base_branch) {
        return Err(AppError::Invalid(
            "Enter the name of the branch to copy.".into(),
        ));
    }
    let import = match &input.from {
        Some(from) => Some(from.check(state, &input.base_branch).await?),
        None => None,
    };
    let full_name = format!(
        "system-{}/{}-{}",
        org.simple(),
        label,
        input.operation_id.simple()
    );
    let enrollment = our_git::Enrollment {
        operation_id: input.operation_id,
        full_name,
        base_branch: input.base_branch,
        token: credential("STUDIO_OUR_GIT_DELIVERY_TOKEN")?,
    };
    let prepared = our_git::reserve(
        state,
        user,
        org,
        project,
        &enrollment,
        &format!("source-create-{}", input.operation_id),
        &label,
    )
    .await?;
    let active: bool =
        sqlx::query_scalar("SELECT state='active' FROM provider_connections WHERE id=$1")
            .bind(input.operation_id)
            .fetch_one(&state.pool)
            .await?;
    if active {
        return our_git::activate(state, user, org, project, enrollment, prepared).await;
    }
    let remote = prepared.public.get("remote").expect("validated remote");
    let host = Host::new()?;
    let principal = host.principal(&host.token).await?;
    let delivery = host.principal(&enrollment.token).await?;
    if principal.eq_ignore_ascii_case(&delivery) {
        return Err(AppError::Unavailable(
            "Delivery and Source need different Our Git accounts. Ask an administrator to change one of them.".into(),
        ));
    }
    let path = format!("{}/api", enrollment.full_name);
    let response = host
        .request(
            Method::PUT,
            &format!("{path}?object_format=sha1"),
            &host.token,
            None,
        )
        .await?;
    if !matches!(
        response.status(),
        StatusCode::CREATED | StatusCode::CONFLICT
    ) {
        return Err(AppError::Unavailable(
            "Our Git could not create the repository. Retry this operation.".into(),
        ));
    }
    let git = Checkout::empty(remote).await?;
    let created: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT created_at FROM provider_connections WHERE id=$1")
            .bind(input.operation_id)
            .fetch_one(&state.pool)
            .await?;
    let seed = match &import {
        Some(source) => source.fetch(git.path(), &enrollment.base_branch).await?,
        None => {
            let blob = git
                .run(
                    &["hash-object", "-w", "--stdin"],
                    Some(&format!("# {label}\n")),
                    None,
                )
                .await?;
            let tree = git
                .run(
                    &["mktree"],
                    Some(&format!("100644 blob {blob}\tREADME.md\n")),
                    None,
                )
                .await?;
            git.run(
                &["commit-tree", &tree],
                Some(&format!(
                    "Initialize Source repository {} for project {project}\n",
                    input.operation_id
                )),
                Some(&created.to_rfc3339()),
            )
            .await?
        }
    };
    let refs = git
        .run(&["ls-remote", "--refs", "origin"], None, None)
        .await?;
    let expected_ref = format!("{seed}\trefs/heads/{}", enrollment.base_branch);
    if !refs.is_empty() && refs != expected_ref {
        return Err(AppError::Conflict(
            "A repository with this name already has other contents. Enter a different name."
                .into(),
        ));
    }
    if protect(&host, &path, &enrollment.base_branch, &principal, &delivery).await?
        == Protection::Absent
    {
        return Err(AppError::Unavailable(
            "Our Git could not create the repository. Retry this operation.".into(),
        ));
    }
    checked(&state.pool, input.operation_id).await?;
    if refs.is_empty() {
        let lease = format!("--force-with-lease=refs/heads/{}:", enrollment.base_branch);
        let pushed = format!("{seed}:refs/heads/{}", enrollment.base_branch);
        let push = ["push", "--porcelain", &lease, "origin", &pushed];
        match &import {
            // A whole branch needs more time than a first commit.
            Some(_) => super::import_remote::push(git.path(), &push).await?,
            None => {
                git.run(&push, None, None).await?;
            }
        }
    }
    let activated = our_git::activate(state, user, org, project, enrollment, prepared).await;
    match &activated {
        Ok(_) => {
            tracing::info!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.source_connected",
                provider = "our_git",
                stage = "repo_create",
                user_id = %user.user_id,
                org_id = %org,
                project_id = %project,
                outcome = "ok",
                "Our Git repository created"
            );
        }
        Err(error) => {
            let (outcome, error_code) = studio_core::onboarding::classify_error(error);
            tracing::warn!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.source_connected",
                provider = "our_git",
                stage = "repo_create",
                user_id = %user.user_id,
                org_id = %org,
                project_id = %project,
                outcome,
                error_code,
                "Our Git repository creation failed"
            );
        }
    }
    activated
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creation_names_and_protection_do_not_widen_authority() {
        assert_eq!(name(" My-library ").unwrap(), "my-library");
        for invalid in ["", "../other", "two/names", "has space", "-leading"] {
            assert!(name(invalid).is_err());
        }
        assert!(literal_principal("source-owner@example.test"));
        for invalid in ["group:admins", "@administrators", "*", ""] {
            assert!(!literal_principal(invalid));
        }
        let required = rules("release/main", "source-owner", "delivery");
        let mut policy = json!({"version":1,"rules":required,"groups":[]});
        assert!(protected(&policy, &required));
        policy["rules"][0]["effect"]["protect"]["bypass"] = json!(["delivery"]);
        assert!(!protected(&policy, &required));
        policy["rules"] = json!(required);
        policy["rules"][0]["mode"] = json!("audit");
        assert!(!protected(&policy, &required));
        policy["rules"] = json!(required);
        policy["rules"][0]["match"]["principals"] = json!(["delivery"]);
        assert!(!protected(&policy, &required));
        // The Source principal may not delete the base branch: the only rule that
        // restricts deleting it has no bypass. (`threads/*` lets delivery delete its own.)
        let base = json!(["refs/heads/release/main"]);
        for rule in required.iter().filter(|rule| rule["match"]["refs"] == base) {
            let deletes = rule["effect"]["protect"]["restricts"]
                .as_array()
                .unwrap()
                .contains(&json!("delete"));
            assert!(
                !deletes || rule["effect"]["protect"]["bypass"] == json!([]),
                "{rule}"
            );
        }
        assert!(required.iter().any(|rule| {
            rule["match"]["refs"] == base
                && rule["effect"]["protect"]["restricts"] == json!(["delete"])
        }));
        // Only delivery and Source write `threads/*`; a member's push is refused there.
        assert!(required.iter().any(|rule| {
            rule["name"] == "system-source-threads"
                && rule["match"]["refs"] == json!(["refs/heads/threads/**"])
                && rule["effect"]["protect"]["bypass"] == json!(["source-owner", "delivery"])
        }));
    }

    /// A loopback Our Git that knows `team/app`, whose policy starts as `policy`, and
    /// authenticates the Source token as `source-owner`; it records each policy PUT.
    async fn policy_host(policy: Value) -> (Host, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
        use axum::{Router, routing::get};
        let stored = std::sync::Arc::new(std::sync::Mutex::new(policy));
        let puts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (read, write, recorded) = (stored.clone(), stored, puts.clone());
        let app = Router::new()
            .route(
                "/api/v1/me",
                get(|headers: axum::http::HeaderMap| async move {
                    let delivery = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .is_some_and(|value| value == "Bearer delivery-token");
                    let principal = if delivery { "delivery" } else { "source-owner" };
                    Json(json!({"principal":principal,"anonymous":false,"write":true}))
                }),
            )
            .route(
                "/team/app/api/policy",
                get(move || {
                    let policy = read.lock().unwrap().clone();
                    async move { Json(policy) }
                })
                .put(move |Json(body): Json<Value>| {
                    *write.lock().unwrap() = body.clone();
                    recorded.lock().unwrap().push(body);
                    async { axum::http::StatusCode::NO_CONTENT }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: url::Url::parse(&format!("{origin}/")).unwrap(),
            token: "source-token".into(),
        };
        (host, puts)
    }

    /// The rules creation set before `system-source-no-delete` existed.
    fn legacy_policy(branch: &str, principal: &str) -> Value {
        let base = format!("refs/heads/{branch}");
        json!({"version":1,"groups":[],"rules":[
            {"name":"system-source-main","match":{"refs":[base]},"effect":{"protect":{"restricts":["create","update","delete"],"bypass":[principal]}}},
            {"name":"system-source-no-force","match":{"refs":["refs/heads/**"]},"effect":{"protect":{"restricts":["force-push"],"bypass":[]}}},
        ]})
    }

    #[tokio::test]
    async fn the_legacy_base_branch_rule_converges_and_other_policies_are_preserved() {
        let (host, puts) = policy_host(legacy_policy("trunk", "source-owner")).await;
        assert_eq!(
            protect(&host, "/team/app/api", "trunk", "source-owner", "delivery")
                .await
                .expect("the legacy rule is replaced"),
            Protection::Replaced {
                previous: Some("source-owner".into())
            }
        );
        assert_eq!(
            *puts.lock().unwrap(),
            vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner","delivery")})]
        );
        assert_eq!(
            protect(&host, "/team/app/api", "trunk", "source-owner", "delivery")
                .await
                .unwrap(),
            Protection::Protected
        );
        assert_eq!(
            puts.lock().unwrap().len(),
            1,
            "a converged policy is only read"
        );
        assert_eq!(
            protect(&host, "/team/gone/api", "trunk", "source-owner", "delivery")
                .await
                .unwrap(),
            Protection::Absent,
            "a repository the host does not have is reported absent"
        );

        // The legacy rule Studio wrote for a Source principal it has since rotated away
        // from converges too, naming that principal.
        let (host, puts) = policy_host(legacy_policy("trunk", "previous-owner")).await;
        assert_eq!(
            protect(&host, "/team/app/api", "trunk", "source-owner", "delivery")
                .await
                .unwrap(),
            Protection::Replaced {
                previous: Some("previous-owner".into())
            }
        );
        assert_eq!(
            *puts.lock().unwrap(),
            vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner","delivery")})]
        );

        // The rules creation set before `system-source-threads` gain it.
        let earlier =
            json!({"version":1,"groups":[],"rules":rules_before_threads("trunk","source-owner")});
        let (host, puts) = policy_host(earlier).await;
        assert_eq!(
            protect(&host, "/team/app/api", "trunk", "source-owner", "delivery")
                .await
                .unwrap(),
            Protection::Replaced {
                previous: Some("source-owner".into())
            }
        );
        assert_eq!(
            *puts.lock().unwrap(),
            vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner","delivery")})]
        );

        // Anything other than exactly the legacy shape Studio wrote is an operator's,
        // and is kept.
        let mut renamed = legacy_policy("trunk", "source-owner");
        renamed["rules"][1]["name"] = json!("operator-no-force");
        let mut two = legacy_policy("trunk", "source-owner");
        two["rules"][0]["effect"]["protect"]["bypass"] = json!(["source-owner", "operator"]);
        let mut group = legacy_policy("trunk", "source-owner");
        group["rules"][0]["effect"]["protect"]["bypass"] = json!(["group:admins"]);
        let mut extra = legacy_policy("trunk", "source-owner");
        extra["rules"].as_array_mut().unwrap().push(json!({"name":"operator-tags","match":{"refs":["refs/tags/**"]},"effect":{"protect":{"restricts":["delete"],"bypass":[]}}}));
        let mut audit = legacy_policy("trunk", "source-owner");
        audit["rules"][0]["mode"] = json!("audit");
        let other_branch = legacy_policy("main", "source-owner");
        for policy in [renamed, two, group, extra, audit, other_branch] {
            let (host, puts) = policy_host(policy.clone()).await;
            assert!(
                matches!(
                    protect(&host, "/team/app/api", "trunk", "source-owner", "delivery").await,
                    Err(AppError::Conflict(_))
                ),
                "{policy}"
            );
            assert!(puts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema and a loopback Our Git"]
    async fn postgres_created_repositories_converge_from_the_legacy_policy_once()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("our_git_policy", |pool| async move {
            let _environment = crate::integrations::conversations::fake_harness::Environment::keys(
                &["STUDIO_OUR_GIT_MERGE_TOKEN", "STUDIO_OUR_GIT_DELIVERY_TOKEN"],
            );
            unsafe { std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-token") };
            unsafe { std::env::set_var("STUDIO_OUR_GIT_DELIVERY_TOKEN", "delivery-token") };
            let (host, puts) = policy_host(legacy_policy("trunk", "source-owner")).await;
            let (owner, org, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')").bind(owner).execute(&pool).await?;
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Policy','policy')").bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Policy','policy')").bind(project).bind(org).execute(&pool).await?;
            // `created`: Studio created it (slot `source-create-<id>`), otherwise it was
            // enrolled; `checked`: creation already protected it.
            let repository = |full_name: &'static str, remote: String, created: bool, checked: bool| {
                let pool = pool.clone();
                async move {
                    let id = Uuid::new_v4();
                    let slot = if created { format!("source-create-{id}") } else { format!("installation-{id}") };
                    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$5,'organization',$2,$3,'Policy fixture',$1::text,'fixture',$4,'active')")
                        .bind(id).bind(org).bind(owner).bind(json!({"remote":remote})).bind(slot).execute(&pool).await?;
                    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,policy_checked_at) VALUES($1,$2,$3,'trunk',CASE WHEN $4 THEN now() END)")
                        .bind(id).bind(project).bind(full_name).bind(checked).execute(&pool).await?;
                    anyhow::Ok(id)
                }
            };
            let unchecked = || async {
                sqlx::query_scalar::<_, Uuid>(&format!("SELECT r.id FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE {UNCHECKED} ORDER BY r.id"))
                    .fetch_all(&pool).await
            };
            repository("team/app", format!("{}team/app.git", host.base), true, false).await?;
            // Its legacy rule names a Source principal Studio has since rotated away from.
            let (rotated_host, rotated_puts) = policy_host(legacy_policy("trunk", "previous-owner")).await;
            repository("team/app", format!("{}team/app.git", rotated_host.base), true, false).await?;
            // An operator changed its policy: it is kept, logged and checked.
            let mut changed = legacy_policy("trunk", "source-owner");
            changed["rules"][1]["name"] = json!("operator-no-force");
            let (changed_host, changed_puts) = policy_host(changed).await;
            repository("team/app", format!("{}team/app.git", changed_host.base), true, false).await?;
            repository("team/gone", format!("{}team/gone.git", host.base), true, false).await?;
            // Created after migration 0121: creation protected it, and it is never read.
            repository("team/new", "http://127.0.0.1:9/team/new.git".into(), true, true).await?;
            // Enrolled, not created: its policy is not Studio's, and it is never read.
            repository("team/enrolled", "http://127.0.0.1:9/team/enrolled.git".into(), false, false).await?;
            let unreachable = repository("team/away", "http://127.0.0.1:9/team/away.git".into(), true, false).await?;

            let pass = converge_pass(&pool).await?;
            assert_eq!(pass, Convergence { protected: 2, rotated: 1, preserved: 1, absent: 1, pending: 1 });
            assert!(changed_puts.lock().unwrap().is_empty());
            assert_eq!(
                *puts.lock().unwrap(),
                vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner","delivery")})]
            );
            assert_eq!(
                *rotated_puts.lock().unwrap(),
                vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner","delivery")})]
            );
            assert_eq!(unchecked().await?, vec![unreachable], "an unreachable host is retried");

            sqlx::query("UPDATE provider_connections SET public_config=$2 WHERE id=$1")
                .bind(unreachable).bind(json!({"remote":format!("{}team/app.git", host.base)}))
                .execute(&pool).await?;
            sqlx::query("UPDATE our_git_repositories SET full_name='team/app' WHERE id=$1")
                .bind(unreachable).execute(&pool).await?;
            let pass = converge_pass(&pool).await?;
            assert_eq!(pass, Convergence { protected: 1, ..Convergence::default() });
            assert_eq!(puts.lock().unwrap().len(), 1, "an already protected policy is only read");
            assert!(unchecked().await?.is_empty());
            assert_eq!(converge_pass(&pool).await?, Convergence::default(), "once converged, a start reads no host");
            Ok(())
        })
        .await
    }
}
