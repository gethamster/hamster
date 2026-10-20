//! Each occurrence freezes public source identities once; retries reuse the owning snapshot.
use super::*;
use crate::AppState;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) struct FrozenSources {
    pub upstreams: BTreeMap<String, String>,
    pub collected_until: i64,
}

pub(super) fn stored(value: Value) -> AppResult<FrozenSources> {
    let collected_until = value["upstreamMaintenanceCollectedUntil"]
        .as_i64()
        .filter(|cutoff| *cutoff > 0 && *cutoff <= chrono::Utc::now().timestamp())
        .ok_or(AppError::Forbidden)?;
    Ok(FrozenSources {
        upstreams: pinned(value["upstreamMaintenanceSources"].clone())?,
        collected_until,
    })
}

pub(super) fn pinned(value: Value) -> AppResult<BTreeMap<String, String>> {
    let refs: BTreeMap<String, String> =
        serde_json::from_value(value).map_err(|_| AppError::Forbidden)?;
    if refs.len() != 3
        || !["vercel/ai", "vercel/chat", "vercel/eve"]
            .iter()
            .all(|repo| {
                refs.get(*repo).is_some_and(|sha| {
                    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
                })
            })
    {
        return Err(AppError::Forbidden);
    }
    Ok(refs)
}

pub(super) async fn freeze(
    state: &AppState,
    invocation: Uuid,
    repositories: &[String],
) -> AppResult<FrozenSources> {
    let prior: Value =
        sqlx::query_scalar("SELECT work_ref FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&state.pool)
            .await?;
    if prior.get("upstreamMaintenanceSources").is_some() {
        return stored(prior);
    }
    let collected_until = chrono::Utc::now().timestamp();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .user_agent("System-Adam-upstream-maintenance")
        .build()
        .map_err(|e| AppError::Internal(e.into()))?;
    let mut refs = BTreeMap::new();
    for repo in repositories {
        // The policy validator restricts repositories to these three public GitHub projects.
        if !["vercel/ai", "vercel/chat", "vercel/eve"].contains(&repo.as_str()) {
            return Err(AppError::Forbidden);
        }
        let mut response = client
            .get(format!(
                "https://api.github.com/repos/{repo}/git/ref/heads/main"
            ))
            .send()
            .await
            .map_err(|_| AppError::Unavailable("Upstream source discovery is unavailable.".into()))?
            .error_for_status()
            .map_err(|_| {
                AppError::Unavailable("Upstream source discovery is unavailable.".into())
            })?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| {
            AppError::Unavailable("Upstream source discovery was interrupted.".into())
        })? {
            if bytes.len() + chunk.len() > 65536 {
                return Err(AppError::Unavailable(
                    "Upstream source response exceeds its bound.".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&bytes)
            .map_err(|_| AppError::Unavailable("Upstream source identity is invalid.".into()))?;
        if body["object"]["type"] != "commit" {
            return Err(AppError::Forbidden);
        }
        refs.insert(
            repo.clone(),
            body["object"]["sha"]
                .as_str()
                .ok_or(AppError::Forbidden)?
                .to_owned(),
        );
    }
    let current = pinned(json!(refs))?;
    let snapshot: Value=sqlx::query_scalar("UPDATE intelligence_invocations SET work_ref=CASE WHEN work_ref ? 'upstreamMaintenanceSources' THEN work_ref ELSE work_ref || jsonb_build_object('upstreamMaintenanceSources',$2::jsonb,'upstreamMaintenanceCollectedUntil',$3::bigint) END WHERE id=$1 RETURNING work_ref")
        .bind(invocation).bind(json!(current)).bind(collected_until).fetch_one(&state.pool).await?;
    stored(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_occurrence_retains_exact_commits_and_rejects_mutable_or_extra_refs() {
        let valid = json!({"vercel/ai":"a".repeat(40),"vercel/chat":"b".repeat(40),"vercel/eve":"c".repeat(40)});
        assert_eq!(pinned(valid.clone()).unwrap()["vercel/ai"], "a".repeat(40));
        let mut moving = valid.clone();
        moving["vercel/ai"] = json!("main");
        assert!(pinned(moving).is_err());
        let mut extra = valid;
        extra["other/repo"] = json!("d".repeat(40));
        assert!(pinned(extra).is_err());
    }

    #[test]
    fn a_snapshot_requires_its_original_cutoff() {
        let refs = json!({"vercel/ai":"a".repeat(40),"vercel/chat":"b".repeat(40),"vercel/eve":"c".repeat(40)});
        assert!(stored(json!({"upstreamMaintenanceSources":refs})).is_err());
        let frozen =
            json!({"upstreamMaintenanceSources":refs,"upstreamMaintenanceCollectedUntil":42});
        assert_eq!(stored(frozen).unwrap().collected_until, 42);
    }
}
