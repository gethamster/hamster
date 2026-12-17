//! Automatically prepare project dependencies through the managed build service.
//! Source credentials stay in Studio; only verified artifacts reach thread boot.
use crate::managed_releases::client::{Client, NotTaken};
use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
    system_mcp::links::ProjectSettingsPage,
};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{path::Path as FilePath, time::Duration};
use studio_identity::settings::{
    Authority, Caller, Definition, Entries, Field, Resolution, SafeValue, Scope, Target, ValueKind,
    Visibility,
};
use tokio::process::Command;
use uuid::Uuid;

mod slots;
#[cfg(test)]
pub(crate) mod slots_tests;
mod tip;

const TEXT: ValueKind = ValueKind::Text { max_chars: None };

pub(crate) const SETTING: Definition = Definition {
    key: "delivery/dependencies",
    scope: Scope::Project,
    page: "dependencies",
    label: "Delivery dependencies",
    search_words: &[
        "dependency cache",
        "dependency caches",
        "preparation",
        "rebuild caches",
        "cache status",
    ],
    entries: Entries::One {
        kind: ValueKind::Fields {
            fields: &[
                Field {
                    name: "available",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "caches",
                    kind: ValueKind::Records {
                        fields: &[
                            Field {
                                name: "repository",
                                kind: TEXT,
                            },
                            Field {
                                name: "workspace",
                                kind: TEXT,
                            },
                            Field {
                                name: "ecosystem",
                                kind: TEXT,
                            },
                            Field {
                                name: "platform",
                                kind: TEXT,
                            },
                            Field {
                                name: "state",
                                kind: TEXT,
                            },
                        ],
                    },
                },
            ],
        },
        visibility: Visibility::Hidden,
        resolve: |state, caller| Box::pin(read_setting(state, caller)),
        change: None,
    },
};

async fn read_setting(state: &AppState, caller: Caller<'_>) -> AppResult<Resolution> {
    let (Authority::Agent(grant), Target::Project(project)) = (caller.authority, caller.target)
    else {
        return Ok(Resolution::Refused);
    };
    if project != grant.project_id {
        return Ok(Resolution::Refused);
    }
    let overview = match project_overview(state, grant.actor_id, grant.org_id, project).await {
        Ok(overview) => overview,
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Resolution::Refused),
        Err(error) => return Err(error),
    };
    let caches = if overview.available {
        overview.preparations.iter().map(cache_record).collect()
    } else {
        Vec::new()
    };
    Ok(Resolution::NeedsPerson {
        value: SafeValue::Fields(
            [
                ("available", SafeValue::Boolean(overview.available)),
                ("caches", SafeValue::Records(caches)),
            ]
            .into(),
        ),
        reason: "Open Delivery → Dependencies in signed-in Studio to see preparation details or rebuild caches when available.",
        url: ProjectSettingsPage::Dependencies.url(state.config.origin(), project),
    })
}

fn cache_record(record: &Value) -> std::collections::BTreeMap<&'static str, SafeValue> {
    let safe = |key: &str| {
        record[key]
            .as_str()
            .map_or(SafeValue::Absent, |value| SafeValue::Text(value.to_owned()))
    };
    let status = &record["status"];
    let outcome = status["result"]["outcome"]["status"].as_str();
    let state = match outcome.or_else(|| status["build"]["state"].as_str()) {
        Some("failed") => "failed",
        _ if outcome == Some("succeeded") => "ready",
        _ if outcome == Some("unsupported") => "unsupported",
        _ => "preparing",
    };
    [
        ("repository", safe("repository")),
        ("workspace", safe("workspace")),
        ("ecosystem", safe("ecosystem")),
        ("platform", safe("platform")),
        ("state", SafeValue::Text(state.into())),
    ]
    .into()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/projects/{project}/dependency-preparations",
            get(overview),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/dependency-preparations/retry",
            post(retry),
        )
        .route(
            "/internal/dependency-preparations/threads/{thread}",
            get(thread_artifacts),
        )
        .route(
            "/internal/dependency-preparations/threads/{thread}/artifacts/{build}/{digest}",
            get(download),
        )
}

async fn client(state: &AppState, project: Uuid) -> AppResult<Option<Client>> {
    let row =
        sqlx::query("SELECT org_id,backend_tenant_id,backend_project_id FROM projects WHERE id=$1")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let org: Uuid = row.get("org_id");
    let tenant: Option<String> = row.get("backend_tenant_id");
    let backend: Option<String> = row.get("backend_project_id");
    // Preparation uses the project's own scope even when its Releases panel links
    // to an externally managed application pipeline.
    Client::preparation_scope(
        org,
        tenant.as_deref().unwrap_or(&org.to_string()),
        backend.as_deref().unwrap_or(&project.to_string()),
    )
}

fn runtimes() -> AppResult<Vec<Value>> {
    let values: Vec<Value> = serde_json::from_str(
        &studio_core::env::var("STUDIO_DEPENDENCY_RUNTIMES_JSON").unwrap_or_else(|_| "[]".into()),
    )
    .map_err(|error| AppError::Internal(error.into()))?;
    for value in &values {
        if !matches!(
            value["platform"].as_str(),
            Some("linux/amd64" | "linux/arm64")
        ) || !value["base_image"].as_str().is_some_and(base_reference)
            || !value["implementation"].as_str().is_some_and(hex)
        {
            return Err(AppError::Unavailable(
                "Dependency preparation runtime is invalid.".into(),
            ));
        }
    }
    Ok(values)
}

fn base_reference(reference: &str) -> bool {
    reference
        .rsplit_once("@sha256:")
        .is_some_and(|(name, hash)| !name.is_empty() && hex(hash))
        || reference.strip_prefix("sha256:").is_some_and(hex)
}

/// `owner/name` (or `name` alone) from the path of a clone address: never its scheme, host,
/// port or credentials.
fn repository_name(remote: &str) -> Option<String> {
    let path = match remote.split_once("://") {
        // `scheme://[user@]host[:port]/path`
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        // `user@host:path`, as SSH writes it
        None => remote.split_once(':').map_or(remote, |(_, path)| path),
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.rsplit('/').filter(|part| !part.is_empty());
    let name = parts.next()?;
    Some(
        parts
            .next()
            .map_or_else(|| name.to_owned(), |owner| format!("{owner}/{name}")),
    )
}

fn hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

// Preparation status can include compiler output and private dependency paths.
// Our Git content follows its live Git grant; GitHub keeps its source authority.
async fn project_source_read(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<()> {
    let ours: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected) OR EXISTS(SELECT 1 FROM project_dependency_preparations WHERE project_id=$1 AND request->'source'->>'provider'='our_git')")
        .bind(project).fetch_one(&state.pool).await?;
    if ours {
        state.authz.check(actor, org, project, "git_read").await?;
    }
    Ok(())
}

async fn thread_source_read(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repositories: &Value,
) -> AppResult<()> {
    if repositories
        .as_array()
        .into_iter()
        .flatten()
        .any(|binding| binding["provider"] == "our_git")
    {
        state.authz.check(actor, org, project, "git_read").await?;
    }
    Ok(())
}

struct ProjectOverview {
    preparations: Vec<Value>,
    available: bool,
}

async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let overview = project_overview(&state, user.user_id, org, project).await?;
    let may_retry = state
        .authz
        .check(user.user_id, org, project, "approve")
        .await
        .is_ok();
    Ok(Json(
        json!({"preparations":overview.preparations,"available":overview.available,"permissions":{"retry":may_retry}}),
    ))
}

async fn project_overview(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<ProjectOverview> {
    state.authz.check(actor, org, project, "read").await?;
    project_source_read(state, actor, org, project).await?;
    let records: Vec<(Value, Option<String>)> = sqlx::query_as("SELECT jsonb_build_object('repositoryId',repository_id,'workspace',workspace,'ecosystem',ecosystem,'platform',platform,'fingerprint',fingerprint,'buildId',build_id,'status',status,'updatedAt',updated_at),request->'source'->>'remote' FROM project_dependency_preparations WHERE project_id=$1 ORDER BY repository_id,workspace,ecosystem,platform")
        .bind(project).fetch_all(&state.pool).await?;
    // The page groups caches by repository, so each record names its repository as `owner/name`.
    let records: Vec<Value> = records
        .into_iter()
        .map(|(mut record, remote)| {
            if let Some(name) = remote.as_deref().and_then(repository_name) {
                record["repository"] = json!(name);
            }
            record
        })
        .collect();
    Ok(ProjectOverview {
        preparations: records,
        available: client(state, project).await?.is_some() && !runtimes()?.is_empty(),
    })
}

async fn retry(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "approve")
        .await?;
    project_source_read(&state, user.user_id, org, project).await?;
    sqlx::query(
        "UPDATE project_dependency_preparations SET retry_requested=true WHERE project_id=$1",
    )
    .bind(project)
    .execute(&state.pool)
    .await?;
    Ok(Json(json!({"requested":true})))
}

/// Owner authority is checked in addition to live source authorization for the
/// thread's original actor and immutable repository binding.
async fn thread_scope(
    state: &AppState,
    headers: &HeaderMap,
    thread: Uuid,
) -> AppResult<(Uuid, Value)> {
    agent_access::owner_auth(state, headers).await?;
    let row = sqlx::query("SELECT r.project_id,w.actor_id,w.org_id FROM resources r JOIN team_work w ON w.thread_id=r.id WHERE r.id=$1 AND r.kind='thread'")
        .bind(thread).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    state
        .authz
        .check(
            row.get("actor_id"),
            row.get("org_id"),
            row.get("project_id"),
            "read",
        )
        .await?;
    let mut tx = state.pool.begin().await?;
    let (repositories, _) =
        crate::source::thread_repositories(&mut tx, thread, row.get("actor_id")).await?;
    tx.commit().await?;
    thread_source_read(
        state,
        row.get("actor_id"),
        row.get("org_id"),
        row.get("project_id"),
        &repositories,
    )
    .await?;
    Ok((row.get("project_id"), repositories))
}

async fn current_artifacts(
    state: &AppState,
    project: Uuid,
    repositories: &Value,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query("SELECT repository_id,request,build_id,status FROM project_dependency_preparations WHERE project_id=$1")
        .bind(project).fetch_all(&state.pool).await?;
    let authorized_sources = crate::source::project_sources(&state.pool, project).await?;
    let mut artifacts = Vec::new();
    for row in rows {
        let repository: String = row.get("repository_id");
        let Some(binding) = repositories
            .as_array()
            .into_iter()
            .flatten()
            .find(|binding| binding["repositoryId"] == repository)
        else {
            continue;
        };
        if !authorized_sources.iter().any(|source| {
            serde_json::from_value::<crate::source::RepositoryBinding>(binding.clone())
                .is_ok_and(|binding| source.binding == binding)
        }) {
            continue;
        }
        let request: Value = row.get("request");
        if request["source_inputs"]
            .as_object()
            .into_iter()
            .flat_map(|inputs| inputs.values())
            .any(|input| {
                !authorized_sources.iter().any(|source| {
                    source.binding.repository_id
                        == input["source"]["repository_id"]
                            .as_str()
                            .unwrap_or_default()
                        && source_remote(source)
                            == input["source"]["remote"].as_str().unwrap_or_default()
                        && source.binding.base_branch
                            == input["source"]["branch"].as_str().unwrap_or_default()
                })
            })
        {
            continue;
        }
        let status: Value = row.get("status");
        if status["result"]["outcome"]["status"] != "succeeded"
            || !status["receipt_sha256"].as_str().is_some_and(hex)
        {
            continue;
        }
        let build: String = row.get("build_id");
        artifacts.push(json!({"repository":binding,"build_id":build,
            "preparation":request["preparation"],"receipt_sha256":status["receipt_sha256"],
            "artifacts":status["result"]["outcome"]["artifacts"]}));
    }
    Ok(artifacts)
}

async fn thread_artifacts(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let (project, repositories) = thread_scope(&state, &headers, thread).await?;
    let base_image: Option<String> = sqlx::query_scalar("SELECT data->>'image' FROM audit_events WHERE resource_id=$1 AND action='thread.start_image' ORDER BY created_at DESC LIMIT 1")
        .bind(thread).fetch_optional(&state.pool).await?.flatten();
    Ok(Json(
        json!({"base_image":base_image,"preparations":current_artifacts(&state, project, &repositories).await?}),
    ))
}

async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((thread, build, digest)): Path<(Uuid, String, String)>,
) -> AppResult<Response> {
    let (project, repositories) = thread_scope(&state, &headers, thread).await?;
    if !hex(&build) || !hex(&digest) {
        return Err(AppError::NotFound);
    }
    let records = current_artifacts(&state, project, &repositories).await?;
    let permitted = records.iter().any(|record| {
        record["build_id"] == build
            && record["artifacts"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|artifact| artifact["sha256"] == digest)
    });
    if !permitted {
        return Err(AppError::Forbidden);
    }
    let client = client(&state, project).await?.ok_or(AppError::NotFound)?;
    let (upstream, size) = client.artifact(&build, &digest).await?;
    let stream = futures::stream::try_unfold((upstream, size), |(mut response, left)| async move {
        match response.chunk().await.map_err(std::io::Error::other)? {
            Some(chunk) if chunk.len() as u64 <= left => {
                let remaining = left - chunk.len() as u64;
                Ok(Some((chunk, (response, remaining))))
            }
            None if left == 0 => Ok(None),
            _ => Err(std::io::Error::other(
                "Preparation artifact transfer changed size",
            )),
        }
    });
    Response::builder()
        .header("content-type", "application/octet-stream")
        .header("content-length", size)
        .header("x-content-sha256", digest)
        .header("cache-control", "private, no-store")
        .body(Body::from_stream(stream))
        .map_err(|error| AppError::Internal(error.into()))
}

async fn output(command: &mut Command) -> AppResult<Vec<u8>> {
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .map_err(|_| AppError::Unavailable("Dependency discovery timed out.".into()))?
        .map_err(|error| AppError::Internal(error.into()))?;
    if !output.status.success() || output.stdout.len() > 8 * 1024 * 1024 {
        return Err(AppError::Unavailable("Dependency discovery failed.".into()));
    }
    Ok(output.stdout)
}

async fn discover(
    source: &crate::source::ProjectSource,
    commit: &str,
    runtime: &Value,
) -> AppResult<(Value, String)> {
    let bundle = source.bundle(Some(commit)).await?;
    let temp = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
    let checkout = temp.path().join("repository");
    let tree = bundle.checkout(&checkout, commit).await?;
    let runtime_file = temp.path().join("runtime.json");
    tokio::fs::write(
        &runtime_file,
        serde_json::to_vec(runtime).map_err(|error| AppError::Internal(error.into()))?,
    )
    .await
    .map_err(|error| AppError::Internal(error.into()))?;
    let script = studio_core::env::var("STUDIO_DEPENDENCY_PREPARATION_SCRIPT")
        .unwrap_or_else(|_| "/usr/local/lib/system/dependency-preparation/preparation.py".into());
    if !FilePath::new(&script).is_absolute() {
        return Err(AppError::Unavailable(
            "Preparation script must be installation-owned.".into(),
        ));
    }
    let bytes = output(
        Command::new(
            studio_core::env::var("STUDIO_DEPENDENCY_PYTHON").unwrap_or_else(|_| "python3".into()),
        )
        .arg("-I")
        .arg(script)
        .arg("discover")
        .arg("--repository")
        .arg(&checkout)
        .arg("--runtime")
        .arg(runtime_file),
    )
    .await?;
    Ok((
        serde_json::from_slice(&bytes).map_err(|error| AppError::Internal(error.into()))?,
        tree,
    ))
}

fn source_request(source: &crate::source::ProjectSource, client: &Client) -> Value {
    let provider = match source.binding.provider {
        crate::source::Provider::Github => "github",
        crate::source::Provider::OurGit => "our_git",
    };
    json!({"provider":provider,"tenant_id":client.tenant,"project_id":client.project,
        "repository_id":source.binding.repository_id,"remote":source_remote(source),
        "branch":source.binding.base_branch,"credential_env":null,"credential_broker":"studio"})
}

fn source_remote(source: &crate::source::ProjectSource) -> String {
    source
        .binding
        .remote
        .clone()
        .unwrap_or_else(|| format!("https://github.com/{}.git", source.binding.full_name))
}

fn revision(
    source: &crate::source::ProjectSource,
    client: &Client,
    commit: &str,
    tree: &str,
) -> Value {
    json!({"schema_version":1,"tenant_id":client.tenant,"project_id":client.project,
        "repository_id":source.binding.repository_id,"branch_ref":format!("refs/heads/{}",source.binding.base_branch),
        "commit_sha":commit,"tree_sha":tree})
}

async fn private_inputs(
    sources: &[crate::source::ProjectSource],
    client: &Client,
    selection: &Value,
) -> AppResult<(Value, Vec<Value>)> {
    let mut inputs = serde_json::Map::new();
    let mut mappings = Vec::new();
    for dependency in selection["git_dependencies"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let remote = dependency["remote"].as_str().ok_or(AppError::NotFound)?;
        // Only currently linked sources receive project credentials. Public Git
        // dependencies remain ordinary anonymous fetches in the isolated job.
        let Some(source) = sources.iter().find(|source| {
            source_remote(source).trim_end_matches(".git") == remote.trim_end_matches(".git")
        }) else {
            continue;
        };
        let commit = dependency["commit"].as_str().ok_or(AppError::NotFound)?;
        let name = dependency["input"].as_str().ok_or(AppError::NotFound)?;
        let bundle = source.bundle(Some(commit)).await?;
        let temp = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
        let tree = bundle.checkout(&temp.path().join("source"), commit).await?;
        inputs.insert(name.into(), json!({"source":source_request(source,client),"revision":revision(source,client,commit,&tree)}));
        mappings.push(dependency.clone());
    }
    Ok((Value::Object(inputs), mappings))
}

async fn save(
    state: &AppState,
    project: Uuid,
    repository: &str,
    platform: &str,
    selection: &Value,
    commit: &str,
    request: &Value,
    build: &str,
    status: &Value,
) -> AppResult<()> {
    sqlx::query("INSERT INTO project_dependency_preparations(project_id,repository_id,platform,workspace,ecosystem,fingerprint,source_commit,request,build_id,status) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(project_id,repository_id,platform,workspace,ecosystem) DO UPDATE SET fingerprint=EXCLUDED.fingerprint,source_commit=EXCLUDED.source_commit,request=EXCLUDED.request,build_id=EXCLUDED.build_id,status=CASE WHEN EXCLUDED.build_id<>'' AND project_dependency_preparations.build_id=EXCLUDED.build_id THEN project_dependency_preparations.status ELSE EXCLUDED.status END,retry_requested=false,updated_at=now()")
        .bind(project).bind(repository).bind(platform).bind(selection["workspace"].as_str().unwrap_or("."))
        .bind(selection["ecosystem"].as_str().unwrap_or("unknown")).bind(selection["fingerprint"].as_str().unwrap_or_default())
        .bind(commit).bind(request).bind(build).bind(status).execute(&state.pool).await?;
    Ok(())
}

/// One pass over a project: request what its repositories need, retire what they no
/// longer need, then read the results. A Studio that a newer one with other runtimes
/// is replacing only reads results.
async fn reconcile(state: &AppState, project: Uuid, passes: &mut slots::Passes) -> AppResult<()> {
    let Some(client) = client(state, project).await? else {
        return Ok(());
    };
    let configured_runtimes = runtimes()?;
    if !slots::current(state, &configured_runtimes).await? {
        refresh(state, project, &client).await?;
        return Ok(());
    }
    let archived: bool =
        sqlx::query_scalar("SELECT archived_at IS NOT NULL FROM projects WHERE id=$1")
            .bind(project)
            .fetch_one(&state.pool)
            .await?;
    if archived {
        // No thread starts in an archived project, so nothing reads its preparations.
        // Another project on the same Releases scope keeps the scope's slots.
        if !slots::shared_scope(state, &client).await? {
            client.retire_preparations().await?;
        }
        passes.forget(&format!("{project}/"));
        sqlx::query("DELETE FROM project_dependency_preparations WHERE project_id=$1")
            .bind(project)
            .execute(&state.pool)
            .await?;
        return Ok(());
    }
    let sources = crate::source::project_sources(&state.pool, project).await?;
    let old_repositories: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT repository_id FROM project_dependency_preparations WHERE project_id=$1",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    for repository in old_repositories {
        if !sources
            .iter()
            .any(|source| source.binding.repository_id == repository)
        {
            client.retire_preparation(&repository, None).await?;
            passes.forget(&format!("{project}/{repository}/"));
            sqlx::query("DELETE FROM project_dependency_preparations WHERE project_id=$1 AND repository_id=$2").bind(project).bind(repository).execute(&state.pool).await?;
        }
    }
    let obsolete: Vec<(String,String,String,String)> = sqlx::query_as("SELECT repository_id,workspace,ecosystem,platform FROM project_dependency_preparations WHERE project_id=$1").bind(project).fetch_all(&state.pool).await?;
    for (repository, workspace, ecosystem, platform) in obsolete {
        if configured_runtimes
            .iter()
            .any(|runtime| runtime["platform"] == platform)
        {
            continue;
        }
        client
            .retire_preparation(&repository, Some((&workspace, &ecosystem, &platform)))
            .await?;
        sqlx::query("DELETE FROM project_dependency_preparations WHERE project_id=$1 AND repository_id=$2 AND platform=$3 AND workspace=$4 AND ecosystem=$5").bind(project).bind(repository).bind(platform).bind(workspace).bind(ecosystem).execute(&state.pool).await?;
    }
    // A retry is taken once. A flag that stayed set made every pass ask Releases to
    // build each failed preparation again.
    let retried: Vec<String> = sqlx::query_scalar("UPDATE project_dependency_preparations SET retry_requested=false WHERE project_id=$1 AND retry_requested RETURNING repository_id").bind(project).fetch_all(&state.pool).await?;
    for repository in &retried {
        passes.forget(&format!("{project}/{repository}/"));
    }
    for source in &sources {
        let retried = retried.contains(&source.binding.repository_id);
        // Whether Releases was asked for anything of this repository in this pass.
        let asked = std::sync::atomic::AtomicBool::new(false);
        // A merge during the pass moves the tip: the pass continues at the new one.
        let source_result: AppResult<()> = async {
        let Some(mut at) = tip::Followed::start(source.tip().await?) else {
            return Ok(());
        };
        'tip: loop {
        let commit = at.commit().to_owned();
        let commit = commit.as_str();
        for mut runtime in configured_runtimes.clone() {
            runtime["repository_name"] = json!(
                source
                    .binding
                    .full_name
                    .rsplit('/')
                    .next()
                    .unwrap_or("repository")
            );
            let key = format!("{project}/{}/{}/{}", source.binding.repository_id, json!(source.binding), runtime);
            if passes.settled(&key, commit) {
                continue;
            }
            // A retry whose request Releases did not take goes with the next attempt.
            let retry = retried || passes.retry_owed(&key, commit);
            let (discovery, tree) = discover(source, commit, &runtime).await?;
            asked.store(true, std::sync::atomic::Ordering::Relaxed);
            let platform = runtime["platform"].as_str().unwrap_or_default();
            let mut retained = Vec::new();
            let mut not_taken = false;
            for selection in discovery["preparations"].as_array().into_iter().flatten() {
                retained.push((
                    selection["workspace"].as_str().unwrap_or(".").to_owned(),
                    selection["ecosystem"]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_owned(),
                ));
                let result: Result<(Value, String), NotTaken> = async {
                    let (inputs,mappings) = private_inputs(&sources,&client,selection).await.map_err(|error| {
                        tracing::warn!(%project, %error, "private dependency sources of a workspace could not be read");
                        NotTaken::default()
                    })?;
                    let request = json!({"source":source_request(source,&client),"revision":revision(source,&client,commit,&tree),"platform":platform,"source_inputs":inputs,"retry":retry,
                        "preparation":{"workspace":selection["workspace"],"ecosystem":selection["ecosystem"],"fingerprint":selection["fingerprint"],"base_image":runtime["base_image"],
                            "implementation_sha256":runtime["implementation"],"runtime":runtime,"selection":selection,"git_dependencies":mappings}});
                    let build = client.prepare(&request).await?;
                    let id = build["id"].as_str().ok_or(NotTaken::default())?.to_owned();
                    Ok((request,id))
                }.await;
                match result {
                    Ok((request, id)) => {
                        save(
                            state,
                            project,
                            &source.binding.repository_id,
                            platform,
                            selection,
                            commit,
                            &request,
                            &id,
                            &json!({}),
                        )
                        .await?
                    }
                    Err(error) => {
                        if tip::moved(&error, commit, source.tip()).await {
                            // What was requested at the old tip is requested again at the new one.
                            if at.moved(source.tip().await?) {
                                continue 'tip;
                            }
                            return Ok(());
                        }
                        tracing::warn!(%project, repository = %source.binding.repository_id, workspace = selection["workspace"].as_str().unwrap_or("."), ecosystem = selection["ecosystem"].as_str().unwrap_or("unknown"),
                            selection_bytes = selection.to_string().len(), %error, "workspace dependency preparation could not be requested");
                        not_taken = true;
                        save(state,project,&source.binding.repository_id,platform,selection,commit,&json!({}),"",&slots::unrequested(error)).await?;
                    }
                }
            }
            for unsupported in discovery["unsupported"].as_array().into_iter().flatten() {
                retained.push((
                    unsupported["workspace"].as_str().unwrap_or(".").to_owned(),
                    unsupported["ecosystem"]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_owned(),
                ));
                client
                    .retire_preparation(
                        &source.binding.repository_id,
                        Some((
                            unsupported["workspace"].as_str().unwrap_or("."),
                            unsupported["ecosystem"].as_str().unwrap_or("unknown"),
                            platform,
                        )),
                    )
                    .await?;
                save(state,project,&source.binding.repository_id,platform,unsupported,commit,&json!({}),"",&json!({"result":{"outcome":{"status":"unsupported","reason":unsupported["reason"]}}})).await?;
            }
            let old: Vec<(String,String)> = sqlx::query_as("SELECT workspace,ecosystem FROM project_dependency_preparations WHERE project_id=$1 AND repository_id=$2 AND platform=$3").bind(project).bind(&source.binding.repository_id).bind(platform).fetch_all(&state.pool).await?;
            for (workspace, ecosystem) in old {
                if retained.contains(&(workspace.clone(), ecosystem.clone())) {
                    continue;
                }
                client
                    .retire_preparation(
                        &source.binding.repository_id,
                        Some((&workspace, &ecosystem, platform)),
                    )
                    .await?;
                sqlx::query("DELETE FROM project_dependency_preparations WHERE project_id=$1 AND repository_id=$2 AND platform=$3 AND workspace=$4 AND ecosystem=$5").bind(project).bind(&source.binding.repository_id).bind(platform).bind(workspace).bind(ecosystem).execute(&state.pool).await?;
            }
            if not_taken {
                passes.deferred(key, commit, retry);
            } else {
                passes.requested(key, commit);
            }
        }
        return Ok(());
        }
        }.await;
        if let Err(error) = source_result {
            tracing::warn!(%project, repository = %source.binding.repository_id, %error, "repository preparation unavailable; continuing other repositories");
            if retried && !asked.load(std::sync::atomic::Ordering::Relaxed) {
                // Releases was asked for nothing, so the retry is still owed.
                sqlx::query("UPDATE project_dependency_preparations SET retry_requested=true WHERE project_id=$1 AND repository_id=$2")
                    .bind(project).bind(&source.binding.repository_id).execute(&state.pool).await?;
            }
        }
    }
    let upstream = refresh(state, project, &client).await?;
    // A pass can outlast a release: only a Studio that is still the current one
    // retires what another Studio may have requested meanwhile.
    if !slots::current(state, &configured_runtimes).await? {
        return Ok(());
    }
    // Every slot this pass could request is requested and recorded by now. What is
    // left in Releases without a reader, or for a thread image that is gone, leaves.
    let retired =
        slots::retire_unwanted(state, project, &client, &configured_runtimes, &upstream).await;
    for repository in slots::unsettled(state, project, &upstream).await? {
        passes.forget(&format!("{project}/{repository}/"));
    }
    retired
}

/// Copies the state of each current preparation in Releases to Studio's record of it.
async fn refresh(state: &AppState, project: Uuid, client: &Client) -> AppResult<Value> {
    let current = client.get("preparations").await?;
    for upstream in current.as_array().into_iter().flatten() {
        let mut record = upstream.clone();
        if record["result"]["outcome"]["status"] == "failed" {
            let cached: Option<String> = sqlx::query_scalar("SELECT status->>'logTail' FROM project_dependency_preparations WHERE project_id=$1 AND build_id=$2 LIMIT 1")
                .bind(project).bind(record["build"]["id"].as_str().unwrap_or_default()).fetch_optional(&state.pool).await?.flatten();
            if let Some(tail) = cached {
                record["logTail"] = json!(tail);
            } else if let Ok(tail) = failure_log(client, &record).await {
                record["logTail"] = json!(tail);
            }
        }
        if let Some(id) = record["build"]["id"].as_str() {
            sqlx::query("UPDATE project_dependency_preparations SET status=$3,updated_at=now() WHERE project_id=$1 AND build_id=$2")
                .bind(project).bind(id).bind(&record).execute(&state.pool).await?;
        }
    }
    Ok(current)
}

async fn failure_log(client: &Client, record: &Value) -> AppResult<String> {
    let build = record["build"]["id"].as_str().ok_or(AppError::NotFound)?;
    let mut text = String::new();
    for artifact in record["result"]["logs"]
        .as_array()
        .into_iter()
        .flatten()
        .take(4)
    {
        let digest = artifact["sha256"]
            .as_str()
            .filter(|value| hex(value))
            .ok_or(AppError::NotFound)?;
        let expected = artifact["size"]
            .as_u64()
            .filter(|size| *size <= 4 * 1024 * 1024)
            .ok_or(AppError::NotFound)?;
        let (mut response, size) = client.artifact(build, digest).await?;
        if size != expected {
            return Err(AppError::NotFound);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| AppError::Internal(error.into()))?
        {
            if bytes.len().saturating_add(chunk.len()) > expected as usize {
                return Err(AppError::NotFound);
            }
            bytes.extend_from_slice(&chunk);
        }
        use sha2::Digest;
        if bytes.len() != expected as usize || hex::encode(sha2::Sha256::digest(&bytes)) != digest {
            return Err(AppError::NotFound);
        }
        let tail = &bytes[bytes.len().saturating_sub(16384)..];
        text.push_str(&crate::log_redact::redact(&String::from_utf8_lossy(tail)));
        text.push('\n');
    }
    Ok(text)
}

/// Reconciles one project unless another Studio is doing so. Two Studios run while a
/// release replaces one; both asking for the same retry would each start a build, and
/// the stored build would be whichever saved last. The one that skips looks again on
/// its next pass.
async fn reconcile_alone(
    state: &AppState,
    project: Uuid,
    passes: &mut slots::Passes,
) -> AppResult<()> {
    // A pass asks Releases for builds, so the lock is held on its own connection, never in a
    // pooled transaction.
    let key = format!("studio.dependency-preparation:{project}");
    let Some(alone) = crate::db_lock::Exclusive::try_take(&state.pool, &key).await? else {
        return Ok(());
    };
    let reconciled = reconcile(state, project, passes).await;
    alone.release().await?;
    reconciled
}

/// Polling makes source-event loss and restarts harmless. Failed projects do not
/// prevent independent projects from preparing their dependencies.
pub async fn run(state: AppState) {
    let mut passes = slots::Passes::default();
    slots::keep_standing(state.clone()).await;
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = pass(&state, &mut passes).await {
            tracing::warn!(%error, "dependency preparation projects unavailable");
        }
    }
}

/// One pass over every project.
async fn pass(state: &AppState, passes: &mut slots::Passes) -> AppResult<()> {
    let configured_runtimes = runtimes()?;
    passes.standing(slots::current(state, &configured_runtimes).await?);
    // An archived project is listed only while it still has preparations to retire.
    let projects: Vec<Uuid> = sqlx::query_scalar("SELECT project_id FROM project_dependency_preparations UNION SELECT r.project_id FROM (SELECT project_id FROM project_repositories UNION SELECT project_id FROM our_git_repositories WHERE selected) r JOIN projects p ON p.id=r.project_id AND p.archived_at IS NULL")
        .fetch_all(&state.pool).await?;
    for project in projects {
        if let Err(error) = reconcile_alone(state, project, passes).await {
            tracing::warn!(%project, %error, "dependency preparation unavailable; threads use ordinary installation");
        }
    }
    if slots::current(state, &configured_runtimes).await?
        && let Err(error) = slots::retire_orphans(state).await
    {
        tracing::warn!(%error, "dependency preparation slots of projects that are gone could not be retired");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn exercise_permissions(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    stranger: Uuid,
    project: Uuid,
) -> anyhow::Result<()> {
    let user = |id| CurrentUser {
        user_id: id,
        session_id: Uuid::new_v4(),
    };
    assert!(
        overview(State(state.clone()), user(stranger), Path((org, project)))
            .await
            .is_err()
    );
    let selection = json!({"workspace":".","ecosystem":"rust","fingerprint":"f".repeat(64)});
    let request = json!({"preparation":{"workspace":".","ecosystem":"rust"}});
    let success = json!({"receipt_sha256":"c".repeat(64),"result":{"outcome":{"status":"succeeded","artifacts":[]}}});
    save(
        state,
        project,
        "43",
        "linux/arm64",
        &selection,
        &"a".repeat(40),
        &request,
        &"b".repeat(64),
        &success,
    )
    .await?;
    let listing = overview(State(state.clone()), user(actor), Path((org, project)))
        .await?
        .0;
    assert_eq!(listing["preparations"].as_array().unwrap().len(), 1);
    assert_eq!(listing["permissions"]["retry"], true);
    assert!(
        retry(State(state.clone()), user(stranger), Path((org, project)))
            .await
            .is_err()
    );
    let _ = retry(State(state.clone()), user(actor), Path((org, project))).await?;
    let requested: bool = sqlx::query_scalar(
        "SELECT retry_requested FROM project_dependency_preparations WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    assert!(requested);
    let binding = json!([{"provider":"github","repositoryId":"43","fullName":"example/component","defaultBranch":"release"}]);
    assert_eq!(current_artifacts(state, project, &binding).await?.len(), 1);
    assert!(
        current_artifacts(state, project, &json!([]))
            .await?
            .is_empty()
    );
    let wrong = json!([{"provider":"github","repositoryId":"43","fullName":"other/component","defaultBranch":"release"}]);
    assert!(current_artifacts(state, project, &wrong).await?.is_empty());
    assert!(
        current_artifacts(state, Uuid::new_v4(), &binding)
            .await?
            .is_empty()
    );
    let ours = json!([{"provider":"our_git","repositoryId":Uuid::new_v4(),"fullName":"example/component","defaultBranch":"main"}]);
    let read_role = Uuid::new_v4();
    let read_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Preparation Git reader',ARRAY['git_read'])")
        .bind(read_role).bind(org).execute(&state.pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(read_grant).bind(org).bind(project).bind(actor).bind(read_role).execute(&state.pool).await?;
    thread_source_read(state, actor, org, project, &ours).await?;
    let deny_role = Uuid::new_v4();
    let deny_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Preparation Git denial',ARRAY['git_read'])")
        .bind(deny_role).bind(org).execute(&state.pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'deny')")
        .bind(deny_grant).bind(org).bind(project).bind(actor).bind(deny_role).execute(&state.pool).await?;
    state.authz.check(actor, org, project, "read").await?;
    assert!(matches!(
        thread_source_read(state, actor, org, project, &ours).await,
        Err(AppError::Forbidden)
    ));
    // Revoking Our Git permission does not change GitHub's established contract.
    thread_source_read(state, actor, org, project, &binding).await?;
    let _ = overview(State(state.clone()), user(actor), Path((org, project))).await?;
    let _ = retry(State(state.clone()), user(actor), Path((org, project))).await?;
    // Retained Our Git results stay protected even after repository selection changes.
    sqlx::query("UPDATE project_dependency_preparations SET request=jsonb_set(request,'{source}','{\"provider\":\"our_git\"}') WHERE project_id=$1")
        .bind(project).execute(&state.pool).await?;
    assert!(matches!(
        overview(State(state.clone()), user(actor), Path((org, project))).await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        retry(State(state.clone()), user(actor), Path((org, project))).await,
        Err(AppError::Forbidden)
    ));
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(deny_grant)
        .execute(&state.pool)
        .await?;
    sqlx::query("DELETE FROM authz_roles WHERE id=$1")
        .bind(deny_role)
        .execute(&state.pool)
        .await?;
    thread_source_read(state, actor, org, project, &ours).await?;
    let _ = overview(State(state.clone()), user(actor), Path((org, project))).await?;
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(read_grant)
        .execute(&state.pool)
        .await?;
    sqlx::query("DELETE FROM authz_roles WHERE id=$1")
        .bind(read_role)
        .execute(&state.pool)
        .await?;
    sqlx::query("DELETE FROM project_dependency_preparations WHERE project_id=$1")
        .bind(project)
        .execute(&state.pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod repository_name_tests {
    use super::repository_name;

    #[test]
    fn names_a_repository_without_its_host_or_credentials() {
        let cases = [
            ("https://github.com/acme/api.git", Some("acme/api")),
            (
                "https://foundry.example.com/git/acme/system.git",
                Some("acme/system"),
            ),
            ("ssh://git@git.example.com/acme/web/", Some("acme/web")),
            ("git@github.com:acme/tools.git", Some("acme/tools")),
            ("https://git.example.com/repo", Some("repo")),
            ("http://127.0.0.1:8080/repo", Some("repo")),
            ("http://127.0.0.1:8080/acme/repo.git", Some("acme/repo")),
            ("https://deploy@host/repo", Some("repo")),
            ("https://git.example.com/", None),
        ];
        for (remote, name) in cases {
            assert_eq!(repository_name(remote).as_deref(), name, "{remote}");
        }
    }
}
