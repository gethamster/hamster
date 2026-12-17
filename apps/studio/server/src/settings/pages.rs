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
    /// Fields of the read the page shows the person but keeps from agents, as JSON pointers
    /// where `*` stands for every element of an array.
    withhold: &'static [&'static str],
    reach: Reach,
    link: Link,
}

/// A change the page makes with one fixed request to its own write route.
struct Write {
    name: &'static str,
    path: &'static str,
    body: Option<&'static str>,
    /// Whether the page, as its read shows it, offers this change to the person now.
    offered: fn(&Value) -> Offer,
}

/// Whether the page offers a change, mirroring when the page shows its button.
#[derive(PartialEq)]
enum Offer {
    Yes,
    /// The person may not make it.
    NotAllowed,
    /// The person may, but the page's state rules it out for now.
    NotNow,
}

/// Rebuild caches: the person may approve, the service answers, and a cache failed.
fn dependencies_retry(read: &Value) -> Offer {
    let failed = |preparation: &Value| {
        let status = &preparation["status"];
        let outcome = &status["result"]["outcome"]["status"];
        let outcome = if outcome.is_null() { &status["build"]["state"] } else { outcome };
        outcome == "failed"
    };
    if read["permissions"]["retry"] != true {
        Offer::NotAllowed
    } else if read["available"] == true && read["preparations"].as_array().is_some_and(|all| all.iter().any(failed)) {
        Offer::Yes
    } else {
        Offer::NotNow
    }
}

/// Check for updates: the updater supports it and is neither busy nor waiting on recovery.
fn updates_check(read: &Value) -> Offer {
    let supported = read["supported_actions"]
        .as_array()
        .is_none_or(|actions| actions.iter().any(|action| action == "check"));
    let phase = read["status"]["phase"].as_str().unwrap_or_default();
    if !supported {
        Offer::NotAllowed
    } else if !read["pending"].is_null()
        || ["checking", "downloading", "restarting", "verifying", "recovery_required"].contains(&phase)
    {
        Offer::NotNow
    } else {
        Offer::Yes
    }
}

/// How search learns that the person can open a page without changing anything.
enum Who {
    /// The read route has no side effects, so its own answer decides.
    Route,
    /// The page belongs to the installation's administrators, as its handler checks.
    InstallationAdministrator,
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
        who: Who::OrganizationAction("manage_org"),
        router: crate::team_work::usage::router,
        read: "/api/v1/admin/organizations/{org}/usage",
        writes: &[],
        withhold: &[],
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
        withhold: &["/githubWaitingAuthorizations"],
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
            offered: dependencies_retry,
        }],
        withhold: &["/preparations/*/status/logTail"],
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
        who: Who::InstallationAdministrator,
        router: crate::system_updates::router,
        read: "/api/v1/system/updates",
        writes: &[Write {
            name: "check",
            path: "/api/v1/system/updates",
            body: Some(r#"{"action":"check"}"#),
            offered: updates_check,
        }],
        withhold: &["/status/error"],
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
    if !opens(state, caller, page).await? {
        return Ok(None);
    }
    let mut entry = entry(state, caller, page);
    if !reaches(state, grant(caller)?, page).await? {
        needs_person(&mut entry, WHOLE_ORGANIZATION);
    }
    Ok(Some(entry))
}

pub(super) async fn read(state: &AppState, caller: Caller<'_>, page: &Page) -> AppResult<Value> {
    let mut entry = entry(state, caller, page);
    if !reaches(state, grant(caller)?, page).await? {
        if !opens(state, caller, page).await? {
            return Err(AppError::NotFound);
        }
        needs_person(&mut entry, WHOLE_ORGANIZATION);
        return Ok(entry);
    }
    let (status, mut value) = call(state, caller, page.router, Method::GET, page.read, None).await?;
    if !status.is_success() {
        return match refusal(status, &value) {
            AppError::ReauthenticationRequired | AppError::Unauthorized => {
                needs_person(&mut entry, SIGN_IN);
                Ok(entry)
            }
            AppError::Forbidden => Err(AppError::NotFound),
            error => Err(error),
        };
    }
    for pointer in page.withhold {
        withhold(&mut value, pointer.trim_start_matches('/').split('/'));
    }
    withhold_secrets(&mut value);
    let changes: Vec<_> = page
        .writes
        .iter()
        .filter(|write| (write.offered)(&value) == Offer::Yes)
        .map(|write| format!("{}/{}", page.key, write.name))
        .collect();
    if !changes.is_empty() {
        entry["changes"] = json!(changes);
    }
    entry["value"] = value;
    Ok(entry)
}

/// `None` when `key` names no change of a page in the caller's scope.
pub(super) async fn update(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    value: Option<&str>,
    operation: Option<&str>,
) -> Option<AppResult<Value>> {
    let (page, write) = find_write(caller, key)?;
    Some(change(state, caller, key, page, write, value, operation).await)
}

async fn change(
    state: &AppState,
    caller: Caller<'_>,
    key: &str,
    page: &Page,
    write: &Write,
    value: Option<&str>,
    operation: Option<&str>,
) -> AppResult<Value> {
    if value.is_some() {
        return Err(AppError::Invalid("This change takes no value.".into()));
    }
    let operation = operation
        .filter(|id| studio_core::operation_ids::validate_operation(id).is_ok())
        .ok_or_else(|| AppError::Invalid("Add ?key=<key>, a stable ID for this one change.".into()))?;
    let grant = grant(caller)?;
    if !reaches(state, grant, page).await? {
        return Err(AppError::Forbidden);
    }
    let mut subject = super::audit_subject(page.scope.as_str(), key);
    if page.scope == Scope::Project {
        subject.insert("project".into(), json!(project(caller, grant)));
    }
    let applied: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT data->>'scope', data->>'setting', data->>'project' FROM audit_events \
         WHERE org_id=$1 AND action='agent.operation' AND actor_id=$2 AND data->>'grantId'=$3 \
         AND data->>'operation'=$4 AND data->>'operationId'=$5 AND (data->>'succeeded')::bool LIMIT 1",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(grant.id.to_string())
    .bind(super::UPDATE)
    .bind(operation)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(applied) = applied {
        if offer(state, caller, page, write).await? == Offer::NotAllowed {
            return Err(AppError::Forbidden);
        }
        let field = |name: &str| subject.get(name).and_then(Value::as_str).map(str::to_owned);
        return if applied == (field("scope"), field("setting"), field("project")) {
            Ok(json!({"key": key, "changed": true, "replayed": true}))
        } else {
            Err(AppError::Conflict("This key was already used for another change.".into()))
        };
    }
    match offer(state, caller, page, write).await? {
        Offer::Yes => {}
        Offer::NotAllowed => return Err(AppError::Forbidden),
        Offer::NotNow => {
            return Err(AppError::Conflict(
                "The page doesn't offer this change right now. Read it again for its changes.".into(),
            ));
        }
    }
    let (status, mut answer) =
        call(state, caller, page.router, Method::POST, write.path, write.body).await?;
    if !status.is_success() {
        return Err(match refusal(status, &answer) {
            AppError::Unauthorized => AppError::ReauthenticationRequired,
            error => error,
        });
    }
    // The change has happened: a failed audit must not turn it into a reported failure.
    if let Err(error) = studio_identity::agent_access::audit_operation_on(
        state,
        grant,
        super::UPDATE,
        &json!({"operationId": operation}),
        subject,
        true,
    )
    .await
    {
        tracing::error!(%error, setting = key, "Settings page change applied but not audited");
    }
    withhold_secrets(&mut answer);
    Ok(json!({"key": key, "changed": true, "answer": answer}))
}

/// Whether the page offers this change to the person now, as their browser would show it.
async fn offer(state: &AppState, caller: Caller<'_>, page: &Page, write: &Write) -> AppResult<Offer> {
    if !opens(state, caller, page).await? {
        return Ok(Offer::NotAllowed);
    }
    let (status, value) = call(state, caller, page.router, Method::GET, page.read, None).await?;
    Ok(if status.is_success() { (write.offered)(&value) } else { Offer::NotAllowed })
}

/// Whether the person can open the page, without changing anything: the route's own answer
/// when its read has no side effects, else the action its handler checks. A page that fails
/// for another reason still opens: its read reports why.
async fn opens(state: &AppState, caller: Caller<'_>, page: &Page) -> AppResult<bool> {
    let grant = grant(caller)?;
    match page.who {
        Who::Route => {
            let (status, body) = call(state, caller, page.router, Method::GET, page.read, None).await?;
            Ok(match status {
                StatusCode::FORBIDDEN => body["code"] == "reauthentication_required",
                StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND => false,
                _ => true,
            })
        }
        Who::InstallationAdministrator => {
            crate::auth::identity::installation_administrator(&state.pool, grant.actor_id).await
        }
        Who::OrganizationAction(action) => match state
            .authz
            .check(grant.actor_id, grant.org_id, grant.org_id, action)
            .await
        {
            Ok(()) => Ok(true),
            Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
            Err(error) => Err(error),
        },
    }
}

fn grant<'a>(caller: Caller<'a>) -> AppResult<&'a Grant> {
    match caller.authority {
        Authority::Agent(grant) => Ok(grant),
        Authority::Browser(_) => Err(AppError::NotFound),
    }
}

/// The project a project page runs for: the one the agent named, else the connection's own.
fn project(caller: Caller<'_>, grant: &Grant) -> uuid::Uuid {
    match caller.target {
        Target::Project(project) => project,
        _ => grant.project_id,
    }
}

/// The page's entry with its Studio link, for what stays with the person.
fn entry(state: &AppState, caller: Caller<'_>, page: &Page) -> Value {
    let origin = state.config.origin();
    let url = match (&page.link, caller.target) {
        (Link::Page(page), Target::Organization(organization)) => {
            page.organization_url(origin, organization)
        }
        (Link::Page(page), _) => page.url(origin),
        (Link::Project(page), Target::Project(project)) => page.url(origin, project),
        (Link::Project(_), _) => crate::system_mcp::links::settings(origin, None),
    };
    json!({"key": page.key, "scope": page.scope, "label": page.label, "state": "readable", "url": url})
}

fn needs_person(entry: &mut Value, reason: &str) {
    entry["state"] = json!("needs_person");
    entry["reason"] = json!(reason);
}

/// Whether the connection may see what the page shows: a whole-organization page needs a
/// connection that covers every project in the organization, archived ones included, since
/// the page still shows their names and history.
async fn reaches(state: &AppState, grant: &Grant, page: &Page) -> AppResult<bool> {
    match page.reach {
        Reach::Grant => Ok(true),
        Reach::WholeOrganization => Ok(sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM projects p WHERE p.org_id=$2 AND NOT agent_connection_covers($1,p.id))",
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
    let project = project(caller, grant);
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
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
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

/// Removes the field a pointer names, `*` standing for every element of an array.
fn withhold<'a>(value: &mut Value, mut path: impl Iterator<Item = &'a str> + Clone) {
    let Some(step) = path.next() else {
        return;
    };
    let last = path.clone().next().is_none();
    match (value, step) {
        (Value::Array(items), "*") => items.iter_mut().for_each(|item| withhold(item, path.clone())),
        (Value::Object(fields), name) if last => {
            fields.remove(name);
        }
        (Value::Object(fields), name) => {
            if let Some(field) = fields.get_mut(name) {
                withhold(field, path);
            }
        }
        _ => {}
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
    const NAMES: &[&str] = &["password", "secret", "token", "code", "usercode", "recoveryurl"];
    const ENDINGS: &[&str] = &["secret", "token", "password", "privatekey", "apikey"];
    let name: String = name
        .chars()
        .filter(|ch| *ch != '_' && *ch != '-')
        .flat_map(char::to_lowercase)
        .collect();
    NAMES.contains(&name.as_str()) || ENDINGS.iter().any(|ending| name.ends_with(ending))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_strings_become_presence_and_counts_stay() {
        let mut answer = json!({
            "token": "fixture-token", "tokens": 12, "clientSecret": "", "total": {"tokens": 3},
            "rows": [{"accessToken": "fixture", "name": "kept"}], "code": 7,
            "client_secret": "fixture", "api_key": "fixture", "user_code": "ABCD", "max_tokens": 9,
        });
        withhold_secrets(&mut answer);
        assert_eq!(answer, json!({
            "token": {"present": true}, "tokens": 12, "clientSecret": {"present": false},
            "total": {"tokens": 3}, "rows": [{"accessToken": {"present": true}, "name": "kept"}],
            "code": 7,
            "client_secret": {"present": true}, "api_key": {"present": true},
            "user_code": {"present": true}, "max_tokens": 9,
        }));
    }

    #[test]
    fn withheld_fields_leave_their_siblings() {
        let mut answer = json!({"preparations": [
            {"status": {"state": "failed", "logTail": "diagnostics"}},
            {"status": {"state": "ready"}},
        ], "status": {"error": "diagnostics", "phase": "checked"}});
        withhold(&mut answer, "preparations/*/status/logTail".split('/'));
        withhold(&mut answer, "status/error".split('/'));
        assert_eq!(answer, json!({"preparations": [
            {"status": {"state": "failed"}},
            {"status": {"state": "ready"}},
        ], "status": {"phase": "checked"}}));
    }

    #[test]
    fn page_keys_and_changes_are_distinct() {
        let mut keys = std::collections::BTreeSet::new();
        for page in PAGES {
            assert!(keys.insert((page.scope.as_str(), page.key.to_owned())), "{}", page.key);
            for write in page.writes {
                assert!(keys.insert((page.scope.as_str(), format!("{}/{}", page.key, write.name))));
            }
            assert!(page.read.starts_with("/api/v1/"));
        }
    }
}
