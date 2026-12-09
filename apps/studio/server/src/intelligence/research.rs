//! Read-only access to connected repositories and operator-approved sources.
mod connected;
mod public;
mod repository;
pub(super) use connected::revalidate;

use super::{ExecutionContext, knowledge};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const MAX_SOURCE_BYTES: usize = 256 * 1024;
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    id: String,
    label: String,
    organization_id: Uuid,
    resource_id: Uuid,
    #[serde(flatten)]
    location: Location,
}
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Location {
    Public {
        #[serde(rename = "baseUrl")]
        base_url: String,
    },
    Repository {
        root: String,
        files: Vec<String>,
    },
}
fn unavailable() -> AppError {
    AppError::Unavailable("Research source is not configured or is unavailable.".into())
}
/// Files of the operator-approved repository sources attached to one project, for
/// vocabulary bootstrap: a team that keeps its glossary as code gets it read as
/// high-trust evidence. Content never supplies authority; it is evidence only.
pub(crate) fn project_repository_files(org: Uuid, project: Uuid) -> Vec<(String, String)> {
    let Ok(sources) = configured() else {
        return Vec::new();
    };
    sources
        .iter()
        .filter(|s| s.organization_id == org && s.resource_id == project)
        .filter_map(|s| match &s.location {
            Location::Repository { root, files } => {
                repository::read_all(root, files).ok().map(|read| {
                    read.into_iter()
                        .map(|(f, c)| (format!("research:{}/{f}", s.id), c))
                        .collect::<Vec<_>>()
                })
            }
            Location::Public { .. } => None,
        })
        .flatten()
        .collect()
}

fn configured() -> AppResult<Vec<Source>> {
    let raw = studio_core::env::var("STUDIO_RESEARCH_SOURCES_JSON").unwrap_or_else(|_| "[]".into());
    if raw.len() > 128 * 1024 {
        return Err(unavailable());
    }
    let sources: Vec<Source> = serde_json::from_str(&raw).map_err(|_| unavailable())?;
    let mut ids = std::collections::BTreeSet::new();
    if sources.len() > 64
        || sources.iter().any(|s| {
            s.id.is_empty()
                || s.id.len() > 64
                || !s
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || s.label.is_empty()
                || s.label.len() > 160
                || !ids.insert((s.organization_id, s.id.clone()))
        })
    {
        return Err(unavailable());
    }
    for source in &sources {
        match &source.location {
            Location::Public { base_url } => {
                public::approved_url(base_url, "")?;
            }
            Location::Repository { root, files } => {
                if !std::path::Path::new(root).is_absolute()
                    || root.len() > 4096
                    || files.is_empty()
                    || files.len() > 128
                {
                    return Err(unavailable());
                }
                for file in files {
                    repository::relative(file)?;
                }
            }
        }
    }
    Ok(sources)
}
async fn authorized(state: &AppState, ctx: &ExecutionContext, source: &Source) -> AppResult<()> {
    if source.organization_id != ctx.organization_id {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    knowledge::guard(state, &mut tx, ctx, source.resource_id, "read", true).await?;
    tx.commit().await?;
    Ok(())
}
fn argument<'a>(args: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= max)
        .ok_or_else(|| AppError::Invalid(format!("Invalid research {key}.")))
}
/// Lines a read returns when the caller names no count, and the most one read returns.
/// A read stays in the agent's context for every later model call, so the agent reads the
/// part it needs (a search result's line, a function) and asks for the next part if it needs more.
const READ_DEFAULT_LINES: usize = 200;
const READ_MAX_LINES: usize = 500;

/// The 1-based first line and line count of a read. Values out of range are brought into range.
fn read_window(args: &Value) -> (usize, usize) {
    let number = |key: &str| args[key].as_u64().map(|n| n.min(u32::MAX as u64) as usize);
    (
        number("startLine").unwrap_or(1).max(1),
        number("lineCount")
            .unwrap_or(READ_DEFAULT_LINES)
            .clamp(1, READ_MAX_LINES),
    )
}

/// The requested lines of a file, with what the agent needs to read the rest: where the
/// part starts and ends, how long the file is, and whether lines follow. `version` is the
/// digest of the whole file, so a citation names the same file whichever part was read.
fn read_result(path: &str, content: &str, version: &str, (start, count): (usize, usize)) -> Value {
    let total = content.lines().count();
    let lines: Vec<&str> = content.lines().skip(start - 1).take(count).collect();
    let end = start - 1 + lines.len();
    json!({
        "path": path,
        "content": lines.join("\n"),
        "startLine": start,
        "endLine": end,
        "totalLines": total,
        "truncated": end < total,
        "version": version,
    })
}
fn version(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}
fn provenance(source: &Source) -> Value {
    json!({"sourceId":source.id,"sourceResourceId":source.resource_id,"label":source.label,"observedAt":chrono::Utc::now(),"untrustedContent":true})
}
/// Called by the ordinary authenticated intelligence capability router.
pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    args: Value,
) -> AppResult<Value> {
    let sources = configured()?;
    if capability == "research.list" {
        let requested_project = match args.get("projectId").and_then(Value::as_str) {
            Some(raw) => Some(
                Uuid::parse_str(raw)
                    .map_err(|_| AppError::Invalid("Invalid projectId.".into()))?,
            ),
            None => None,
        };
        let (list_state, list_ctx, fallback_non_home) = if let Some(pid) = requested_project
            && Some(pid) != ctx.project_id
        {
            let allowed = super::projects::AllowedProjects::load(state, ctx).await?;
            if !allowed.contains(pid) {
                return Ok(json!({ "sources": [] }));
            }
            (
                allowed.state_for(state, pid)?,
                allowed.context_for(ctx, pid)?,
                allowed.fallback(),
            )
        } else {
            (state.clone(), ctx.clone(), false)
        };
        let mut result = connected::list(&list_state, &list_ctx, fallback_non_home).await?;
        for source in sources
            .iter()
            .filter(|s| s.organization_id == list_ctx.organization_id)
            .filter(|s| {
                requested_project.is_none_or(|pid| s.resource_id == pid)
            })
        {
            match authorized(&list_state, &list_ctx, source).await {
                Ok(()) => {
                    let mut item = json!({"id":source.id,"sourceResourceId":source.resource_id,"label":source.label});
                    match &source.location {
                        Location::Public { base_url } => {
                            item["kind"] = json!("public");
                            item["baseUrl"] = json!(base_url);
                        }
                        Location::Repository { files, .. } => {
                            item["kind"] = json!("repository");
                            item["paths"] = json!(files);
                        }
                    }
                    result.push(item);
                }
                Err(AppError::Forbidden | AppError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        if result.is_empty() {
            return Ok(json!({
                "sources": result,
                "nextStep": "No repository or research source is connected to this project yet. Call source_readiness so the Source card appears in chat and the person can connect a GitHub repository or create a Built-in Git repository."
            }));
        }
        return Ok(json!({"sources":result}));
    }
    let id = argument(&args, "sourceId", 128)?;
    if id.starts_with("repository:") {
        return connected::execute(state, ctx, id, capability, &args).await;
    }
    let source = sources
        .iter()
        .find(|s| s.organization_id == ctx.organization_id && s.id == id)
        .ok_or_else(unavailable)?;
    authorized(state, ctx, source).await?;
    let mut result = match (&source.location, capability) {
        (Location::Public { base_url }, "research.fetch") => {
            let path = args["path"]
                .as_str()
                .filter(|s| s.len() <= 2048)
                .ok_or_else(|| AppError::Invalid("Invalid research path.".into()))?;
            public::fetch(base_url, path).await?
        }
        (Location::Repository { root, files }, "research.read" | "research.search") => {
            let root = root.clone();
            let files = files.clone();
            let search = capability == "research.search";
            let value = argument(
                &args,
                if search { "query" } else { "path" },
                if search { 256 } else { 2048 },
            )?
            .to_owned();
            let limit = args
                .get("limit")
                .map(|v| {
                    v.as_u64().filter(|n| (1..=20).contains(n)).ok_or_else(|| {
                        AppError::Invalid("Research result limit must be 1–20.".into())
                    })
                })
                .transpose()?
                .unwrap_or(10) as usize;
            let window = read_window(&args);
            tokio::task::spawn_blocking(move || {
                repository::read_or_search(&root, &files, &value, search, limit, window)
            })
            .await
            .map_err(|_| unavailable())??
        }
        _ => {
            return Err(AppError::Invalid(
                "This source does not support the requested research operation.".into(),
            ));
        }
    };
    // Recheck current actor and all recipients after IO and before releasing any text.
    authorized(state, ctx, source).await?;
    result["provenance"] = provenance(source);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_read_returns_the_requested_lines_and_where_the_rest_is() {
        let file: String = (1..=450).map(|n| format!("line {n}\n")).collect();
        let first = read_result("a.rs", &file, "sha256:v", read_window(&json!({})));
        assert_eq!(first["startLine"], 1);
        assert_eq!(first["endLine"], READ_DEFAULT_LINES);
        assert_eq!(first["totalLines"], 450);
        assert_eq!(first["truncated"], true);
        assert!(first["content"].as_str().unwrap().ends_with("line 200"));
        let part = read_result(
            "a.rs",
            &file,
            "sha256:v",
            read_window(&json!({"startLine": 440, "lineCount": 50})),
        );
        assert_eq!(part["content"].as_str().unwrap().lines().count(), 11);
        assert_eq!(
            (&part["startLine"], &part["endLine"]),
            (&json!(440), &json!(450))
        );
        assert_eq!(part["truncated"], false);
        assert_eq!(part["version"], "sha256:v");
        // Out-of-range values are brought into range, never refused.
        assert_eq!(
            read_window(&json!({"startLine": 0, "lineCount": 9_000})),
            (1, READ_MAX_LINES)
        );
        let past = read_result(
            "a.rs",
            &file,
            "sha256:v",
            read_window(&json!({"startLine": 900})),
        );
        assert_eq!(past["content"], "");
        assert_eq!(past["totalLines"], 450);
        assert_eq!(past["truncated"], false);
    }
    #[test]
    fn configured_sources_bind_content_to_existing_acl_resources() {
        let org = Uuid::new_v4();
        let resource = Uuid::new_v4();
        let source:Source=serde_json::from_value(json!({"id":"docs","label":"Approved docs","organizationId":org,"resourceId":resource,"kind":"public","baseUrl":"https://example.com/docs/"})).unwrap();
        assert_eq!(source.organization_id, org);
        assert_eq!(source.resource_id, resource);
        assert!(matches!(source.location, Location::Public { .. }));
        let p = provenance(&source);
        assert_eq!(p["sourceResourceId"], resource.to_string());
        assert!(p.get("root").is_none());
        assert_eq!(p["untrustedContent"], true);
        assert_ne!(version(b"first"), version(b"second"));
    }
}
