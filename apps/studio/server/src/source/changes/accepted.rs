//! Accepted source remains visible even when it came from an imported revision.
use super::{AppError, AppResult, Change};
use crate::{AppState, source::git::Checkout};
use serde_json::Value;
use uuid::Uuid;

const SELECT: &str = "SELECT jsonb_build_object('id',s.id,'provider',s.provider,'repositoryId',s.repository_id,'repository',COALESCE(g.full_name,r.full_name,s.repository_id),'branch',s.branch_ref,'commit',s.commit_sha,'reference',s.approval_reference) FROM source_merged_revisions s JOIN projects p ON p.id=s.project_id LEFT JOIN our_git_repositories g ON s.provider='our_git' AND g.id::text=s.repository_id AND (g.project_id=s.project_id OR g.access_project_id=s.project_id) LEFT JOIN project_repositories r ON s.provider='github' AND r.repository_id::text=s.repository_id AND r.project_id=s.project_id";

pub(super) async fn list(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Change>> {
    let rows: Vec<Value> = sqlx::query_scalar(&format!(
        "{SELECT} WHERE s.project_id=$1 AND p.org_id=$2 ORDER BY s.merged_at DESC LIMIT 50"
    ))
    .bind(project)
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.iter().map(project_revision).collect())
}

fn project_revision(row: &Value) -> Change {
    let text = |name: &str| row[name].as_str().unwrap_or_default().to_owned();
    let branch = text("branch").trim_start_matches("refs/heads/").to_owned();
    let commit = text("commit");
    Change {
        id: format!("revision:{}", text("id")),
        provider: text("provider"),
        thread_title: None,
        description: None,
        title: if text("reference").contains(":import:") {
            "Imported source"
        } else {
            "Accepted source"
        }
        .into(),
        repository_id: text("repositoryId"),
        repository: text("repository"),
        branch: branch.clone(),
        base_branch: branch,
        head_sha: commit.clone(),
        base_sha: None,
        thread_id: None,
        url: None,
        author: None,
        state: "merged".into(),
        reason: None,
        merge_sha: Some(commit),
        blockers: Vec::new(),
        can_review: false,
        can_approve: false,
        can_reject: false,
        latest_change_id: None,
        held_reason: None,
        previous_heads: None,
        merge: None,
        checks: Vec::new(),
        evidence_check: None,
        checks_wait: None,
        files: None,
        diff: None,
    }
}

pub(super) async fn detail(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    details: bool,
) -> AppResult<Change> {
    let row: Value = sqlx::query_scalar(&format!(
        "{SELECT} WHERE s.project_id=$1 AND p.org_id=$2 AND s.id=$3"
    ))
    .bind(project)
    .bind(org)
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let mut change = project_revision(&row);
    if !details {
        return Ok(change);
    }
    if change.provider == "github" {
        return super::github::accepted(state, org, project, change).await;
    }
    let remote: Option<String> = sqlx::query_scalar("SELECT c.public_config->>'remote' FROM our_git_repositories r JOIN provider_connections c ON c.id=r.id JOIN projects p ON p.id=r.project_id WHERE r.project_id=$1 AND r.id::text=$2 AND c.org_id=$3 AND c.state='active' AND r.selected AND p.archived_at IS NULL AND c.public_config ? 'remote'")
        .bind(project).bind(&change.repository_id).bind(org).fetch_optional(&state.pool).await?;
    let Some(remote) = remote else {
        return Ok(change);
    };
    let checkout = Checkout::fetch(&remote, &change.base_branch, &change.base_branch).await?;
    let title = checkout
        .run(
            &["show", "--format=%s", "--no-patch", &change.head_sha, "--"],
            None,
            None,
        )
        .await?;
    change.title = title;
    let stats = checkout
        .listing(&[
            "show",
            "--format=",
            "--numstat",
            "-z",
            "--no-renames",
            &change.head_sha,
            "--",
        ])
        .await?;
    let files = super::our_git::parse_stats(&stats);
    let paths: Vec<&str> = files
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let diff = checkout
        .patch(
            &[
                "show",
                "--format=",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                &change.head_sha,
                "--",
            ],
            &paths,
        )
        .await?;
    change.diff = Some(diff);
    change.files = Some(files);
    Ok(change)
}
