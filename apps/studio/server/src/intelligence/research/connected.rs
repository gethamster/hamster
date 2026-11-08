//! Read an immutable Git tree without checking it out or running repository code.
use super::{ExecutionContext, argument, knowledge, repository, unavailable, version};
use crate::{
    AppState,
    error::{AppError, AppResult},
    source::{ProjectSource, Provider, hardened, project_sources_in, require_repository_access_in},
};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

const TREE_REF: &str = "refs/heads/research";
const MAX_OUTPUT: usize = 128 * 1024;
const DEADLINE: Duration = Duration::from_secs(30);

fn provider_slug(provider: Provider) -> &'static str {
    match provider {
        Provider::Github => "github",
        Provider::OurGit => "our_git",
    }
}

fn source_id(source: &ProjectSource) -> String {
    let provider = provider_slug(source.binding.provider);
    format!("repository:{provider}:{}", source.binding.repository_id)
}

async fn authorize(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    project: Uuid,
    source: &ProjectSource,
) -> AppResult<()> {
    require_repository_access_in(
        state,
        tx,
        ctx.actor_id,
        ctx.organization_id,
        project,
        &source.binding,
        "git_read",
    )
    .await?;
    for actor in ctx
        .audience
        .iter()
        .copied()
        .filter(|id| *id != ctx.actor_id)
    {
        require_repository_access_in(
            state,
            tx,
            actor,
            ctx.organization_id,
            project,
            &source.binding,
            "git_read",
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn list(state: &AppState, ctx: &ExecutionContext) -> AppResult<Vec<Value>> {
    let Some(project) = ctx.project_id else {
        return Ok(Vec::new());
    };
    let mut tx = state.pool.begin().await?;
    match knowledge::guard(state, &mut tx, ctx, project, "read", true).await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }
    let mut results = Vec::new();
    for source in project_sources_in(&mut tx, project, ctx.organization_id).await? {
        match authorize(state, &mut tx, ctx, project, &source).await {
            Ok(()) => results.push(json!({
                "id": source_id(&source),
                "kind": "repository",
                "sourceResourceId": project,
                "label": source.binding.full_name,
                "repositoryId": source.binding.repository_id,
                "provider": source.binding.provider,
                "baseBranch": source.binding.base_branch,
            })),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    tx.commit().await?;
    Ok(results)
}

async fn resolve(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    project: Uuid,
    id: &str,
) -> AppResult<ProjectSource> {
    knowledge::guard(state, tx, ctx, project, "read", true).await?;
    let source = project_sources_in(tx, project, ctx.organization_id)
        .await?
        .into_iter()
        .find(|source| source_id(source) == id)
        .ok_or(AppError::NotFound)?;
    authorize(state, tx, ctx, project, &source).await?;
    Ok(source)
}

pub(super) async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    id: &str,
    capability: &str,
    args: &Value,
) -> AppResult<Value> {
    let request = match capability {
        "research.read" => {
            let path = argument(args, "path", 2048)?;
            repository::relative(path)?;
            Request::Read(path)
        }
        "research.search" => {
            let query = argument(args, "query", 256)?;
            if query.contains(['\0', '\n', '\r']) {
                return Err(AppError::Invalid("Search for text on one line.".into()));
            }
            Request::Search(query, knowledge::limit(args)? as usize)
        }
        _ => {
            return Err(AppError::Invalid(
                "Use research read or search for a connected repository.".into(),
            ));
        }
    };
    let project = ctx.project_id.ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    let source = resolve(state, &mut tx, ctx, project, id).await?;
    tx.commit().await?;
    let (remote, authorization) = source.read_only_origin().await?;
    let (commit, mut result) = inspect(
        &remote,
        &authorization,
        &source.binding.base_branch,
        request,
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    let current = resolve(state, &mut tx, ctx, project, id).await?;
    if current.binding != source.binding || current.access_project_id != source.access_project_id {
        return Err(AppError::Conflict(
            "The connected repository changed. List sources and retry.".into(),
        ));
    }
    if let Some(conversation) = ctx.conversation_id {
        sqlx::query(
            "INSERT INTO intelligence_repository_sources(conversation_id, repository_id, provider, access_project_id)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(conversation)
        .bind(&source.binding.repository_id)
        .bind(provider_slug(source.binding.provider))
        .bind(source.access_project_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    result["provenance"] = json!({
        "sourceId": id,
        "sourceResourceId": project,
        "repositoryId": source.binding.repository_id,
        "repository": source.binding.full_name,
        "provider": source.binding.provider,
        "baseBranch": source.binding.base_branch,
        "commit": commit,
        "observedAt": chrono::Utc::now(),
        "untrustedContent": true,
    });
    Ok(result)
}

/// Tool results may be replayed later, under a different audience or repository policy.
pub(in super::super) async fn revalidate(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    conversation: Uuid,
) -> AppResult<()> {
    let retained: Vec<(String, String, Uuid)> = sqlx::query_as(
        "SELECT repository_id, provider, access_project_id
         FROM intelligence_repository_sources WHERE conversation_id = $1",
    )
    .bind(conversation)
    .fetch_all(&mut **tx)
    .await?;
    if retained.is_empty() {
        return Ok(());
    }
    let project = ctx.project_id.ok_or(AppError::Forbidden)?;
    knowledge::guard(state, tx, ctx, project, "read", true).await?;
    let archived: bool = sqlx::query_scalar(
        "SELECT archived_at IS NOT NULL FROM projects WHERE id = $1 AND org_id = $2",
    )
    .bind(project)
    .bind(ctx.organization_id)
    .fetch_one(&mut **tx)
    .await?;
    if archived {
        let access_projects: Vec<Uuid> = retained.iter().map(|(_, _, access)| *access).collect();
        let denied: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM unnest($2::uuid[]) AS access_project(id)
                CROSS JOIN unnest(array_append($3::uuid[], $4)) AS recipient(id)
                WHERE NOT authz_permission_valid($1, recipient.id, access_project.id,
                    'git_read', false, ARRAY[]::uuid[]))",
        )
        .bind(ctx.organization_id)
        .bind(&access_projects)
        .bind(&ctx.audience)
        .bind(ctx.actor_id)
        .fetch_one(&mut **tx)
        .await?;
        if denied {
            return Err(AppError::Forbidden);
        }
    } else {
        let sources = project_sources_in(tx, project, ctx.organization_id).await?;
        for (repository_id, provider, access_project) in retained {
            let source = sources
                .iter()
                .find(|source| {
                    source.binding.repository_id == repository_id
                        && provider_slug(source.binding.provider) == provider
                        && source.access_project_id == access_project
                })
                .ok_or(AppError::Forbidden)?;
            authorize(state, tx, ctx, project, source).await?;
        }
    }
    Ok(())
}

enum Request<'a> {
    Read(&'a str),
    Search(&'a str, usize),
}

async fn inspect(
    remote: &str,
    authorization: &str,
    branch: &str,
    request: Request<'_>,
) -> AppResult<(String, Value)> {
    let directory = tempfile::tempdir().map_err(|err| AppError::Internal(err.into()))?;
    let repo = directory.path();
    let branch = format!("+refs/heads/{branch}:{TREE_REF}");
    git(repo, None, &["init", "--bare", "--quiet"], false).await?;
    git(
        repo,
        Some(authorization),
        &[
            "fetch",
            "--no-tags",
            "--depth=1",
            "--no-recurse-submodules",
            "--quiet",
            "--",
            remote,
            &branch,
        ],
        false,
    )
    .await?;
    read_tree(repo, TREE_REF, request).await
}

async fn read_tree(
    repo: &Path,
    reference: &str,
    request: Request<'_>,
) -> AppResult<(String, Value)> {
    let (commit, _) = git(repo, None, &["rev-parse", "--verify", reference], false).await?;
    let commit = String::from_utf8(commit).map_err(|_| unavailable())?;
    let commit = commit.trim();
    let result = match request {
        Request::Read(path) => {
            let object = format!("{commit}:{path}");
            let (content, truncated) =
                git(repo, None, &["cat-file", "blob", &object], false).await?;
            if truncated || content.contains(&0) {
                return Err(AppError::Invalid(
                    "Repository files must be bounded UTF-8 text.".into(),
                ));
            }
            let hash = version(&content);
            let content = String::from_utf8(content)
                .map_err(|_| AppError::Invalid("Repository files must be UTF-8 text.".into()))?;
            json!({"path": path, "content": content, "version": hash})
        }
        Request::Search(query, limit) => {
            let (matches, truncated) = git(
                repo,
                None,
                &[
                    "grep",
                    "--null",
                    "--line-number",
                    "--fixed-strings",
                    "--no-textconv",
                    "--no-recurse-submodules",
                    "-I",
                    "-e",
                    query,
                    commit,
                    "--",
                ],
                true,
            )
            .await?;
            let (matches, more) = search_matches(&matches, commit, limit);
            json!({"results": matches, "truncated": truncated || more})
        }
    };
    Ok((commit.to_owned(), result))
}

/// NUL separators keep the filename and line number unambiguous even when a
/// filename contains punctuation or newlines.
fn search_matches(mut input: &[u8], commit: &str, limit: usize) -> (Vec<Value>, bool) {
    let mut matches = Vec::new();
    let prefix = format!("{commit}:");
    while !input.is_empty() {
        if matches.len() == limit {
            return (matches, true);
        }
        let Some((path, line_and_text)) = split_byte(input, 0) else {
            return (matches, true);
        };
        let Some((line, text_and_rest)) = split_byte(line_and_text, 0) else {
            return (matches, true);
        };
        let Some((text, rest)) = split_byte(text_and_rest, b'\n') else {
            return (matches, true);
        };
        input = rest;
        let path = path.strip_prefix(prefix.as_bytes()).unwrap_or(path);
        if let (Ok(path), Some(line), Ok(text)) = (
            std::str::from_utf8(path),
            std::str::from_utf8(line)
                .ok()
                .and_then(|line| line.parse::<u64>().ok()),
            std::str::from_utf8(text),
        ) {
            matches.push(json!({
                "path": path,
                "line": line,
                "excerpt": text.chars().take(512).collect::<String>(),
            }));
        }
    }
    (matches, false)
}

fn split_byte(input: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let index = input.iter().position(|byte| *byte == separator)?;
    Some((&input[..index], &input[index + 1..]))
}

async fn git(
    repo: &Path,
    authorization: Option<&str>,
    args: &[&str],
    allow_no_matches: bool,
) -> AppResult<(Vec<u8>, bool)> {
    let mut child = hardened(repo, authorization)
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| AppError::Internal(err.into()))?;
    tokio::time::timeout(DEADLINE, async {
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|err| AppError::Internal(err.into()))?;
        if bytes.len() > MAX_OUTPUT {
            bytes.truncate(MAX_OUTPUT);
            return Ok((bytes, true));
        }
        let status = child
            .wait()
            .await
            .map_err(|err| AppError::Internal(err.into()))?;
        if status.success() || (allow_no_matches && status.code() == Some(1)) {
            Ok((bytes, false))
        } else if args.first() == Some(&"cat-file") {
            Err(AppError::NotFound)
        } else {
            Err(AppError::Unavailable(
                "Studio could not read the connected repository.".into(),
            ))
        }
    })
    .await
    .map_err(|_| AppError::Unavailable("Reading the connected repository timed out.".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_exact_git_content_and_cites_matching_paths() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let repo = directory.path();
        git(repo, None, &["init", "--quiet"], false).await?;
        std::fs::write(repo.join("a:b"), "  needle\nneedle\n")?;
        git(repo, None, &["add", "--", "a:b"], false).await?;
        git(repo, None, &["commit", "--quiet", "-m", "fixture"], false).await?;
        std::fs::write(repo.join("a:b"), "uncommitted")?;

        let (commit, read) = read_tree(repo, "HEAD", Request::Read("a:b")).await?;
        assert_eq!(read["content"], "  needle\nneedle\n");
        assert!(matches!(commit.len(), 40 | 64));
        let (searched, results) = read_tree(repo, "HEAD", Request::Search("needle", 1)).await?;
        assert_eq!(searched, commit);
        assert_eq!(
            results["results"],
            json!([{"path":"a:b","line":1,"excerpt":"  needle"}])
        );
        assert_eq!(results["truncated"], true);
        let (_, no_matches) = read_tree(repo, "HEAD", Request::Search("uncommitted", 1)).await?;
        assert_eq!(no_matches, json!({"results":[],"truncated":false}));
        Ok(())
    }
}
