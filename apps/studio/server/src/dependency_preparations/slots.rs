//! Keeps the preparation slots in Releases to the ones Studio still reads.
//!
//! Releases keeps one build for each slot (repository, workspace, ecosystem,
//! platform) until Studio posts the slot again or retires it. A slot Studio stopped
//! reading, or one whose build names a thread image this installation no longer
//! has, would otherwise stay in the dependency builder's queue for good.
use crate::{
    AppState,
    error::AppResult,
    managed_releases::client::{Client, NotTaken},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

const FIRST_RETRY: Duration = Duration::from_secs(60);
const LONGEST_RETRY: Duration = Duration::from_secs(60 * 60);
/// How often a running Studio says that its runtimes are still the current ones.
const SEEN_EVERY: Duration = Duration::from_secs(20);
/// A Studio that said nothing for this long has stopped; the one left takes over.
const GONE_AFTER_SECONDS: f64 = 300.0;
/// Releases lists at most this many slots of a project.
const LISTED_SLOTS: usize = 1000;

/// A request Releases did not take.
struct Deferred {
    tip: String,
    due: Instant,
    wait: Duration,
    /// The member's retry is still owed to Releases.
    retry: bool,
}

/// What one Studio process already asked Releases for.
#[derive(Default)]
pub(super) struct Passes {
    /// The source tip requested for each project, repository binding and runtime.
    requested: HashMap<String, String>,
    deferred: HashMap<String, Deferred>,
    /// Whether this Studio was the current one in its last pass.
    acting: bool,
}

impl Passes {
    /// Whether this tip needs no request now: it was made, or its next try is not due.
    pub(super) fn settled(&self, key: &str, commit: &str) -> bool {
        self.requested.get(key).is_some_and(|seen| seen == commit)
            || self
                .deferred
                .get(key)
                .is_some_and(|deferred| deferred.tip == commit && Instant::now() < deferred.due)
    }

    pub(super) fn requested(&mut self, key: String, commit: &str) {
        self.deferred.remove(&key);
        self.requested.insert(key, commit.to_owned());
    }

    /// Releases did not take a request for this tip. Ask again later, waiting twice
    /// as long each time, so a Releases that stays away costs few repository reads.
    pub(super) fn deferred(&mut self, key: String, commit: &str, retry: bool) {
        let wait = match self.deferred.get(&key) {
            Some(last) if last.tip == commit => (last.wait * 2).min(LONGEST_RETRY),
            _ => FIRST_RETRY,
        };
        self.requested.remove(&key);
        let deferred = Deferred {
            tip: commit.to_owned(),
            due: Instant::now() + wait,
            wait,
            retry,
        };
        self.deferred.insert(key, deferred);
    }

    /// Whether the request that was not taken for this tip carried a member's retry.
    pub(super) fn retry_owed(&self, key: &str, commit: &str) -> bool {
        self.deferred
            .get(key)
            .is_some_and(|deferred| deferred.tip == commit && deferred.retry)
    }

    /// Request again everything whose key starts with `prefix`.
    pub(super) fn forget(&mut self, prefix: &str) {
        self.requested.retain(|key, _| !key.starts_with(prefix));
        self.deferred.retain(|key, _| !key.starts_with(prefix));
    }

    /// Records this pass's standing. A Studio that takes over requests every slot
    /// again: what it asked for before another Studio replaced the requests is gone.
    pub(super) fn standing(&mut self, current: bool) {
        if current && !self.acting {
            self.forget("");
        }
        self.acting = current;
    }
}

/// The status of a slot whose request Releases did not take. Releases answers the
/// same for a request it will never take and for a source it cannot read now, so
/// every such request is made again.
pub(super) fn unrequested(error: NotTaken) -> Value {
    let status = error
        .status
        .map(|status| format!(" ({status})"))
        .unwrap_or_default();
    json!({"request":"unavailable","result":{"outcome":{"status":"failed",
        "reason":format!("Studio could not request this preparation and tries again. If this stays, check source access and builder availability.{status}")}}})
}

/// Records that this Studio runs with these runtimes, and returns whether they are
/// the installation's current ones. The Studio that started last sets them and keeps
/// saying so while it runs. An older Studio that names other runtimes leaves every
/// slot alone, until the newer one has stopped (a release that was taken back).
pub(super) async fn current_studio(
    state: &AppState,
    started: DateTime<Utc>,
    runtimes: &[Value],
) -> AppResult<bool> {
    sqlx::query(
        "INSERT INTO dependency_preparation_runtimes AS current(singleton,runtimes,studio_started_at,seen_at) VALUES(true,$1,$2,now())
         ON CONFLICT(singleton) DO UPDATE SET runtimes=EXCLUDED.runtimes,seen_at=now(),
           studio_started_at=CASE WHEN current.runtimes=EXCLUDED.runtimes THEN greatest(current.studio_started_at,EXCLUDED.studio_started_at) ELSE EXCLUDED.studio_started_at END
         WHERE current.runtimes=EXCLUDED.runtimes OR current.studio_started_at<EXCLUDED.studio_started_at
            OR current.seen_at<now()-make_interval(secs => $3)",
    )
    .bind(Value::Array(runtimes.to_vec()))
    .bind(started)
    .bind(GONE_AFTER_SECONDS)
    .execute(&state.pool)
    .await?;
    current(state, runtimes).await
}

/// Whether these runtimes are the installation's current ones, read where it is
/// decided: a Studio asks again just before it changes a slot.
pub(super) async fn current(state: &AppState, runtimes: &[Value]) -> AppResult<bool> {
    let current: Option<bool> =
        sqlx::query_scalar("SELECT runtimes=$1 FROM dependency_preparation_runtimes")
            .bind(Value::Array(runtimes.to_vec()))
            .fetch_optional(&state.pool)
            .await?;
    Ok(current.unwrap_or(false))
}

/// Keeps this Studio's standing recorded beside the passes: a pass can take longer
/// than `GONE_AFTER_SECONDS`, and a Studio that is slow is not one that stopped.
pub(super) async fn keep_standing(state: AppState) {
    // The database clock orders the Studios of one installation, not each host's own.
    let mut started = None;
    let mut interval = tokio::time::interval(SEEN_EVERY);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seen = async move || {
        interval.tick().await;
        let recorded: AppResult<bool> = async {
            let started = match started {
                Some(started) => started,
                None => *started.insert(
                    sqlx::query_scalar("SELECT now()")
                        .fetch_one(&state.pool)
                        .await?,
                ),
            };
            current_studio(&state, started, &super::runtimes()?).await
        }
        .await;
        if let Err(error) = recorded {
            tracing::warn!(%error, "dependency preparation standing could not be recorded");
        }
    };
    // The first pass reads a standing that is already recorded.
    seen().await;
    studio_core::db_pool::spawn("dependency preparation standing", async move {
        loop {
            seen().await;
        }
    });
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SlotAction {
    Keep,
    /// Studio reads no result from this slot.
    Retire,
    /// Studio waits for this build, and this installation can no longer run it.
    RetireUnrunnable,
}

/// A build runs on the thread image and preparation implementation its request
/// names. The dependency builder has only the ones of the release that is active.
fn runs_here(runtimes: &[Value], build: &Value) -> bool {
    let requested = &build["configuration"]["preparation"]["runtime"];
    runtimes
        .iter()
        .filter(|runtime| runtime["platform"] == build["configuration"]["platform"])
        .any(|runtime| {
            runtime
                .as_object()
                .is_some_and(|fields| fields.iter().all(|(name, value)| &requested[name] == value))
        })
}

/// Decides one slot Releases holds, after this pass posted every slot it could.
/// `recorded` is the build Studio's record of the slot names: empty when the last
/// request for it was not taken, `None` when Studio has no record of the slot.
pub(super) fn slot_action(
    upstream: &Value,
    recorded: Option<&str>,
    runtimes: &[Value],
) -> SlotAction {
    let unrunnable = upstream["result"].is_null() && !runs_here(runtimes, &upstream["build"]);
    match recorded {
        None => SlotAction::Retire,
        Some(build) if upstream["build"]["id"] == build => {
            if unrunnable {
                SlotAction::RetireUnrunnable
            } else {
                SlotAction::Keep
            }
        }
        // The request that would replace this build was not taken. When it is taken
        // later, it gets a build this installation can run back, and replaces one it
        // cannot run. Until then that one would wait in the queue for nothing.
        Some("") if unrunnable => SlotAction::Retire,
        Some(_) => SlotAction::Keep,
    }
}

type Slot = (String, String, String, String);

fn slot(build: &Value) -> Option<Slot> {
    let configuration = &build["configuration"];
    Some((
        configuration["repository_id"].as_str()?.to_owned(),
        configuration["preparation"]["workspace"]
            .as_str()?
            .to_owned(),
        configuration["preparation"]["ecosystem"]
            .as_str()?
            .to_owned(),
        configuration["platform"].as_str()?.to_owned(),
    ))
}

/// Whether another active project uses the same scope in Releases. The two cannot
/// tell their slots apart, so neither retires what it has no record of.
pub(super) async fn shared_scope(state: &AppState, client: &Client) -> AppResult<bool> {
    let projects: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE archived_at IS NULL AND coalesce(backend_tenant_id,org_id::text)=$1 AND coalesce(backend_project_id,id::text)=$2")
        .bind(&client.tenant).bind(&client.project).fetch_one(&state.pool).await?;
    Ok(projects > 1)
}

/// Retires the slots in `upstream` (the project's current preparations in Releases)
/// that Studio no longer reads or that can never run.
pub(super) async fn retire_unwanted(
    state: &AppState,
    project: Uuid,
    client: &Client,
    runtimes: &[Value],
    upstream: &Value,
) -> AppResult<()> {
    if shared_scope(state, client).await? {
        return Ok(());
    }
    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as("SELECT repository_id,workspace,ecosystem,platform,build_id FROM project_dependency_preparations WHERE project_id=$1")
        .bind(project).fetch_all(&state.pool).await?;
    let recorded: HashMap<Slot, String> = rows
        .into_iter()
        .map(|(repository, workspace, ecosystem, platform, build)| {
            ((repository, workspace, ecosystem, platform), build)
        })
        .collect();
    for status in upstream.as_array().into_iter().flatten() {
        let build = &status["build"];
        let Some(identity) = slot(build) else {
            continue;
        };
        let action = slot_action(
            status,
            recorded.get(&identity).map(String::as_str),
            runtimes,
        );
        if action == SlotAction::Keep {
            continue;
        }
        let (repository, workspace, ecosystem, platform) = &identity;
        if action == SlotAction::RetireUnrunnable {
            // Recorded first: if the retirement below fails, the next pass still
            // knows that this slot must be requested again.
            sqlx::query("UPDATE project_dependency_preparations SET build_id='',status=$7,updated_at=now() WHERE project_id=$1 AND repository_id=$2 AND workspace=$3 AND ecosystem=$4 AND platform=$5 AND build_id=$6")
                .bind(project).bind(repository).bind(workspace).bind(ecosystem).bind(platform)
                .bind(build["id"].as_str().unwrap_or_default())
                .bind(json!({"request":"stale","result":{"outcome":{"status":"failed",
                    "reason":"This preparation was for an earlier thread image. Studio requests it again when it can read the repository."}}}))
                .execute(&state.pool).await?;
        }
        client
            .retire_preparation(repository, Some((workspace, ecosystem, platform)))
            .await?;
        tracing::info!(%project, %repository, %workspace, %ecosystem, build = build["id"].as_str().unwrap_or_default(), ?action, "dependency preparation slot retired");
    }
    Ok(())
}

/// The repositories with a slot Studio must request again, whatever this process
/// remembers: Studio's record waits for a build no slot in Releases names any more
/// (another Studio retired it), or the build was for an earlier thread image.
pub(super) async fn unsettled(
    state: &AppState,
    project: Uuid,
    upstream: &Value,
) -> AppResult<Vec<String>> {
    let listed: Vec<&str> = upstream
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|status| status["build"]["id"].as_str())
        .collect();
    // A full page may leave slots out; a missing one then proves nothing.
    let complete = listed.len() < LISTED_SLOTS;
    Ok(sqlx::query_scalar("SELECT DISTINCT repository_id FROM project_dependency_preparations WHERE project_id=$1 AND (coalesce(status->>'request','')='stale' OR ($3 AND build_id<>'' AND build_id<>ALL($2)))")
        .bind(project).bind(&listed).bind(complete).fetch_all(&state.pool).await?)
}

/// Retires every slot of a scope that no project of this Studio prepares any more:
/// the project is archived or deleted. Needs the installation's preparation service
/// token, which can list scopes; without it there is nothing to do here.
pub(super) async fn retire_orphans(state: &AppState) -> AppResult<()> {
    let Some(scopes) = Client::preparation_scopes().await? else {
        return Ok(());
    };
    // Read after the listing: a project that posted a slot is in the database by now.
    let prepared: HashSet<(String, String)> = sqlx::query_as("SELECT coalesce(backend_tenant_id,org_id::text),coalesce(backend_project_id,id::text) FROM projects WHERE archived_at IS NULL")
        .fetch_all(&state.pool).await?.into_iter().collect();
    // Only a tenant this Studio knows: another Studio's scopes are not ours to retire.
    let tenants: HashSet<String> = sqlx::query_scalar("SELECT id::text FROM organizations UNION SELECT backend_tenant_id FROM projects WHERE backend_tenant_id IS NOT NULL")
        .fetch_all(&state.pool).await?.into_iter().collect();
    for (tenant, project) in scopes {
        if !tenants.contains(&tenant) || prepared.contains(&(tenant.clone(), project.clone())) {
            continue;
        }
        let Some(client) = Client::preparation_service(&tenant, &project)? else {
            return Ok(());
        };
        client.retire_preparations().await?;
        tracing::info!(%tenant, %project, "dependency preparation slots of a project that is gone retired");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(base: &str) -> Value {
        json!({"platform":"linux/amd64","base_image":format!("registry.example/thread@sha256:{}", base.repeat(64)),
            "implementation":"c".repeat(64),"base_archive_sha256":base.repeat(64),"toolchains":{}})
    }

    fn upstream(build: &str, base: &str, finished: bool) -> Value {
        let mut requested = runtime(base);
        requested["repository_name"] = json!("component");
        json!({"build":{"id":build,"state":if finished {"succeeded"} else {"running"},
                "configuration":{"repository_id":"43","platform":"linux/amd64",
                    "preparation":{"workspace":".","ecosystem":"rust","runtime":requested}}},
            "result":if finished {json!({"outcome":{"status":"succeeded"}})} else {Value::Null}})
    }

    #[test]
    fn a_slot_is_kept_only_while_studio_reads_a_build_that_can_run() {
        let current = [runtime("b")];
        let action =
            |upstream: Value, recorded: Option<&str>| slot_action(&upstream, recorded, &current);
        // The build Studio waits for, on the current thread image.
        assert_eq!(
            action(upstream("one", "b", false), Some("one")),
            SlotAction::Keep
        );
        // The same build after a release with another thread image: it can never run.
        assert_eq!(
            action(upstream("one", "a", false), Some("one")),
            SlotAction::RetireUnrunnable
        );
        // A finished build is not in the queue; its result stays until it is replaced.
        assert_eq!(
            action(upstream("one", "a", true), Some("one")),
            SlotAction::Keep
        );
        // Releases did not take the request that would replace the build (the Foundry
        // case): one that cannot run leaves the queue, one that can is what the same
        // request gets back later.
        assert_eq!(
            action(upstream("one", "a", false), Some("")),
            SlotAction::Retire
        );
        assert_eq!(
            action(upstream("one", "b", false), Some("")),
            SlotAction::Keep
        );
        assert_eq!(
            action(upstream("one", "b", true), Some("")),
            SlotAction::Keep
        );
        // Studio's record names another build: not proved unwanted.
        assert_eq!(
            action(upstream("one", "a", false), Some("two")),
            SlotAction::Keep
        );
        // A slot Studio has no record of.
        assert_eq!(action(upstream("one", "b", true), None), SlotAction::Retire);
        // No runtime for the platform any more.
        assert_eq!(
            slot_action(&upstream("one", "b", false), Some("one"), &[]),
            SlotAction::RetireUnrunnable
        );
    }

    #[test]
    fn a_request_releases_could_not_take_is_made_again_later() {
        let key = "project/43/key";
        let mut passes = Passes::default();
        assert!(!passes.settled(key, "tip"));
        passes.deferred(key.into(), "tip", true);
        assert!(passes.settled(key, "tip"));
        // The member's retry goes with the next attempt for the same tip only.
        assert!(passes.retry_owed(key, "tip"));
        assert!(!passes.retry_owed(key, "next"));
        // A new tip does not wait for the old one's retry.
        assert!(!passes.settled(key, "next"));
        assert_eq!(passes.deferred[key].wait, FIRST_RETRY);
        passes.deferred(key.into(), "tip", false);
        assert_eq!(passes.deferred[key].wait, FIRST_RETRY * 2);
        for _ in 0..8 {
            passes.deferred(key.into(), "tip", false);
        }
        assert_eq!(passes.deferred[key].wait, LONGEST_RETRY);
        passes.requested(key.into(), "tip");
        assert!(passes.settled(key, "tip"));
        assert!(passes.deferred.is_empty());
        passes.forget("project/43/");
        assert!(!passes.settled(key, "tip"));
    }

    #[test]
    fn a_studio_that_takes_over_requests_every_slot_again() {
        let mut passes = Passes::default();
        passes.standing(true);
        passes.requested("project/43/key".into(), "tip");
        // Still the current Studio: nothing is asked twice.
        passes.standing(true);
        assert!(passes.settled("project/43/key", "tip"));
        // A newer Studio replaced its requests, then stopped.
        passes.standing(false);
        assert!(passes.settled("project/43/key", "tip"));
        passes.standing(true);
        assert!(!passes.settled("project/43/key", "tip"));
    }
}
