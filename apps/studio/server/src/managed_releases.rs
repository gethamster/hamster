//! Optional managed Releases settings; installation Updates remain separate.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;
mod action_secrets;
mod artifacts;
mod build_secrets;
pub(crate) mod client;
mod hold_terms;
mod holds;
mod mutations;
pub(crate) mod source_credentials;
#[cfg(test)]
mod tests;
pub mod thread_holds;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/managed-releases/{tenant}/{project}/source-approval", axum::routing::post(source_credentials::approval))
        .route("/internal/managed-releases/{tenant}/{project}/action-secrets", axum::routing::post(action_secrets::lease))
        .route("/internal/managed-releases/{tenant}/{project}/build-secrets", axum::routing::post(build_secrets::lease))
        .route("/internal/managed-releases/{tenant}/{project}/source-credential", axum::routing::post(source_credentials::lease))
        .route("/internal/managed-releases/{tenant}/{project}/holds", get(holds::read))
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/releases",
            get(overview).put(mutations::save),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/releases/builds/{build}",
            get(build),
        )
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/builds/{build}/artifacts/{digest}", get(artifacts::download))
}

async fn build(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, build)): Path<(Uuid, Uuid, String)>,
    Query(query): Query<RepositoryQuery>,
) -> AppResult<Json<Value>> {
    if build.len() != 64 || !build.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::NotFound);
    }
    let scope = resolve(&state, &user, org, project, &query).await?;
    let (client, repository) = {
        let (client, bound) = scope.configured(org)?.ok_or_else(unavailable)?;
        (client, bound.repository_id.clone())
    };
    let mut body = client.get_segments(&["builds", &build]).await?;
    let source = selected_source(&state, org, project, repository.as_deref())
        .await
        .ok()
        .flatten();
    attach_change(&state, org, project, source.as_ref(), &mut body["build"]).await;
    Ok(Json(body))
}

async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<RepositoryQuery>,
) -> AppResult<Json<Value>> {
    let resolution = resolve(&state, &user, org, project, &query).await?;
    let Some((client, scope)) = resolution.configured(org)? else {
        return Ok(Json(
            json!({"available":false,"configuration":null,"builds":[],"repositories":resolution.repositories}),
        ));
    };
    let (configuration, mut builds, capabilities, source) = tokio::try_join!(
        client.get("configuration"),
        client.get("builds"),
        client.get("capabilities"),
        selected_source(&state, org, project, scope.repository_id.as_deref())
    )?;
    let project = scope.credentials_project_id;
    let mut connection = state.pool.acquire().await?;
    let current = crate::variables::build_snapshot(
        &mut connection,
        project,
        configuration["environment"].as_str().unwrap_or(""),
    )
    .await;
    let secrets = crate::variables::build_secrets_snapshot(
        &mut connection,
        project,
        configuration["environment"].as_str().unwrap_or(""),
    )
    .await?;
    let mut variables_changed = secrets
        != configuration
            .get("secrets")
            .cloned()
            .unwrap_or_else(|| json!({}))
        || current.map_or(true, |values| {
            json!(values)
                != configuration
                    .get("variables")
                    .cloned()
                    .unwrap_or_else(|| json!({}))
        });
    for phase in ["publication", "deployment"] {
        if let Some(saved) = configuration.get(phase).filter(|value| value.is_object()) {
            let current = crate::variables::binding_snapshot(
                &mut connection,
                project,
                configuration["environment"].as_str().unwrap_or(""),
                phase,
            )
            .await?;
            if saved.get("variables").cloned().unwrap_or_else(|| json!({})) != current["variables"]
                || saved.get("secrets").cloned().unwrap_or_else(|| json!({})) != current["secrets"]
            {
                variables_changed = true;
            }
        }
    }
    if let Value::Array(items) = &mut builds
        && items
            .iter()
            .any(|build| build["source"]["commit_sha"].as_str().is_some())
    {
        let notes = commit_notes(&state, org, project, source.as_ref()).await;
        for build in items.iter_mut() {
            attach_change_note(build, &notes);
        }
    }
    Ok(Json(
        json!({"available":true,"configuration":projection(&configuration),"configurationEditable":client.configuration_editable,"builds":builds,"source":source,"publicationAvailable":capabilities["publication"]==true,"postBuildAvailable":capabilities["post_build"]==true,"variablesChanged":client.configuration_editable && variables_changed,"repositoryId":scope.repository_id,"repositories":resolution.repositories}),
    ))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RepositoryQuery {
    repository_id: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct Scope {
    pub(crate) repository_id: Option<String>,
    pub(crate) backend_tenant_id: String,
    pub(crate) backend_project_id: String,
    credentials_project_id: Uuid,
}

struct Resolution {
    selected: Option<Scope>,
    repositories: Vec<Value>,
    archived: bool,
}

impl Resolution {
    fn configured(&self, org: Uuid) -> AppResult<Option<(client::Client, &Scope)>> {
        let Some(scope) = self.selected.as_ref() else {
            return Ok(None);
        };
        let Some(mut client) =
            client::Client::configured(org, &scope.backend_tenant_id, &scope.backend_project_id)?
        else {
            return Ok(None);
        };
        client.configuration_editable &= !self.archived;
        Ok(Some((client, scope)))
    }
}

fn unavailable() -> AppError {
    AppError::Unavailable("Managed Releases is not configured for this repository.".into())
}

async fn resolve(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
    query: &RepositoryQuery,
) -> AppResult<Resolution> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let (scopes, archived) = project_scopes(state, org, project).await?;
    if scopes.iter().any(|scope| scope.repository_id.is_some()) {
        let repository_sources = sources(state, org, project).await?;
        let repositories = scopes.iter().filter_map(|scope| {
            let id = scope.repository_id.as_deref()?;
            let source = repository_sources.iter().find(|source| source["repositoryId"] == id);
            Some(json!({"repositoryId":id,"name":source.and_then(|source| source["name"].as_str()).unwrap_or(id)}))
        }).collect();
        let selected = match query.repository_id.as_deref() {
            Some(id) => Some(
                scopes
                    .into_iter()
                    .find(|scope| scope.repository_id.as_deref() == Some(id))
                    .ok_or(AppError::NotFound)?,
            ),
            None if scopes.len() == 1 => scopes.into_iter().next(),
            None => None,
        };
        return Ok(Resolution {
            selected,
            repositories,
            archived,
        });
    }
    if let Some(repository) = query.repository_id.as_deref() {
        let selected = selected_source(state, org, project, None).await?;
        if !selected.is_some_and(|source| source["repositoryId"] == repository) {
            return Err(AppError::NotFound);
        }
    }
    Ok(Resolution {
        selected: scopes.into_iter().next().map(|mut scope| {
            scope.repository_id = query.repository_id.clone();
            scope
        }),
        repositories: Vec::new(),
        archived,
    })
}

/// Resolve a project's Releases scopes once: repository mappings take precedence over the
/// project binding and instance default. Callers retain their own authorization and selection.
pub(crate) async fn project_scopes(
    state: &AppState,
    org: Uuid,
    project: Uuid,
) -> AppResult<(Vec<Scope>, bool)> {
    let row = sqlx::query("SELECT backend_tenant_id,backend_project_id,archived_at IS NOT NULL AS archived FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let archived: bool = row.get("archived");
    let scopes = sqlx::query_as::<_, Scope>("SELECT s.repository_id,s.backend_tenant_id,s.backend_project_id,s.credentials_project_id FROM source_release_scopes s JOIN projects owner ON owner.id=s.project_id JOIN projects credentials ON credentials.id=s.credentials_project_id AND credentials.org_id=owner.org_id WHERE owner.org_id=$2 AND (s.project_id=$1 OR ($3 AND s.credentials_project_id=$1)) ORDER BY s.repository_id")
        .bind(project).bind(org).bind(archived).fetch_all(&state.pool).await?;
    if !scopes.is_empty() {
        return Ok((scopes, archived));
    }
    let binding: (Option<String>, Option<String>) =
        (row.get("backend_tenant_id"), row.get("backend_project_id"));
    let backend = match binding {
        (Some(tenant), Some(backend)) => Some((tenant, backend)),
        (None, None) => Some((org.to_string(), project.to_string())),
        _ => None,
    };
    Ok((
        backend
            .into_iter()
            .map(|(backend_tenant_id, backend_project_id)| Scope {
                repository_id: None,
                backend_tenant_id,
                backend_project_id,
                credentials_project_id: project,
            })
            .collect(),
        archived,
    ))
}

async fn sources(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Value>> {
    let our_git: Vec<(Uuid, String, String, Value)> = sqlx::query_as("SELECT r.id,r.full_name,r.base_branch,p.public_config FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND r.selected AND p.org_id=$2 AND p.library_id='our-git' AND p.state='active' ORDER BY r.full_name")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    if !our_git.is_empty() {
        return Ok(our_git.into_iter().map(|(id, name, branch, public)| {
            json!({"provider":"our_git","repositoryId":id.to_string(),"name":name,"branch":branch,"remote":public["remote"]})
        }).collect());
    }
    let github: Vec<(i64,String,String)> = sqlx::query_as("SELECT repository_id,full_name,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 AND org_id=$2 AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected) ORDER BY full_name")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    Ok(github.into_iter().map(|(id, name, branch)| {
        json!({"provider":"github","repositoryId":id.to_string(),"name":name,"branch":branch,"remote":format!("https://github.com/{name}.git")})
    }).collect())
}

async fn selected_source(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    repository_id: Option<&str>,
) -> AppResult<Option<Value>> {
    let sources = sources(state, org, project).await?;
    Ok(match repository_id {
        Some(id) => sources
            .into_iter()
            .find(|source| source["repositoryId"] == id),
        None if sources.len() == 1 => sources.into_iter().next(),
        None => None,
    })
}

fn projection(configuration: &Value) -> Value {
    if configuration.is_null() {
        Value::Null
    } else {
        json!({
            "mode":configuration["mode"], "revision":configuration["revision"], "recipe":configuration["recipe"],
            "platform":configuration["platform"], "requiredChecks":configuration["required_checks"],
            "environment":configuration["environment"].as_str().unwrap_or(""),
            "publicationMethod":if configuration["publication"].is_object(){"recipe"}else{"destination"},
            "publicationSecretNames":configuration["publication"]["secrets"].as_object().map(|v|v.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "deploymentSecretNames":configuration["deployment"]["secrets"].as_object().map(|v|v.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "secretNames":configuration["secrets"].as_object().map(|values| values.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "variableNames":configuration["variables"].as_object().map(|values| values.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "source":{"provider":configuration["source"]["provider"],"repositoryId":configuration["source"]["repository_id"],"branch":configuration["source"]["branch"]}
        })
    }
}

#[derive(Clone)]
struct CommitNote {
    title: String,
    files: Vec<String>,
    author: Option<String>,
}

struct CachedNotes {
    at: Instant,
    notes: HashMap<String, CommitNote>,
}

const NOTES_FRESH: Duration = Duration::from_secs(20);
const NOTES_KEPT: usize = 32;

static NOTE_CACHE: LazyLock<Mutex<HashMap<String, CachedNotes>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

async fn attach_change(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: Option<&Value>,
    build: &mut Value,
) {
    let Some(sha) = build["source"]["commit_sha"].as_str().map(str::to_owned) else {
        return;
    };
    let mut notes = commit_notes(state, org, project, source).await;
    // The branch list has subjects only. One open build can afford its own commit.
    if notes.get(&sha).is_none_or(|note| note.files.is_empty())
        && let Some(mut note) = github_commit_note(state, org, project, source, &sha).await
    {
        if note.author.is_none() {
            note.author = notes.get(&sha).and_then(|previous| previous.author.clone());
        }
        notes.insert(sha, note);
    }
    attach_change_note(build, &notes);
}

fn attach_change_note(build: &mut Value, notes: &HashMap<String, CommitNote>) {
    let Some(sha) = build["source"]["commit_sha"].as_str() else {
        return;
    };
    let Some(note) = notes.get(sha) else { return };
    let mut change = json!({"title": note.title});
    if !note.files.is_empty() {
        change["files"] = json!(note.files);
    }
    if let Some(author) = &note.author {
        change["author"] = json!(author);
    }
    build["change"] = change;
}

/// Subjects are immutable per commit. A failed read keeps the last good set for this branch.
async fn commit_notes(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: Option<&Value>,
) -> HashMap<String, CommitNote> {
    let Some(source) = source else {
        return HashMap::new();
    };
    let Some(key) = source["provider"]
        .as_str()
        .zip(source["repositoryId"].as_str())
        .zip(source["branch"].as_str())
        .map(|((provider, repository), branch)| {
            format!("{org}:{project}:{provider}:{repository}:{branch}")
        })
    else {
        return HashMap::new();
    };
    {
        let cache = NOTE_CACHE.lock().await;
        if let Some(entry) = cache.get(&key)
            && entry.at.elapsed() < NOTES_FRESH
        {
            return entry.notes.clone();
        }
    }
    let loaded = tokio::time::timeout(
        Duration::from_secs(8),
        load_notes(state, org, project, source),
    )
    .await
    .ok()
    .and_then(Result::ok);
    let mut cache = NOTE_CACHE.lock().await;
    let notes = loaded.unwrap_or_else(|| {
        cache
            .get(&key)
            .map(|entry| entry.notes.clone())
            .unwrap_or_default()
    });
    store_notes(&mut cache, key, notes.clone());
    notes
}

fn store_notes(
    cache: &mut HashMap<String, CachedNotes>,
    key: String,
    notes: HashMap<String, CommitNote>,
) {
    if cache.len() >= NOTES_KEPT
        && !cache.contains_key(&key)
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, entry)| entry.at)
            .map(|(key, _)| key.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(
        key,
        CachedNotes {
            at: Instant::now(),
            notes,
        },
    );
}

/// Files for the open build. A miss is remembered so the 5s poll does not refetch.
async fn github_commit_note(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: Option<&Value>,
    sha: &str,
) -> Option<CommitNote> {
    let source = source?;
    if source["provider"] != "github"
        || sha.len() != 40
        || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let key = format!("{org}:{project}:commit:{sha}");
    {
        let cache = NOTE_CACHE.lock().await;
        if let Some(entry) = cache.get(&key)
            && entry.at.elapsed() < NOTES_FRESH
        {
            return entry.notes.get(sha).cloned();
        }
    }
    let loaded = tokio::time::timeout(
        Duration::from_secs(8),
        load_github_commit(state, org, project, source, sha),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    let mut cache = NOTE_CACHE.lock().await;
    let notes = match &loaded {
        Some(note) => HashMap::from([(sha.to_owned(), note.clone())]),
        None => cache
            .get(&key)
            .map(|entry| entry.notes.clone())
            .unwrap_or_default(),
    };
    let note = notes.get(sha).cloned();
    store_notes(&mut cache, key, notes);
    note
}

async fn load_github_commit(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: &Value,
    sha: &str,
) -> AppResult<Option<CommitNote>> {
    let Some(full_name) = source["name"].as_str() else {
        return Ok(None);
    };
    let Some(repository) = source["repositoryId"]
        .as_str()
        .and_then(|id| id.parse::<i64>().ok())
    else {
        return Ok(None);
    };
    // A repository waiting for its binder has no notes yet.
    let grant =
        match crate::github::authority::Grant::load(&state.pool, org, project, repository as u64)
            .await
        {
            Ok(Some(grant)) => grant,
            Ok(None) | Err(crate::error::AppError::BinderWaiting(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
    let app = match crate::github::GitHubApp::configured().await {
        Ok(app) => app,
        Err(crate::error::AppError::NotConfigured(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let (message, files, author) = app.commit_change(&grant, full_name, sha).await?;
    let Some(title) = commit_subject(&message) else {
        return Ok(None);
    };
    Ok(Some(CommitNote {
        title,
        files: files
            .into_iter()
            .filter(|path| changed_file(path))
            .take(12)
            .collect(),
        author: commit_author(&author),
    }))
}

async fn load_notes(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: &Value,
) -> AppResult<HashMap<String, CommitNote>> {
    let provider = source["provider"].as_str().unwrap_or("");
    let branch = source["branch"].as_str().unwrap_or("");
    let mut notes = HashMap::new();
    match provider {
        "our_git" => {
            let Some(remote) = source["remote"].as_str() else {
                return Ok(notes);
            };
            for (sha, (subject, files, author)) in
                crate::source::branch_subjects(remote, branch).await?
            {
                if let Some(title) = commit_subject(&subject) {
                    notes.insert(
                        sha,
                        CommitNote {
                            title,
                            files: files
                                .into_iter()
                                .filter(|path| changed_file(path))
                                .take(12)
                                .collect(),
                            author: commit_author(&author),
                        },
                    );
                }
            }
        }
        "github" => {
            let Some(full_name) = source["name"].as_str() else {
                return Ok(notes);
            };
            let Some(repository) = source["repositoryId"]
                .as_str()
                .and_then(|id| id.parse::<i64>().ok())
            else {
                return Ok(notes);
            };
            // A repository waiting for its binder has no notes yet.
            let grant = match crate::github::authority::Grant::load(
                &state.pool,
                org,
                project,
                repository as u64,
            )
            .await
            {
                Ok(Some(grant)) => grant,
                Ok(None) | Err(crate::error::AppError::BinderWaiting(_)) => return Ok(notes),
                Err(error) => return Err(error),
            };
            let app = match crate::github::GitHubApp::configured().await {
                Ok(app) => app,
                Err(crate::error::AppError::NotConfigured(_)) => return Ok(notes),
                Err(error) => return Err(error),
            };
            for (sha, (message, author)) in app.commit_subjects(&grant, full_name, branch).await? {
                if let Some(title) = commit_subject(&message) {
                    notes.insert(
                        sha,
                        CommitNote {
                            title,
                            files: Vec::new(),
                            author: commit_author(&author),
                        },
                    );
                }
            }
        }
        _ => {}
    }
    Ok(notes)
}

fn commit_author(name: &str) -> Option<String> {
    let mut author = String::new();
    for ch in name.lines().next()?.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if author.chars().count() >= 80 {
            break;
        }
        author.push(ch);
    }
    let author = author.trim().to_owned();
    (!author.is_empty()).then_some(author)
}

fn commit_subject(message: &str) -> Option<String> {
    let mut title = String::new();
    for ch in message.lines().next()?.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if title.chars().count() >= 200 {
            break;
        }
        title.push(ch);
    }
    let title = title.trim().to_owned();
    (!title.is_empty()).then_some(title)
}

fn changed_file(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && !path.chars().any(char::is_control)
        && std::path::Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
}

#[cfg(test)]
mod subject_tests {
    use super::*;

    #[test]
    fn subject_is_the_first_line_without_controls() {
        assert_eq!(
            commit_subject("fix: quote the decision\n\nbody").as_deref(),
            Some("fix: quote the decision")
        );
        assert_eq!(commit_subject("  \nbare").as_deref(), None);
        assert_eq!(
            commit_subject("bad\u{0007}title").as_deref(),
            Some("badtitle")
        );
    }
}
