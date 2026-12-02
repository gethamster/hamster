//! Tells a thread when Releases ships its merged change: a `change` entry `published` when a
//! succeeded publish build contains it, and `deployed` when a succeeded deploy build does
//! (accepted decision "A change's outcomes reach every follower"). Followers hear both through
//! `thread.activity`, the member who merged it included.
//!
//! Releases builds the newest commit and skips the merges in between, so a build contains a
//! change when its commit is a merge Studio recorded on the same repository and branch at or
//! after that change's own merge. The watcher asks Releases for a project's recent builds once
//! per pass ([`INTERVAL`]), never once per change, and only while a change merged in the last
//! [`WATCH_FOR`] is not yet live there. An instance without Releases records nothing.
use super::{Build, BuildDetail, Mode, invalid_receipt};
use crate::{
    AppState, error::AppResult, managed_releases::client::Client, repeated_warning::Repeats,
};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

pub const INTERVAL: Duration = Duration::from_secs(30);
/// How long after its merge a change is watched for its release.
const WATCH_FOR: &str = "24 hours";
/// Recent builds read per project each pass.
const BUILDS: &str = "50";
/// Build details read per project each pass, newest candidate first.
const DETAILS: usize = 6;
const LOCK: &str = "studio.release-watch";
/// The failure each project last logged: Releases refusing a project fails every pass.
static FAILURES: Repeats<Uuid> = Repeats::new();

/// Runs forever, one pass per interval; one Studio at a time.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = pass(&state).await {
            tracing::warn!(%error, "Release watch pending");
        }
    }
}

async fn pass(state: &AppState) -> AppResult<()> {
    let Some(alone) = crate::db_lock::Exclusive::try_take(&state.pool, LOCK).await? else {
        return Ok(());
    };
    let watched = watch(state).await;
    alone.release().await?;
    watched
}

/// A merged change not yet live: where it merged, when, and whether it is already published.
#[derive(sqlx::FromRow)]
struct Waiting {
    id: Uuid,
    project_id: Uuid,
    org_id: Uuid,
    backend_tenant_id: Option<String>,
    backend_project_id: Option<String>,
    repository_id: String,
    branch_ref: String,
    merged_at: DateTime<Utc>,
    published: bool,
}

async fn watch(state: &AppState) -> AppResult<()> {
    let waiting: Vec<Waiting> = sqlx::query_as(&format!(
        "SELECT s.id,s.project_id,p.org_id,p.backend_tenant_id,p.backend_project_id,r.repository_id,r.branch_ref,r.merged_at,
           EXISTS(SELECT 1 FROM thread_activity a WHERE a.org_id=p.org_id AND a.kind='change' AND a.subject_id='submission:'||s.id::text AND a.data->>'state'='published') AS published
         FROM {} JOIN projects p ON p.id=s.project_id
         WHERE s.state='merged' AND s.approved_by IS NOT NULL AND p.archived_at IS NULL
           AND r.merged_at>now()-interval '{WATCH_FOR}'
           AND NOT EXISTS(SELECT 1 FROM thread_activity a WHERE a.org_id=p.org_id AND a.kind='change' AND a.subject_id='submission:'||s.id::text AND a.data->>'state'='deployed')
         ORDER BY s.project_id,r.merged_at",
        super::APPROVED_OUR_GIT
    ))
    .fetch_all(&state.pool)
    .await?;
    for project in waiting.chunk_by(|a, b| a.project_id == b.project_id) {
        let id = project[0].project_id;
        match watch_project(state, project).await {
            Ok(()) => {
                if FAILURES.recovered(&id) {
                    tracing::info!(project = %id, "Release watch for a project runs again");
                }
            }
            Err(error) => {
                if FAILURES.failed(id, &error.to_string()) {
                    tracing::warn!(project = %id, %error,
                        "Release watch for a project pending: its merged changes get no release status until Releases answers for it; logged again when the error changes");
                }
            }
        }
    }
    Ok(())
}

async fn watch_project(state: &AppState, waiting: &[Waiting]) -> AppResult<()> {
    let first = &waiting[0];
    let client = match (&first.backend_tenant_id, &first.backend_project_id) {
        (Some(tenant), Some(backend)) => Client::configured(first.org_id, tenant, backend)?,
        (None, None) => Client::configured(
            first.org_id,
            &first.org_id.to_string(),
            &first.project_id.to_string(),
        )?,
        _ => None,
    };
    let Some(client) = client else {
        return Ok(());
    };
    let builds: Vec<Build> =
        serde_json::from_value(client.get_query(&["builds"], &[("limit", BUILDS)]).await?)
            .map_err(|_| invalid_receipt())?;
    let reached = reached(state, &client, first.project_id, builds).await?;
    let mut conn = state.pool.acquire().await?;
    for change in waiting {
        let place = (change.repository_id.clone(), change.branch_ref.clone());
        let covers = |stage: &'static str| {
            reached
                .get(&(place.0.clone(), place.1.clone(), stage))
                .filter(|shipped| shipped.merged >= change.merged_at)
        };
        // A live change was published on the way, when the project publishes at all.
        for (stage, shipped) in [
            ("published", covers("published")),
            ("deployed", covers("deployed")),
        ] {
            let Some(shipped) = shipped else { continue };
            if stage == "published" && change.published {
                continue;
            }
            crate::thread_conversation::record_change_with(
                &mut conn,
                change.id,
                stage,
                None,
                json!({"environment": shipped.environment, "commit": shipped.commit, "buildId": shipped.build}),
            )
            .await?;
        }
    }
    Ok(())
}

/// What one stage has shipped on a repository branch: when Studio recorded the merge it was
/// built from, and the build's environment, commit and ID.
struct Shipped {
    merged: DateTime<Utc>,
    environment: String,
    commit: String,
    build: String,
}

/// The newest merge each stage has shipped, per repository and branch, from the newest succeeded
/// build of that stage.
async fn reached(
    state: &AppState,
    client: &Client,
    project: Uuid,
    builds: Vec<Build>,
) -> AppResult<BTreeMap<(String, String, &'static str), Shipped>> {
    // Builds of a recorded merge, newest merge first. A build of a commit Studio did not merge
    // (a direct push) proves nothing about the changes before it.
    let mut candidates = Vec::new();
    for build in builds {
        if build.state != "succeeded"
            || !super::digest(&build.id)
            || !matches!(build.configuration.mode, Mode::Publish | Mode::Deploy)
            || build.configuration.preparation.is_some()
            || build.source.tenant_id != client.tenant
            || build.source.project_id != client.project
        {
            continue;
        }
        let merged: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT merged_at FROM source_merged_revisions WHERE project_id=$1 AND repository_id=$2 AND branch_ref=$3 AND commit_sha=$4 AND tree_sha=$5 ORDER BY merged_at DESC LIMIT 1",
        )
        .bind(project)
        .bind(&build.source.repository_id)
        .bind(&build.source.branch_ref)
        .bind(&build.source.commit_sha)
        .bind(&build.source.tree_sha)
        .fetch_optional(&state.pool)
        .await?;
        if let Some(merged) = merged {
            candidates.push((merged, build));
        }
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut reached = BTreeMap::new();
    for (merged, build) in candidates.into_iter().take(DETAILS) {
        let place = (
            build.source.repository_id.clone(),
            build.source.branch_ref.clone(),
        );
        let detail: BuildDetail =
            serde_json::from_value(client.get_segments(&["builds", &build.id]).await?)
                .map_err(|_| invalid_receipt())?;
        if detail.build.id != build.id || detail.build.source.commit_sha != build.source.commit_sha
        {
            return Err(invalid_receipt());
        }
        let environment = build.configuration.environment.clone();
        if let Some(evidence) = detail.release() {
            reached
                .entry((place.0, place.1, evidence.stage))
                .or_insert(Shipped {
                    merged,
                    environment,
                    commit: evidence.commit_sha,
                    build: evidence.build_id,
                });
        }
    }
    Ok(reached)
}
