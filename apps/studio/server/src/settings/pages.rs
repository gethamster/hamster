//! Settings pages an agent connection reaches through each page's own routes, as its
//! person: one row per page, and no second copy of what a page shows or who may open it.
//! The page's route answers exactly as it answers that person in the browser; this file
//! fills the organization and project from the connection, keeps secret values out of the
//! answer, keeps whole-organization pages from connections limited to some projects, and
//! audits each change.
use crate::{
    AppState,
    error::{AppError, AppResult},
    system_mcp::links::{ProjectSettingsPage, SettingsPage},
};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use studio_identity::{
    agent_access::Grant,
    settings::{Authority, Caller, Scope, Target},
};
use tower::ServiceExt;

pub(super) struct Page {
    pub(super) key: &'static str,
    pub(super) scope: Scope,
    pub(super) label: &'static str,
    pub(super) search_words: &'static [&'static str],
    who: Who,
    router: fn() -> Router<AppState>,
    /// The page's own read, a GET whose `{org}` and `{project}` come from the connection.
    read: &'static str,
    writes: &'static [Write],
    reach: Reach,
    link: Link,
}

/// A change the page makes with one fixed request to its own write route.
struct Write {
    name: &'static str,
    path: &'static str,
    body: Option<&'static str>,
}

/// How search learns that the person can open a page without changing anything.
enum Who {
    /// The read route has no side effects, so its own answer decides.
    Route,
    /// The read route reaches outside Studio, so the same action its handler checks on the
    /// organization decides.
    OrganizationAction(&'static str),
}

enum Reach {
    /// The page shows only what the connection's organization or project holds.
    Grant,
    /// The page shows every project in the organization, so only a connection covering all
    /// of them may see it.
    WholeOrganization,
}

enum Link {
    Page(SettingsPage),
    Project(ProjectSettingsPage),
}

pub(super) const PAGES: &[Page] = &[
    Page {
        key: "usage",
        scope: Scope::Organization,
        label: "Usage",
        search_words: &[
            "usage", "cost", "costs", "bill", "billing", "spend", "spending",
        ],
        who: Who::Route,
        router: crate::team_work::usage::router,
        read: "/api/v1/admin/organizations/{org}/usage",
        writes: &[],
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationUsage),
    },
    Page {
        key: "source",
        scope: Scope::Organization,
        label: "Organization source",
        search_words: &[
            "source",
            "github",
            "github accounts",
            "installations",
            "repositories",
            "repos",
        ],
        who: Who::OrganizationAction("manage_org"),
        router: crate::github::router,
        read: "/api/v1/admin/organizations/{org}/github",
        writes: &[],
        reach: Reach::WholeOrganization,
        link: Link::Page(SettingsPage::OrganizationSource),
    },
    Page {
        key: "delivery/dependencies",
        scope: Scope::Project,
        label: "Delivery dependencies",
        search_words: &[
            "dependencies",
            "dependency caches",
            "cache",
            "caches",
            "preparations",
            "packages",
        ],
        who: Who::Route,
        router: crate::dependency_preparations::router,
        read: "/api/v1/organizations/{org}/projects/{project}/dependency-preparations",
        writes: &[Write {
            name: "retry",
            path: "/api/v1/organizations/{org}/projects/{project}/dependency-preparations/retry",
            body: None,
        }],
        reach: Reach::Grant,
        link: Link::Project(ProjectSettingsPage::Dependencies),
    },
    Page {
        key: "updates",
        scope: Scope::Instance,
        label: "Installation updates",
        search_words: &[
            "release track",
            "update policy",
            "nightly",
            "check for updates",
            "release details",
            "installed release",
            "available release",
            "update status",
            "version",
            "upgrade",
            "releases",
            "updates",
        ],
        who: Who::Route,
        router: crate::system_updates::router,
        read: "/api/v1/system/updates",
        writes: &[Write {
            name: "check",
            path: "/api/v1/system/updates",
            body: Some(r#"{"action":"check"}"#),
        }],
        reach: Reach::Grant,
        link: Link::Page(SettingsPage::InstanceUpdates),
    },
];

const WHOLE_ORGANIZATION: &str = "This page covers every project in the organization, and this connection reaches only some of them. Open it in signed-in Studio.";
const SIGN_IN: &str = "This needs a recent sign-in. Open the page in signed-in Studio.";

pub(super) fn find(caller: Caller<'_>, key: &str) -> Option<&'static Page> {
    PAGES
        .iter()
        .find(|page| page.scope == caller.target.scope() && page.key == key)
}

fn find_write(caller: Caller<'_>, key: &str) -> Option<(&'static Page, &'static Write)> {
    let (key, name) = key.rsplit_once('/')?;
    let page = find(caller, key)?;
    Some((page, page.writes.iter().find(|write| write.name == name)?))
}

/// The page as a search hit, without its value, or `None` when the person cannot open it.
pub(super) async fn found(
    state: &AppState,
    caller: Caller<'_>,
    page: &Page,
) -> AppResult<Option<Value>> {
    let grant = grant(caller)?;
    let opens = match page.who {
        Who::Route => {
            let (status, _) = call(state, caller, page.router, Method::GET, page.read, None).await?;
            status.is_success()
        }
        Who::OrganizationAction(action) => match state
            .authz
            .check(grant.actor_id, grant.org_id, grant.org_id, action)
            .await
        {
            Ok(()) => true,
            Err(AppError::Forbidden | AppError::NotFound) => false,
            Err(error) => return Err(error),
        },
    };
    if !opens {
        return Ok(None);
    }
    let mut entry = entry(page);
    if !reaches(state, grant, page).await? {
        needs_person(&mut entry, state, caller, page, WHOLE_ORGANIZATION);
    }
    Ok(Some(entry))
}

pub(super) async fn read(state: &AppState, caller: Caller<'_>, page: &Page) -> AppResult<Value> {
    let (status, mut value) = call(state, caller, page.router, Method::GET, page.read, None).await?;
    let mut entry = entry(page);
    if status.is_success() {
        if !reaches(state, grant(caller)?, page).await? {
            needs_person(&mut entry, state, caller, page, WHOLE_ORGANIZATION);
            return Ok(entry);
        }
        withhold_secrets(&mut value);
        entry["value"] = value;
        return Ok(entry);
    }
    match refusal(status, &value) {
        AppError::ReauthenticationRequired | AppError::Unauthorized => {
            needs_person(&mut entry, state, caller, page, SIGN_IN);
            Ok(entry)
        }
        AppError::Forbidden => Err(AppError::NotFound),
        error => Err(error),
    }
}

/// `None` when `key` names no change of a page in the caller's scope.
pub(super) async fn update(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    value: Option<&str>,
) -> Option<AppResult<Value>> {
    let (page, write) = find_write(caller, key)?;
    Some(change(state, caller, key, page, write, value).await)
}

async fn change(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    page: &Page,
    write: &Write,
    value: Option<&str>,
) -> AppResult<Value> {
    if value.is_some() {
        return Err(AppError::Invalid("This change takes no value.".into()));
    }
    let grant = grant(caller)?;
    if !reaches(state, grant, page).await? {
        return Err(AppError::Forbidden);
    }
    let (status, mut answer) =
        call(state, caller, page.router, Method::POST, write.path, write.body).await?;
    if !status.is_success() {
        return Err(match refusal(status, &answer) {
            AppError::Unauthorized => AppError::ReauthenticationRequired,
            error => error,
        });
    }
    studio_identity::agent_access::audit_operation_on(
        state,
        grant,
        super::UPDATE,
        &Value::Null,
        super::audit_subject(page.scope.as_str(), key),
        true,
    )
    .await?;
    withhold_secrets(&mut answer);
    Ok(json!({"key": key, "changed": true, "answer": answer}))
}

fn grant<'a>(caller: Caller<'a>) -> AppResult<&'a Grant> {
    match caller.authority {
        Authority::Agent(grant) => Ok(grant),
        Authority::Browser(_) => Err(AppError::NotFound),
    }
}

fn entry(page: &Page) -> Value {
    let mut entry = json!({"key": page.key, "scope": page.scope, "label": page.label, "state": "readable"});
    if !page.writes.is_empty() {
        entry["changes"] = page
            .writes
            .iter()
            .map(|write| format!("{}/{}", page.key, write.name))
            .collect();
    }
    entry
}

fn needs_person(entry: &mut Value, state: &AppState, caller: Caller<'_>, page: &Page, reason: &str) {
    let origin = state.config.origin();
    let url = match (&page.link, caller.target) {
        (Link::Page(page), Target::Organization(organization)) => {
            page.organization_url(origin, organization)
        }
        (Link::Page(page), _) => page.url(origin),
        (Link::Project(page), Target::Project(project)) => page.url(origin, project),
        (Link::Project(_), _) => crate::system_mcp::links::settings(origin, None),
    };
    entry["state"] = json!("needs_person");
    entry["reason"] = json!(reason);
    entry["url"] = json!(url);
    if let Some(entry) = entry.as_object_mut() {
        entry.remove("changes");
    }
}

/// Whether the connection may see what the page shows: a whole-organization page needs a
/// connection that covers every live project in the organization.
async fn reaches(state: &AppState, grant: &Grant, page: &Page) -> AppResult<bool> {
    match page.reach {
        Reach::Grant => Ok(true),
        Reach::WholeOrganization => Ok(sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM projects p WHERE p.org_id=$2 AND p.archived_at IS NULL AND NOT agent_connection_covers($1,p.id))",
        )
        .bind(grant.id)
        .bind(grant.org_id)
        .fetch_one(&state.pool)
        .await?),
    }
}

/// The page's own route, run in-process as the connection's person. The organization and
/// project come from the connection, never from the agent.
async fn call(
    state: &AppState,
    caller: Caller<'_>,
    router: fn() -> Router<AppState>,
    method: Method,
    path: &str,
    body: Option<&str>,
) -> AppResult<(StatusCode, Value)> {
    let person = caller.person(state).await?;
    let grant = grant(caller)?;
    let project = match caller.target {
        Target::Project(project) => project,
        _ => grant.project_id,
    };
    let path = path
        .replace("{org}", &grant.org_id.to_string())
        .replace("{project}", &project.to_string());
    let mut request = Request::builder().method(method).uri(path);
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let mut request = request
        .body(Body::from(body.unwrap_or_default().to_owned()))
        .map_err(|error| AppError::Internal(error.into()))?;
    request.extensions_mut().insert(person);
    let Ok(response) = router().with_state(state.clone()).oneshot(request).await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 << 20)
        .await
        .map_err(|error| AppError::Internal(anyhow::anyhow!(error)))?;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|error| AppError::Internal(error.into()))?
    };
    Ok((status, value))
}

/// The page route's refusal as the same error, keeping its sentence.
fn refusal(status: StatusCode, body: &Value) -> AppError {
    let message = body["error"].as_str().unwrap_or_default().to_owned();
    match status {
        StatusCode::UNAUTHORIZED => AppError::Unauthorized,
        StatusCode::FORBIDDEN if body["code"] == "reauthentication_required" => {
            AppError::ReauthenticationRequired
        }
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => AppError::Forbidden,
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => AppError::Invalid(message),
        StatusCode::CONFLICT => AppError::Conflict(message),
        StatusCode::TOO_MANY_REQUESTS => AppError::TooMany(message),
        StatusCode::SERVICE_UNAVAILABLE => AppError::Unavailable(message),
        status => AppError::Internal(anyhow::anyhow!("Settings page route answered {status}")),
    }
}

/// Replaces each secret-named string anywhere in an answer with whether it is set. Numbers
/// and other values under such names, such as token counts, stay.
fn withhold_secrets(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields {
                match field {
                    Value::String(text) if secret(name) => {
                        *field = json!({"present": !text.is_empty()});
                    }
                    field => withhold_secrets(field),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(withhold_secrets),
        _ => {}
    }
}

fn secret(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "password", "secret", "token", "code", "userCode", "privateKey", "apiKey",
        "recoveryUrl",
    ];
    NAMES.contains(&name)
        || ["Secret", "Token", "Password", "PrivateKey", "ApiKey"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_strings_become_presence_and_counts_stay() {
        let mut answer = json!({
            "token": "fixture-token", "tokens": 12, "clientSecret": "", "total": {"tokens": 3},
            "rows": [{"accessToken": "fixture", "name": "kept"}], "code": 7,
        });
        withhold_secrets(&mut answer);
        assert_eq!(answer, json!({
            "token": {"present": true}, "tokens": 12, "clientSecret": {"present": false},
            "total": {"tokens": 3}, "rows": [{"accessToken": {"present": true}, "name": "kept"}],
            "code": 7,
        }));
    }

    #[test]
    fn page_keys_and_changes_are_distinct() {
        let mut keys = std::collections::BTreeSet::new();
        for page in PAGES {
            assert!(keys.insert((page.scope.as_str(), page.key)), "{}", page.key);
            for write in page.writes {
                assert!(keys.insert((page.scope.as_str(), format!("{}/{}", page.key, write.name).leak())));
            }
            assert!(page.read.starts_with("/api/v1/"));
        }
    }
}
