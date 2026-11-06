//! Studio's snapshot triggers: a linked repository's default branch moved, and
//! the daily rebuild. The thread-image trigger runs at each owner claim.
use super::{BuildTrigger, request};
use crate::{AppState, error::AppResult};
use std::collections::HashMap;
use uuid::Uuid;

/// The default branch of the project's repository `repository` is at `commit`.
/// Each record whose last build (or current snapshot) used another commit of
/// that repository gets a `source` build; the builder skips the image build when
/// no stage's inputs changed. A project without a record gets one on every
/// runtime the owner reports (docker, which every installation has, before its
/// first report) when `has_recipe`.
pub async fn source_changed(
    pool: &sqlx::PgPool,
    project: Uuid,
    repository: &str,
    commit: &str,
    has_recipe: bool,
) -> AppResult<usize> {
    let stale: Vec<String> = sqlx::query_scalar(
        "SELECT runtime FROM project_snapshots WHERE project_id=$1 AND build_status IN ('ready','failed')
          AND CASE WHEN COALESCE(build_sources,current_sources) IS NULL
                THEN COALESCE(build_source_commit,current_source_commit,'') <> $3
                ELSE NOT COALESCE(build_sources,current_sources) @> jsonb_build_array(jsonb_build_object('repositoryId',$2::text,'commit',$3::text))
              END",
    )
    .bind(project)
    .bind(repository)
    .bind(commit)
    .fetch_all(pool)
    .await?;
    let mut queued = 0;
    for runtime in stale {
        queued += usize::from(request(pool, project, &runtime, BuildTrigger::Source).await?);
    }
    if has_recipe {
        let inserted = sqlx::query(
            "INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger)
             SELECT p.id,r.runtime,'requested','source' FROM projects p, unnest($2::text[]) r(runtime) WHERE p.id=$1
               AND NOT EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1)
             ON CONFLICT DO NOTHING",
        )
        .bind(project)
        .bind(super::runtimes::for_new_records())
        .execute(pool)
        .await?;
        queued += inserted.rows_affected() as usize;
    }
    Ok(queued)
}

/// Daily: every record whose last build finished a day ago is built again;
/// unchanged inputs make that a fingerprint check, not an image build.
pub async fn request_daily(pool: &sqlx::PgPool) -> AppResult<u64> {
    let result = sqlx::query(
        "UPDATE project_snapshots SET build_status='requested',build_trigger='source',build_requested_by=NULL,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_sources=NULL,build_image=NULL,build_base_image=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
         WHERE build_status IN ('ready','failed') AND COALESCE(build_finished_at,updated_at) < now() - interval '1 day'",
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// The polling interval of [`run`]: `STUDIO_SNAPSHOT_POLL_SECONDS`, default 5 minutes.
fn poll_interval() -> std::time::Duration {
    let seconds = studio_core::env::var("STUDIO_SNAPSHOT_POLL_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|seconds| *seconds >= 5)
        .unwrap_or(300);
    std::time::Duration::from_secs(seconds)
}

/// Each tick queues the daily rebuilds and reads the default-branch tip of
/// every repository each project links: a new tip queues a `source` build of
/// the project's records, and a GitHub project without a record gets one when
/// a new tip has a recipe. Only tips that changed since the last tick are
/// checked for a recipe.
pub async fn run(state: AppState) {
    let mut seen = HashMap::<(Uuid, String), String>::new();
    let mut ticks = tokio::time::interval(poll_interval());
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = request_daily(&state.pool).await {
            tracing::warn!(%error, "snapshot daily rebuilds were not queued");
        }
        let projects: Vec<Uuid> = match sqlx::query_scalar(
            "SELECT DISTINCT project_id FROM project_repositories
             UNION SELECT DISTINCT project_id FROM our_git_repositories WHERE selected",
        )
        .fetch_all(&state.pool)
        .await
        {
            Ok(projects) => projects,
            Err(error) => {
                tracing::warn!(%error, "snapshot source poll unavailable");
                continue;
            }
        };
        for project in projects {
            if let Err(error) = poll_project(&state.pool, project, &mut seen).await {
                tracing::debug!(%error, %project, "snapshot source tip unavailable");
            }
        }
    }
}

async fn poll_project(
    pool: &sqlx::PgPool,
    project: Uuid,
    seen: &mut HashMap<(Uuid, String), String>,
) -> AppResult<()> {
    let sources = crate::source::project_sources(pool, project).await?;
    for source in sources.iter().take(super::MAX_SOURCES) {
        let key = (project, source.binding.repository_id.clone());
        let tip = match source.tip().await {
            Ok(tip) => tip,
            Err(error) => {
                tracing::warn!(%error, %project, repository = %key.1, "snapshot source tip unavailable");
                continue;
            }
        };
        if seen.get(&key) == Some(&tip) {
            continue;
        }
        let recorded: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1)",
        )
        .bind(project)
        .fetch_one(pool)
        .await?;
        // A failed recipe check leaves the tip unseen, so the next poll checks
        // it again. It does not stop the poll for this project's other sources.
        let has_recipe = if recorded {
            false
        } else {
            match source.has_recipe(&tip).await {
                Ok(found) => found,
                Err(error) => {
                    tracing::warn!(%error, %project, repository = %key.1, commit = %tip, "snapshot recipe check failed; retrying at the next poll");
                    continue;
                }
            }
        };
        let queued = source_changed(pool, project, &key.1, &tip, has_recipe).await?;
        if queued > 0 {
            tracing::info!(%project, repository = %key.1, commit = %tip, queued, "snapshot source changed");
        }
        seen.insert(key, tip);
    }
    Ok(())
}
