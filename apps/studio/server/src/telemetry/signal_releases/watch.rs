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
//!
//! It also tells a thread what a release check found (decision "Agents help each other's
//! threads", item 11): a `change` entry `checked`, with the verdict and the failing or holding
//! step, on every thread whose merged change is in a build a check reported on. The result is
//! one record per build and deployment target on the Releases build
//! (`releases-check-results`); the watcher reads it with the build details it already reads,
//! so it costs no call of its own. A second run on the same build is told as a rerun of that
//! check, never as a second result ([`next_checks`]). A build no check reported on tells
//! nothing, so a thread whose builds are not checked reads exactly as before.
use super::{Build, BuildDetail, CheckResult, Mode, invalid_receipt};
use crate::{
    AppState, error::AppResult, managed_releases::client::Client, repeated_warning::Repeats,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use uuid::Uuid;

pub const INTERVAL: Duration = Duration::from_secs(30);
/// How long after its merge a change is watched for its release.
const WATCH_FOR: &str = "24 hours";
/// How long after its merge a change that is already live is still watched for a release
/// check's result: a check runs after the build ships, so its verdict can come after "live".
const CHECKS_FOR: &str = "6 hours";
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
    deployed: bool,
}

/// The merged changes still watched, by project.
async fn waiting(state: &AppState) -> AppResult<Vec<Waiting>> {
    Ok(sqlx::query_as(&format!(
        "SELECT s.id,s.project_id,p.org_id,p.backend_tenant_id,p.backend_project_id,r.repository_id,r.branch_ref,r.merged_at,
           EXISTS(SELECT 1 FROM thread_activity a WHERE a.org_id=p.org_id AND a.kind='change' AND a.subject_id='submission:'||s.id::text AND a.data->>'state'='published') AS published,
           live.deployed
         FROM {} JOIN projects p ON p.id=s.project_id
         CROSS JOIN LATERAL (SELECT EXISTS(SELECT 1 FROM thread_activity a WHERE a.org_id=p.org_id AND a.kind='change' AND a.subject_id='submission:'||s.id::text AND a.data->>'state'='deployed') AS deployed) live
         WHERE s.state='merged' AND s.approved_by IS NOT NULL AND p.archived_at IS NULL
           AND r.merged_at>now()-interval '{WATCH_FOR}'
           AND (NOT live.deployed OR r.merged_at>now()-interval '{CHECKS_FOR}')
         ORDER BY s.project_id,r.merged_at",
        super::APPROVED_OUR_GIT
    ))
    .fetch_all(&state.pool)
    .await?)
}

async fn watch(state: &AppState) -> AppResult<()> {
    let waiting = waiting(state).await?;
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
    let (reached, checked) = reached(state, &client, first.project_id, builds).await?;
    let mut conn = state.pool.acquire().await?;
    tell_checks(&mut conn, first.org_id, waiting, &checked).await?;
    for change in waiting.iter().filter(|change| !change.deployed) {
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

/// A build a release check reported on: where and when Studio recorded the merge it was built
/// from, and the check's result per deployment target.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CheckedBuild {
    place: (String, String),
    merged: DateTime<Utc>,
    environment: String,
    commit: String,
    build: String,
    results: Vec<CheckResult>,
}

/// The last check a change's thread was told for one deployment target.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Told {
    build: String,
    runs: u64,
    status: String,
}

/// What one change's thread is told next, from the builds that contain it, oldest first:
/// each build and result to tell. `told` is the last check told per deployment target and is
/// moved on as results are chosen.
///
/// - A verdict is told once: the same build, run and status again tells nothing.
/// - A later run on the same build is told as that check run again: a rerun, which replaces
///   the result it reran on the change's line.
/// - Once a target passed for the change, later builds' results are about later changes.
/// - The same verdict on a later build is not news; a different one is (a fix arrived).
/// - `running` is never told.
fn next_checks<'a>(
    builds: &[&'a CheckedBuild],
    told: &mut HashMap<String, Told>,
) -> Vec<(&'a CheckedBuild, &'a CheckResult)> {
    let mut next = Vec::new();
    for build in builds {
        for result in &build.results {
            if !["passed", "failed", "held"].contains(&result.status.as_str()) {
                continue;
            }
            let news = match told.get(&result.deployment_target) {
                None => true,
                Some(last) if last.build == build.build => {
                    last.runs != result.runs || last.status != result.status
                }
                Some(last) => last.status != "passed" && last.status != result.status,
            };
            if news {
                told.insert(
                    result.deployment_target.clone(),
                    Told {
                        build: build.build.clone(),
                        runs: result.runs,
                        status: result.status.clone(),
                    },
                );
                next.push((*build, result));
            }
        }
    }
    next
}

/// Tells each waiting change's thread what the release checks found on the builds that
/// contain it: its repository and branch, built from a merge at or after its own.
async fn tell_checks(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    waiting: &[Waiting],
    checked: &[CheckedBuild],
) -> AppResult<()> {
    if checked.is_empty() {
        return Ok(());
    }
    // What each change's thread was told before, oldest first.
    let subjects: Vec<String> = waiting
        .iter()
        .map(|change| format!("submission:{}", change.id))
        .collect();
    let mut told: HashMap<String, HashMap<String, Told>> = HashMap::new();
    for (subject, data) in sqlx::query_as::<_, (String, Value)>(
        "SELECT a.subject_id,a.data FROM thread_activity a WHERE a.org_id=$1 AND a.kind='change' \
         AND a.subject_kind='change' AND a.subject_id=ANY($2) AND a.data->>'state'='checked' \
         ORDER BY a.created_at,a.id",
    )
    .bind(org)
    .bind(&subjects)
    .fetch_all(&mut *conn)
    .await?
    {
        if let (Some(target), Some(build), Some(status)) = (
            data["deploymentTarget"].as_str(),
            data["buildId"].as_str(),
            data["check"].as_str(),
        ) {
            told.entry(subject).or_default().insert(
                target.to_owned(),
                Told {
                    build: build.to_owned(),
                    runs: data["runs"].as_u64().unwrap_or(1),
                    status: status.to_owned(),
                },
            );
        }
    }
    for change in waiting {
        let mut builds: Vec<&CheckedBuild> = checked
            .iter()
            .filter(|build| {
                build.place.0 == change.repository_id
                    && build.place.1 == change.branch_ref
                    && build.merged >= change.merged_at
            })
            .collect();
        builds.sort_by_key(|build| build.merged);
        let told = told.entry(format!("submission:{}", change.id)).or_default();
        for (build, result) in next_checks(&builds, told) {
            // One entry per build, target, run and verdict: a pass that tells it again, or
            // another Studio, records nothing new.
            let key = hex::encode(Sha256::digest(format!(
                "{}\n{}\n{}\n{}",
                build.build, result.deployment_target, result.runs, result.status
            )));
            crate::thread_conversation::record_change_keyed(
                conn,
                change.id,
                "checked",
                None,
                json!({
                    "check": result.status,
                    "step": result.step,
                    "deploymentTarget": result.deployment_target,
                    "runs": result.runs,
                    "rerun": result.runs > 1,
                    "environment": build.environment,
                    "commit": build.commit,
                    "buildId": build.build,
                }),
                Some(&key[..32]),
            )
            .await?;
        }
    }
    Ok(())
}

/// The newest merge each stage has shipped, per repository and branch, from the newest succeeded
/// build of that stage; and the builds among those read that a release check reported on.
async fn reached(
    state: &AppState,
    client: &Client,
    project: Uuid,
    builds: Vec<Build>,
) -> AppResult<(
    BTreeMap<(String, String, &'static str), Shipped>,
    Vec<CheckedBuild>,
)> {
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
    let mut checked = Vec::new();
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
        if !detail.build.check_results.is_empty() {
            checked.push(CheckedBuild {
                place: place.clone(),
                merged,
                environment: environment.clone(),
                commit: build.source.commit_sha.clone(),
                build: build.id.clone(),
                results: detail.build.check_results.clone(),
            });
        }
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
    Ok((reached, checked))
}

/// For tests: tells the watched changes what checks found on `builds`, each a build of a
/// commit Studio merged with the `check_results` its Releases read would carry. It runs what a
/// pass runs after reading Releases, so a test needs no Releases to read.
#[cfg(test)]
pub(crate) async fn tell_for_test(
    state: &AppState,
    builds: &[(&str, &str, Value)],
) -> AppResult<()> {
    let mut checked = Vec::new();
    for (build, commit, results) in builds {
        let (repository, branch, merged): (String, String, DateTime<Utc>) = sqlx::query_as(
            "SELECT repository_id,branch_ref,merged_at FROM source_merged_revisions WHERE commit_sha=$1 ORDER BY merged_at DESC LIMIT 1",
        )
        .bind(commit)
        .fetch_one(&state.pool)
        .await?;
        checked.push(CheckedBuild {
            place: (repository, branch),
            merged,
            environment: "developer-preview".into(),
            commit: (*commit).to_owned(),
            build: (*build).to_owned(),
            results: serde_json::from_value(results.clone()).map_err(|_| invalid_receipt())?,
        });
    }
    let waiting = waiting(state).await?;
    let mut conn = state.pool.acquire().await?;
    for project in waiting.chunk_by(|a, b| a.project_id == b.project_id) {
        tell_checks(&mut conn, project[0].org_id, project, &checked).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: &str = "standalone-linux-x86_64";

    fn build(id: &str, minute: u32, results: &[(&str, &str, u64)]) -> CheckedBuild {
        CheckedBuild {
            place: ("repo".into(), "refs/heads/main".into()),
            merged: DateTime::parse_from_rfc3339(&format!("2026-12-07T09:{minute:02}:00Z"))
                .unwrap()
                .with_timezone(&Utc),
            environment: "developer-preview".into(),
            commit: "c".repeat(40),
            build: id.into(),
            results: results
                .iter()
                .map(|(target, status, runs)| CheckResult {
                    deployment_target: (*target).into(),
                    status: (*status).into(),
                    step: (*status != "passed").then(|| "native install: first start".into()),
                    runs: *runs,
                })
                .collect(),
        }
    }

    fn told_as(next: Vec<(&CheckedBuild, &CheckResult)>) -> Vec<(String, String, u64)> {
        next.into_iter()
            .map(|(build, result)| (build.build.clone(), result.status.clone(), result.runs))
            .collect()
    }

    #[test]
    fn a_verdict_is_told_once_and_a_second_run_on_the_build_is_told_as_a_rerun() {
        let mut told = HashMap::new();
        let failed = build("b1", 1, &[(TARGET, "failed", 1)]);
        assert_eq!(
            told_as(next_checks(&[&failed], &mut told)),
            [("b1".to_owned(), "failed".to_owned(), 1)]
        );
        // The next pass reads the same record: nothing new.
        assert_eq!(told_as(next_checks(&[&failed], &mut told)), []);
        // The check runs again on the same build and passes: one record, run 2.
        let rerun = build("b1", 1, &[(TARGET, "passed", 2)]);
        assert_eq!(
            told_as(next_checks(&[&rerun], &mut told)),
            [("b1".to_owned(), "passed".to_owned(), 2)]
        );
        assert_eq!(told_as(next_checks(&[&rerun], &mut told)), []);
        assert_eq!(told[TARGET].runs, 2);
    }

    #[test]
    fn a_running_check_is_not_told_and_each_target_is_told_by_itself() {
        let mut told = HashMap::new();
        let both = build(
            "b1",
            1,
            &[(TARGET, "running", 1), ("kubernetes-hosted", "held", 1)],
        );
        assert_eq!(
            told_as(next_checks(&[&both], &mut told)),
            [("b1".to_owned(), "held".to_owned(), 1)]
        );
        // The running check ends in the same run.
        let ended = build(
            "b1",
            1,
            &[(TARGET, "passed", 1), ("kubernetes-hosted", "held", 1)],
        );
        assert_eq!(
            told_as(next_checks(&[&ended], &mut told)),
            [("b1".to_owned(), "passed".to_owned(), 1)]
        );
    }

    #[test]
    fn later_builds_tell_a_fix_and_nothing_after_a_pass() {
        let mut told = HashMap::new();
        let first = build("b1", 1, &[(TARGET, "failed", 1)]);
        let same = build("b2", 2, &[(TARGET, "failed", 1)]);
        let fixed = build("b3", 3, &[(TARGET, "passed", 1)]);
        let later = build("b4", 4, &[(TARGET, "failed", 1)]);
        // The same failure on the next build is not news; the build that passes is.
        assert_eq!(
            told_as(next_checks(&[&first, &same, &fixed], &mut told)),
            [
                ("b1".to_owned(), "failed".to_owned(), 1),
                ("b3".to_owned(), "passed".to_owned(), 1)
            ]
        );
        // Once the change passed, a later build's failure is about later changes.
        assert_eq!(
            told_as(next_checks(&[&first, &same, &fixed, &later], &mut told)),
            []
        );
    }
}
