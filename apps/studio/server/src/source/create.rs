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
}
fn default_branch() -> String {
    "main".into()
}

pub(super) fn available() -> bool {
    [
        "STUDIO_OUR_GIT_URL",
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
        AppError::Unavailable("Repository creation is not configured for this installation.".into())
    })?;
    if token.is_empty() || token.len() > 65536 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(AppError::Unavailable(
            "Invalid Our Git installation credential.".into(),
        ));
    }
    Ok(token)
}
struct Host {
    http: reqwest::Client,
    origin: String,
    token: String,
}
impl Host {
    fn new(remote: &str) -> AppResult<Self> {
        let origin = url::Url::parse(remote)
            .map_err(|e| AppError::Internal(e.into()))?
            .origin()
            .ascii_serialization();
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::Internal(e.into()))?;
        Ok(Self {
            http,
            origin,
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
                AppError::Unavailable("Invalid Our Git installation credential.".into())
            })?;
        auth.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.origin))
            .header(reqwest::header::AUTHORIZATION, auth);
        if let Some(body) = body {
            request = request.json(body);
        }
        request.send().await.map_err(|_| {
            AppError::Unavailable("Our Git is unavailable. Retry this creation operation.".into())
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
                "Our Git could not authorize repository creation.".into(),
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| AppError::Unavailable("Our Git response was interrupted.".into()))?
        {
            if bytes.len() + chunk.len() > 65536 {
                return Err(AppError::Unavailable(
                    "Our Git response exceeds its limit.".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| AppError::Unavailable("Invalid Our Git response.".into()))
    }
    async fn principal(&self, token: &str) -> AppResult<String> {
        let value = self.json("/api/v1/me", token).await?;
        let name = value["principal"].as_str().unwrap_or("");
        if value["anonymous"] != false || value["write"] != true || !literal_principal(name) {
            return Err(AppError::Unavailable(
                "Our Git creation needs distinct authenticated source and delivery writers.".into(),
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
/// it, and no branch is force-pushed.
fn rules(branch: &str, principal: &str) -> Vec<Value> {
    let base = format!("refs/heads/{branch}");
    vec![
        json!({"name":"system-source-main","match":{"refs":[base]},"effect":{"protect":{"restricts":["create","update"],"bypass":[principal]}}}),
        json!({"name":"system-source-no-delete","match":{"refs":[base]},"effect":{"protect":{"restricts":["delete"],"bypass":[]}}}),
        json!({"name":"system-source-no-force","match":{"refs":["refs/heads/**"]},"effect":{"protect":{"restricts":["force-push"],"bypass":[]}}}),
    ]
}
/// Whether `policy` holds exactly the rules creation set before
/// `system-source-no-delete` existed: the base-branch rule also restricted deleting it,
/// with the Source principal's bypass, and no other rule or group.
fn legacy(policy: &Value, branch: &str, principal: &str) -> bool {
    let legacy = [
        json!({"name":"system-source-main","match":{"refs":[format!("refs/heads/{branch}")]},"effect":{"protect":{"restricts":["create","update","delete"],"bypass":[principal]}}}),
        json!({"name":"system-source-no-force","match":{"refs":["refs/heads/**"]},"effect":{"protect":{"restricts":["force-push"],"bypass":[]}}}),
    ];
    protected(policy, &legacy)
        && policy["rules"]
            .as_array()
            .is_some_and(|rules| rules.len() == legacy.len())
        && policy["groups"].as_array().is_some_and(Vec::is_empty)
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
/// Protects a Studio-created repository's base branch: a protected policy stays, and
/// an empty one or the rules creation once set ([`legacy`]) get [`rules`]. Any other
/// policy is preserved as a conflict. `false` when the host has no such repository.
async fn protect(host: &Host, path: &str, branch: &str, principal: &str) -> AppResult<bool> {
    let policy_path = format!("{path}/policy");
    let required = rules(branch, principal);
    let Some(policy) = host.policy(&policy_path).await? else {
        return Ok(false);
    };
    if protected(&policy, &required) {
        return Ok(true);
    }
    let empty = policy["rules"].as_array().is_some_and(Vec::is_empty)
        && policy["groups"].as_array().is_some_and(Vec::is_empty);
    if !empty && !legacy(&policy, branch, principal) {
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
    Ok(true)
}

/// How long a convergence pass waits before retrying repositories it could not reach.
const CONVERGE_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// Gives repositories Studio created before migration 0120 the base-branch rules
/// creation now sets, through [`protect`]: the legacy rule is replaced, and any policy
/// an operator changed is preserved. Studio runs this after it starts, beside its other
/// work, until a pass leaves no repository marked `legacy_policy`; then it stops,
/// because nothing marks one again. Once every repository has converged, a start
/// costs one query.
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
                        preserved = pass.preserved,
                        absent = pass.absent,
                        pending = pass.pending,
                        "Checked the policies of Our Git repositories created before migration 0120"
                    );
                }
                if pass.pending == 0 {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Checking Our Git repository policies from before migration 0120 pending");
            }
        }
    }
}

/// One pass over the marked repositories: those now protected, those whose changed
/// policy was preserved, those the host no longer has, and those left marked because
/// the host could not be reached (`pending`; the next pass retries them).
#[derive(Debug, Default, PartialEq, Eq)]
struct Convergence {
    protected: u64,
    preserved: u64,
    absent: u64,
    pending: u64,
}

async fn converge_pass(pool: &sqlx::PgPool) -> AppResult<Convergence> {
    let repositories: Vec<(Uuid, String, String, Option<String>)> = sqlx::query_as(
        "SELECT r.id,r.full_name,r.base_branch,p.public_config->>'remote' FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.legacy_policy",
    )
    .fetch_all(pool)
    .await?;
    let mut pass = Convergence::default();
    for (id, full_name, branch, remote) in repositories {
        match converge_one(remote.as_deref().unwrap_or_default(), &full_name, &branch).await {
            Ok(true) => pass.protected += 1,
            Ok(false) => pass.absent += 1,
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
        sqlx::query("UPDATE our_git_repositories SET legacy_policy=false WHERE id=$1")
            .bind(id)
            .execute(pool)
            .await?;
    }
    Ok(pass)
}

async fn converge_one(remote: &str, full_name: &str, branch: &str) -> AppResult<bool> {
    let host = Host::new(remote)?;
    let principal = host.principal(&host.token).await?;
    protect(&host, &format!("/{full_name}/api"), branch, &principal).await
}

pub(super) async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Creation>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    if input.operation_id.is_nil() {
        return Err(AppError::Invalid("Provide a creation operation ID.".into()));
    }
    let label = name(&input.name)?;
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
        &state,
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
        return our_git::activate(&state, user, org, project, enrollment, prepared).await;
    }
    let remote = prepared.public.get("remote").expect("validated remote");
    let host = Host::new(remote)?;
    let principal = host.principal(&host.token).await?;
    if principal.eq_ignore_ascii_case(&host.principal(&enrollment.token).await?) {
        return Err(AppError::Unavailable(
            "Delivery must use a different Our Git principal from Source.".into(),
        ));
    }
    let path = format!("/{}/api", enrollment.full_name);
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
    let seed = git
        .run(
            &["commit-tree", &tree],
            Some(&format!(
                "Initialize Source repository {} for project {project}\n",
                input.operation_id
            )),
            Some(&created.to_rfc3339()),
        )
        .await?;
    let refs = git
        .run(&["ls-remote", "--refs", "origin"], None, None)
        .await?;
    let expected_ref = format!("{seed}\trefs/heads/{}", enrollment.base_branch);
    if !refs.is_empty() && refs != expected_ref {
        return Err(AppError::Conflict(
            "This creation operation found different repository contents.".into(),
        ));
    }
    if !protect(&host, &path, &enrollment.base_branch, &principal).await? {
        return Err(AppError::Unavailable(
            "Our Git could not create the repository. Retry this operation.".into(),
        ));
    }
    if refs.is_empty() {
        git.run(
            &[
                "push",
                "--porcelain",
                &format!("--force-with-lease=refs/heads/{}:", enrollment.base_branch),
                "origin",
                &format!("{seed}:refs/heads/{}", enrollment.base_branch),
            ],
            None,
            None,
        )
        .await?;
    }
    our_git::activate(&state, user, org, project, enrollment, prepared).await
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
        let required = rules("release/main", "source-owner");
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
        // restricts deleting it has no bypass.
        for rule in &required {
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
            rule["match"]["refs"] == json!(["refs/heads/release/main"])
                && rule["effect"]["protect"]["restricts"] == json!(["delete"])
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
                get(|| async {
                    Json(json!({"principal":"source-owner","anonymous":false,"write":true}))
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
            origin,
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
        assert!(
            protect(&host, "/team/app/api", "trunk", "source-owner")
                .await
                .expect("the legacy rule is replaced")
        );
        assert_eq!(
            *puts.lock().unwrap(),
            vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner")})]
        );
        assert!(
            protect(&host, "/team/app/api", "trunk", "source-owner")
                .await
                .unwrap()
        );
        assert_eq!(
            puts.lock().unwrap().len(),
            1,
            "a converged policy is only read"
        );
        assert!(
            !protect(&host, "/team/gone/api", "trunk", "source-owner")
                .await
                .unwrap(),
            "a repository the host does not have is reported absent"
        );

        // An operator's own rules, or the legacy rule for another principal, are kept.
        let mut stricter = legacy_policy("trunk", "source-owner");
        stricter["rules"][1]["name"] = json!("operator-no-force");
        for policy in [stricter, legacy_policy("trunk", "previous-owner")] {
            let (host, puts) = policy_host(policy).await;
            assert!(matches!(
                protect(&host, "/team/app/api", "trunk", "source-owner").await,
                Err(AppError::Conflict(_))
            ));
            assert!(puts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema and a loopback Our Git"]
    async fn postgres_created_repositories_converge_from_the_legacy_policy_once()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("our_git_policy", |pool| async move {
            unsafe { std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-token") };
            let (host, puts) = policy_host(legacy_policy("trunk", "source-owner")).await;
            let (owner, org, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')").bind(owner).execute(&pool).await?;
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Policy','policy')").bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Policy','policy')").bind(project).bind(org).execute(&pool).await?;
            let repository = |full_name: &'static str, remote: String, marked: bool| {
                let pool = pool.clone();
                async move {
                    let id = Uuid::new_v4();
                    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token','source-create-'||$1::text,'organization',$2,$3,'Policy fixture',$1::text,'fixture',$4,'active')")
                        .bind(id).bind(org).bind(owner).bind(json!({"remote":remote})).execute(&pool).await?;
                    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,legacy_policy) VALUES($1,$2,$3,'trunk',$4)")
                        .bind(id).bind(project).bind(full_name).bind(marked).execute(&pool).await?;
                    anyhow::Ok(id)
                }
            };
            let marked = || async {
                sqlx::query_scalar::<_, Uuid>("SELECT id FROM our_git_repositories WHERE legacy_policy ORDER BY id")
                    .fetch_all(&pool).await
            };
            repository("team/app", format!("{}/team/app.git", host.origin), true).await?;
            repository("team/gone", format!("{}/team/gone.git", host.origin), true).await?;
            // Created after migration 0120: creation protected it, and it is never read.
            repository("team/new", format!("{}/team/new.git", host.origin), false).await?;
            let unreachable = repository("team/away", "http://127.0.0.1:9/team/away.git".into(), true).await?;

            let pass = converge_pass(&pool).await?;
            assert_eq!(pass, Convergence { protected: 1, preserved: 0, absent: 1, pending: 1 });
            assert_eq!(
                *puts.lock().unwrap(),
                vec![json!({"version":1,"groups":[],"rules":rules("trunk","source-owner")})]
            );
            assert_eq!(marked().await?, vec![unreachable], "an unreachable host is retried");

            sqlx::query("UPDATE provider_connections SET public_config=$2 WHERE id=$1")
                .bind(unreachable).bind(json!({"remote":format!("{}/team/app.git", host.origin)}))
                .execute(&pool).await?;
            sqlx::query("UPDATE our_git_repositories SET full_name='team/app' WHERE id=$1")
                .bind(unreachable).execute(&pool).await?;
            let pass = converge_pass(&pool).await?;
            assert_eq!(pass, Convergence { protected: 1, ..Convergence::default() });
            assert_eq!(puts.lock().unwrap().len(), 1, "an already protected policy is only read");
            assert!(marked().await?.is_empty());
            assert_eq!(converge_pass(&pool).await?, Convergence::default(), "once converged, a start reads no host");
            Ok(())
        })
        .await
    }
}
