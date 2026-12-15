//! Tells a thread when Releases ships its merged change: a `change` entry `published` when a
//! succeeded publish build contains it, and `deployed` when a succeeded deploy build does
//! (accepted decision "A change's outcomes reach every follower"). Followers hear both through
//! `thread.activity`, the member who merged it included.
//!
//! Releases builds the newest commit and skips the merges in between, so a build contains a
//! change when its commit is a merge Studio recorded on the same repository and branch at or
//! after that change's own merge. The watcher resolves the project's scopes once and asks
//! Releases for each relevant scope's recent builds once per pass ([`INTERVAL`]), never once per change, and only while a change merged in the last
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
/// How long after it went live a change is still watched for a release check's result: a check
/// runs after the build ships, so its verdict comes after "live". Counted from when the change
/// went live, not from its merge, so a slow deploy still gets its check.
const CHECKS_FOR: &str = "6 hours";
/// The oldest merge a pass looks at, live or not: [`WATCH_FOR`] and [`CHECKS_FOR`] together,
/// with margin. It bounds the read: without it every pass would ask of every change ever
/// merged when it went live.
const MERGED_WITHIN: &str = "48 hours";
/// Recent builds read per Releases scope each pass.
const BUILDS: &str = "50";
/// Build details read per Releases scope each pass, newest candidate first.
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
    repository_id: String,
    branch_ref: String,
    merged_at: DateTime<Utc>,
    published: bool,
    deployed: bool,
}

/// The merged changes still watched, by project.
async fn waiting(state: &AppState) -> AppResult<Vec<Waiting>> {
    Ok(sqlx::query_as(&format!(
        "SELECT s.id,s.project_id,p.org_id,r.repository_id,r.branch_ref,r.merged_at,
           EXISTS(SELECT 1 FROM thread_activity a WHERE a.org_id=p.org_id AND a.kind='change' AND a.subject_id='submission:'||s.id::text AND a.data->>'state'='published') AS published,
           live.at IS NOT NULL AS deployed
         FROM {} JOIN projects p ON p.id=s.project_id
         CROSS JOIN LATERAL (SELECT max(a.created_at) AS at FROM thread_activity a WHERE a.org_id=p.org_id AND a.kind='change' AND a.subject_id='submission:'||s.id::text AND a.data->>'state'='deployed') live
         WHERE s.state='merged' AND s.approved_by IS NOT NULL AND p.archived_at IS NULL
           AND r.merged_at>now()-interval '{MERGED_WITHIN}'
           AND ((live.at IS NULL AND r.merged_at>now()-interval '{WATCH_FOR}')
             OR live.at>now()-interval '{CHECKS_FOR}')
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
    let (scopes, _) =
        crate::managed_releases::project_scopes(state, first.org_id, first.project_id).await?;
    let mut shipped = BTreeMap::new();
    let mut checked = Vec::new();
    for scope in scopes {
        if scope.repository_id.as_ref().is_some_and(|repository| {
            !waiting
                .iter()
                .any(|change| &change.repository_id == repository)
        }) {
            continue;
        }
        let Some(client) = Client::configured(
            first.org_id,
            &scope.backend_tenant_id,
            &scope.backend_project_id,
        )?
        else {
            continue;
        };
        let builds: Vec<Build> =
            serde_json::from_value(client.get_query(&["builds"], &[("limit", BUILDS)]).await?)
                .map_err(|_| invalid_receipt())?;
        let builds = builds
            .into_iter()
            .filter(|build| {
                scope
                    .repository_id
                    .as_deref()
                    .is_none_or(|repository| build.source.repository_id == repository)
            })
            .collect();
        let (reached, results) = reached(state, &client, first.project_id, builds).await?;
        shipped.extend(reached);
        checked.extend(results);
    }
    let mut conn = state.pool.acquire().await?;
    let _ = tell_checks(&mut conn, first.org_id, waiting, &checked).await?;
    for change in waiting.iter().filter(|change| !change.deployed) {
        let place = (change.repository_id.clone(), change.branch_ref.clone());
        let covers = |stage: &'static str| {
            shipped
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
    /// When Releases finished the build, else queued it, in Unix seconds: it orders two builds
    /// of one merge, such as a rebuild. A build id is a hash and says nothing of order.
    built: i64,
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
    /// Where that build stands among builds ([`CheckedBuild::order`]); unknown for an entry
    /// recorded before entries kept it.
    order: Option<(DateTime<Utc>, i64)>,
}

impl CheckedBuild {
    /// Older builds first: by the merge each was built from, then by when Releases built it.
    fn order(&self) -> (DateTime<Utc>, i64) {
        (self.merged, self.built)
    }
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
/// - A build older than the last one told for a target is past: its verdict, and a later rerun
///   on it, tell nothing. So a pass that finds nothing new chooses nothing, whatever verdicts
///   the builds hold.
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
                // Past: older than the last build told. The id only breaks an exact tie.
                Some(last)
                    if last.order.is_some_and(|order| {
                        (build.order(), &build.build) < (order, &last.build)
                    }) =>
                {
                    false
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
                        order: Some(build.order()),
                    },
                );
                next.push((*build, result));
            }
        }
    }
    next
}

/// Tells each waiting change's thread what the release checks found on the builds that
/// contain it: its repository and branch, built from a merge at or after its own. Returns how
/// many entries it recorded: none on a pass that finds nothing new.
async fn tell_checks(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    waiting: &[Waiting],
    checked: &[CheckedBuild],
) -> AppResult<usize> {
    if checked.is_empty() {
        return Ok(0);
    }
    let mut recorded = 0;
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
                    order: data["builtFrom"]
                        .as_str()
                        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                        .map(|at| {
                            (
                                at.with_timezone(&Utc),
                                data["builtAt"].as_i64().unwrap_or(0),
                            )
                        }),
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
        // Oldest first: by merge, then by when Releases built it. The id only keeps two builds
        // of one merge and one second in a fixed order.
        builds.sort_by(|a, b| (a.order(), &a.build).cmp(&(b.order(), &b.build)));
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
                    // Where the build stands among builds: the merge it was built from, and
                    // when Releases built it.
                    "builtFrom": build.merged.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                    "builtAt": build.built,
                }),
                Some(&key[..32]),
            )
            .await?;
            recorded += 1;
        }
    }
    Ok(recorded)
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
                built: detail
                    .build
                    .finished_at
                    .or(detail.build.queued_at)
                    .unwrap_or_default(),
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
) -> AppResult<usize> {
    let mut checked = Vec::new();
    // Releases built them in the order given, one second apart.
    for (built, (build, commit, results)) in builds.iter().enumerate() {
        let (repository, branch, merged): (String, String, DateTime<Utc>) = sqlx::query_as(
            "SELECT repository_id,branch_ref,merged_at FROM source_merged_revisions WHERE commit_sha=$1 ORDER BY merged_at DESC LIMIT 1",
        )
        .bind(commit)
        .fetch_one(&state.pool)
        .await?;
        checked.push(CheckedBuild {
            place: (repository, branch),
            merged,
            built: 1_796_600_000 + built as i64,
            environment: "developer-preview".into(),
            commit: (*commit).to_owned(),
            build: (*build).to_owned(),
            results: serde_json::from_value(results.clone()).map_err(|_| invalid_receipt())?,
        });
    }
    let waiting = waiting(state).await?;
    let mut conn = state.pool.acquire().await?;
    let mut recorded = 0;
    for project in waiting.chunk_by(|a, b| a.project_id == b.project_id) {
        recorded += tell_checks(&mut conn, project[0].org_id, project, &checked).await?;
    }
    Ok(recorded)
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
            built: 0,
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

    /// Edwin's case: two builds hold different verdicts that are not a pass. Each is told once;
    /// the next pass, with what was told read back, chooses nothing, and a later rerun on the
    /// older build tells nothing.
    #[test]
    fn a_pass_that_finds_nothing_new_chooses_nothing_whatever_the_builds_hold() {
        let mut told = HashMap::new();
        let failed = build("b1", 1, &[(TARGET, "failed", 1)]);
        let held = build("b2", 2, &[(TARGET, "held", 1)]);
        assert_eq!(
            told_as(next_checks(&[&failed, &held], &mut told)),
            [
                ("b1".to_owned(), "failed".to_owned(), 1),
                ("b2".to_owned(), "held".to_owned(), 1)
            ]
        );
        // The next 30-second pass reads what was told (the newer build) and the same builds.
        for _ in 0..3 {
            assert_eq!(told_as(next_checks(&[&failed, &held], &mut told)), []);
        }
        assert_eq!(told[TARGET].build, "b2");
        // The older build is checked again later: it is past, so nothing is told.
        let old_rerun = build("b1", 1, &[(TARGET, "passed", 2)]);
        assert_eq!(told_as(next_checks(&[&old_rerun, &held], &mut told)), []);
        // A rerun on the newest build is still told.
        let rerun = build("b2", 2, &[(TARGET, "passed", 2)]);
        assert_eq!(
            told_as(next_checks(&[&old_rerun, &rerun], &mut told)),
            [("b2".to_owned(), "passed".to_owned(), 2)]
        );
    }

    /// Edwin's case: a rebuild of the same merge has a smaller id than the build it replaces.
    /// A build id is a hash, so only when Releases built each one says which is newer.
    #[test]
    fn a_rebuild_of_the_same_merge_is_newer_whatever_its_id() {
        let mut told = HashMap::new();
        let first = CheckedBuild {
            built: 100,
            ..build("f-first", 1, &[(TARGET, "failed", 1)])
        };
        let rebuild = CheckedBuild {
            built: 200,
            ..build("a-rebuild", 1, &[(TARGET, "passed", 1)])
        };
        assert!(rebuild.build < first.build, "the rebuild's id sorts first");
        assert!(
            first.order() < rebuild.order(),
            "and it is still the newer build"
        );
        assert_eq!(
            told_as(next_checks(&[&first, &rebuild], &mut told)),
            [
                ("f-first".to_owned(), "failed".to_owned(), 1),
                ("a-rebuild".to_owned(), "passed".to_owned(), 1)
            ]
        );
        assert_eq!(told[TARGET].build, "a-rebuild");
        // The next pass chooses nothing, and the replaced build is past.
        assert_eq!(told_as(next_checks(&[&first, &rebuild], &mut told)), []);
        let late = CheckedBuild {
            built: 100,
            ..build("f-first", 1, &[(TARGET, "held", 2)])
        };
        assert_eq!(told_as(next_checks(&[&late, &rebuild], &mut told)), []);
        // Told first of the rebuild alone, the older build's verdict is not told after it.
        let mut told = HashMap::new();
        next_checks(&[&rebuild], &mut told);
        assert_eq!(told_as(next_checks(&[&first, &rebuild], &mut told)), []);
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

/// For tests: how many changes a pass watches, and how long reading them took.
#[cfg(test)]
pub(crate) async fn waiting_for_test(state: &AppState) -> AppResult<(usize, std::time::Duration)> {
    let started = std::time::Instant::now();
    let watched = waiting(state).await?.len();
    Ok((watched, started.elapsed()))
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod scope_tests;
