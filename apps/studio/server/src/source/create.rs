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
        let mut response = self.request(Method::GET, path, token, None).await?;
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
    let policy_path = format!("{path}/policy");
    let required = rules(&enrollment.base_branch, &principal);
    let policy = host.json(&policy_path, &host.token).await?;
    if !protected(&policy, &required) {
        if !policy["rules"].as_array().is_some_and(Vec::is_empty)
            || !policy["groups"].as_array().is_some_and(Vec::is_empty)
        {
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
                "Could not protect the new repository. Retry this creation operation.".into(),
            ));
        }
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
}
