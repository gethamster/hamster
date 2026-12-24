//! What a record was made from is checked for all steps together, and the organization's row is
//! taken only for the repository check at the end. These prove on PostgreSQL that this decides
//! as the check of each step alone did, what it costs, that a change of access does not wait
//! while a conversation's records are read, and that nothing is shown when the last check fails.
use super::answer_sources_smoke::{DELETE, Fixture, HIDE, WITHDRAW, policy_checks};
use super::*;
use crate::integrations::conversations::fake_harness::Environment;
use crate::intelligence::{
    ancestry::{Ancestry, Follow},
    knowledge,
    presentation::{PresentationQuery, presentation},
};
use axum::{extract::Query, response::IntoResponse};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Far below what a person would wait, and far above one query.
const SOON: Duration = Duration::from_secs(2);

/// The two checks as they were before 24 December 2026: every step with queries of its own.
mod step_by_step {
    use super::*;

    pub(super) async fn current(
        state: &AppState,
        conn: &mut sqlx::PgConnection,
        ctx: &ExecutionContext,
        resource: Uuid,
    ) -> AppResult<bool> {
        let mut current = resource;
        let mut expected = None;
        let mut seen = HashSet::new();
        for depth in 0..16 {
            if !seen.insert(current) || !knowledge::accessible(state, conn, ctx, current).await? {
                return Ok(false);
            }
            let Some(row) = step(conn, ctx, current).await? else {
                return Ok(false);
            };
            if let Some(old) = row.get::<Option<Uuid>, _>("supersedes_id")
                && !knowledge::accessible(state, conn, ctx, old).await?
            {
                return Ok(false);
            }
            if expected.is_some_and(|v| v != row.get::<i64, _>("version"))
                || row.get::<bool, _>("deleted")
                || row.get::<bool, _>("superseded")
                || (depth == 0 && !row.get::<bool, _>("knowledge"))
            {
                return Ok(false);
            }
            let Some(source) = row.get::<Option<Uuid>, _>("source_resource_id") else {
                return Ok(true);
            };
            current = source;
            expected = row.get::<Option<i64>, _>("source_version");
            if expected.is_none() {
                return Ok(false);
            }
        }
        Ok(false)
    }

    pub(super) async fn observed(
        state: &AppState,
        conn: &mut sqlx::PgConnection,
        ctx: &ExecutionContext,
        resource: Uuid,
    ) -> AppResult<bool> {
        enum Visit {
            Enter(Uuid, usize, bool, Option<i64>),
            Exit(Uuid, bool, Option<i64>),
        }
        let mut pending = vec![Visit::Enter(resource, 0, true, None)];
        let mut active = HashSet::new();
        let mut complete = BTreeSet::new();
        let mut visited = 0;
        while let Some(visit) = pending.pop() {
            let (id, depth, current, expected) = match visit {
                Visit::Exit(id, current, expected) => {
                    active.remove(&id);
                    complete.insert((id, current, expected));
                    continue;
                }
                Visit::Enter(id, depth, current, expected) => (id, depth, current, expected),
            };
            if complete.contains(&(id, current, expected)) {
                continue;
            }
            visited += 1;
            if depth >= 16
                || visited > 250
                || !active.insert(id)
                || !knowledge::accessible(state, conn, ctx, id).await?
            {
                return Ok(false);
            }
            let Some(row) = step(conn, ctx, id).await? else {
                return Ok(false);
            };
            if expected.is_some_and(|version| version < 1 || version > row.get::<i64, _>("version"))
                || row.get::<bool, _>("deleted")
                || (current && row.get::<bool, _>("superseded"))
            {
                return Ok(false);
            }
            pending.push(Visit::Exit(id, current, expected));
            if let Some(old) = row.get::<Option<Uuid>, _>("supersedes_id") {
                pending.push(Visit::Enter(old, depth + 1, false, None));
            }
            if let Some(source) = row.get::<Option<Uuid>, _>("source_resource_id") {
                let version: Option<i64> = row.get("source_version");
                if version.is_none_or(|version| version < 1) {
                    return Ok(false);
                }
                pending.push(Visit::Enter(source, depth + 1, true, version));
            }
        }
        Ok(true)
    }

    async fn step(
        conn: &mut sqlx::PgConnection,
        ctx: &ExecutionContext,
        id: Uuid,
    ) -> AppResult<Option<PgRow>> {
        Ok(sqlx::query("SELECT r.version,k.resource_id IS NOT NULL AS knowledge,k.source_resource_id,k.source_version,k.supersedes_id,k.tombstoned_at IS NOT NULL AS deleted,EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AS superseded FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=$1 AND r.org_id=$2")
            .bind(id)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?)
    }
}

/// Those of `records` that a conversation which has read them may still show, asked together.
async fn observed_among(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    records: &[Uuid],
) -> AppResult<HashSet<Uuid>> {
    let behind = Ancestry::load(
        conn,
        ctx.organization_id,
        records,
        Follow::SourcesAndReplaced,
    )
    .await?;
    let accessible = behind.accessible(state, conn, ctx).await?;
    Ok(records
        .iter()
        .copied()
        .filter(|&id| behind.observed(id, &accessible))
        .collect())
}

/// A statement, the record it changes and the other one it names.
type Change = (&'static str, Uuid, Option<Uuid>);

const NEWER: &str = "UPDATE resources SET version=version+1 WHERE id=$1";
const REPLACES: &str = "UPDATE intelligence_records SET supersedes_id=$2 WHERE resource_id=$1";
const MADE_FROM: &str =
    "UPDATE intelligence_records SET source_resource_id=$2,source_version=1 WHERE resource_id=$1";

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy"]
async fn postgres_a_history_checked_together_decides_as_each_step_alone() -> anyhow::Result<()> {
    studio_db::test_util::isolated("history_parity", parity).await
}

async fn parity(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let fixture = Fixture::seed(pool.clone()).await?;
    let (first, second) = (fixture.plain().await?, fixture.plain().await?);
    let finding = fixture.derived(first).await?;
    let summary = fixture.derived(finding).await?;
    // The newest replaced an older one, which was made from another source.
    let older = fixture.derived(second).await?;
    let newest = fixture.derived(summary).await?;
    sqlx::query(REPLACES)
        .bind(newest)
        .bind(older)
        .execute(&pool)
        .await?;
    // Sixteen steps are the most that are followed.
    let mut chain = vec![fixture.plain().await?];
    for _ in 0..16 {
        chain.push(fixture.derived(*chain.last().expect("a chain")).await?);
    }
    let (sixteen, seventeen) = (chain[15], chain[16]);
    let records = [
        first,
        finding,
        summary,
        older,
        newest,
        sixteen,
        seventeen,
        Uuid::new_v4(),
    ];
    let context = fixture.context().await?;
    let scoped = |project: Uuid| AppState {
        authz: std::sync::Arc::new(fixture.state.authz.within_project(
            fixture.org,
            project,
            Uuid::new_v4(),
        )),
        ..fixture.state.clone()
    };
    let (in_project, elsewhere) = (scoped(fixture.project), scoped(Uuid::new_v4()));
    // What changed, with which values, and whether the newest record is then current
    // knowledge and may still be shown to those who have seen it.
    let cases: [(&str, Option<Change>, (bool, bool)); 11] = [
        ("nothing", None, (true, true)),
        (
            "the oldest source is hidden",
            Some((HIDE, first, None)),
            (false, false),
        ),
        (
            "a step between is hidden",
            Some((HIDE, summary, None)),
            (false, false),
        ),
        (
            "the replaced record is hidden",
            Some((HIDE, older, None)),
            (false, false),
        ),
        (
            "the source of the replaced record is hidden",
            Some((HIDE, second, None)),
            (true, false),
        ),
        (
            "a step between is deleted",
            Some((DELETE, finding, None)),
            (false, false),
        ),
        (
            "the replaced record is deleted",
            Some((DELETE, older, None)),
            (true, false),
        ),
        (
            "a source has moved on",
            Some((NEWER, first, None)),
            (false, true),
        ),
        (
            "one reader of eight has left",
            Some((WITHDRAW, fixture.members[4], None)),
            (false, false),
        ),
        (
            "a step between is replaced",
            Some((REPLACES, sixteen, Some(finding))),
            (false, false),
        ),
        (
            "the history is a circle",
            Some((MADE_FROM, finding, Some(newest))),
            (false, false),
        ),
    ];
    for (name, change, newest_is) in cases {
        for (view, state) in [
            ("own", &fixture.state),
            ("project", &in_project),
            ("another project", &elsewhere),
        ] {
            let mut tx = pool.begin().await?;
            if let Some((sql, id, other)) = change {
                let query = sqlx::query(sql).bind(id);
                let query = match other {
                    Some(other) => query.bind(other),
                    None => query,
                };
                let changed = query.execute(&mut *tx).await?;
                anyhow::ensure!(changed.rows_affected() == 1, "{name}");
            }
            let current =
                knowledge::source_visible_among(state, &mut tx, &context, &records).await?;
            let observed = observed_among(state, &mut tx, &context, &records).await?;
            for id in records {
                assert_eq!(
                    current.contains(&id),
                    step_by_step::current(state, &mut tx, &context, id).await?,
                    "{name}, {view}: current {id} of {records:?}"
                );
                assert_eq!(
                    observed.contains(&id),
                    step_by_step::observed(state, &mut tx, &context, id).await?,
                    "{name}, {view}: observed {id} of {records:?}"
                );
            }
            if view != "another project" {
                assert_eq!(
                    (current.contains(&newest), observed.contains(&newest)),
                    newest_is,
                    "{name}, {view}"
                );
            }
            tx.rollback().await?;
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy; prints the check's cost"]
async fn postgres_a_history_check_does_not_grow_with_its_steps() -> anyhow::Result<()> {
    studio_db::test_util::isolated("history_cost", cost).await
}

/// Records of `steps` steps in all, 127 each: every one but the last level replaced one record
/// and was made from another.
async fn branched(fixture: &Fixture, pool: &sqlx::PgPool) -> anyhow::Result<Uuid> {
    const STEPS: usize = 127;
    let ids: Vec<Uuid> = (0..STEPS).map(|_| Uuid::new_v4()).collect();
    let behind = |index: usize| ids.get(index).copied();
    let sources: Vec<Option<Uuid>> = (0..STEPS).map(|n| behind(2 * n + 1)).collect();
    let replaced: Vec<Option<Uuid>> = (0..STEPS).map(|n| behind(2 * n + 2)).collect();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) SELECT id,$2,$3,$3,'knowledge',$4 FROM unnest($1::uuid[]) AS id")
        .bind(&ids).bind(fixture.org).bind(fixture.project).bind(fixture.founder)
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version,supersedes_id) SELECT id,'Finding','Fixture',source,CASE WHEN source IS NOT NULL THEN 1 END,replaced FROM unnest($1::uuid[],$2::uuid[],$3::uuid[]) AS step(id,source,replaced)")
        .bind(&ids).bind(&sources).bind(&replaced)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(ids[0])
}

async fn cost(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let fixture = Fixture::seed(pool.clone()).await?;
    let state = &fixture.state;
    let records = [
        branched(&fixture, &pool).await?,
        branched(&fixture, &pool).await?,
    ];
    sqlx::query("ANALYZE").execute(&pool).await?;
    let everyone = fixture.context().await?;
    let five = ExecutionContext {
        audience: everyone.audience[..5].to_vec(),
        ..everyone.clone()
    };
    for context in [&five, &everyone] {
        let mut together = Vec::new();
        for read in [&records[..1], &records[..]] {
            let mut tx = pool.begin().await?;
            sqlx::query("SET LOCAL track_functions='all'")
                .execute(&mut *tx)
                .await?;
            let start = policy_checks(&mut tx).await?;
            let started = Instant::now();
            for &record in read {
                assert!(step_by_step::observed(state, &mut tx, context, record).await?);
            }
            let (before, middle) = (started.elapsed(), policy_checks(&mut tx).await?);
            let started = Instant::now();
            assert_eq!(
                observed_among(state, &mut tx, context, read).await?.len(),
                read.len()
            );
            let (after, end) = (started.elapsed(), policy_checks(&mut tx).await?);
            tx.rollback().await?;
            println!(
                "HISTORY {} steps, {} readers | before {} ms, {} policy checks | after {} ms, {} policy checks",
                127 * read.len(),
                context.audience.len(),
                before.as_millis(),
                middle - start,
                after.as_millis(),
                end - middle,
            );
            assert!(20 * (end - middle) < middle - start);
            together.push(end - middle);
        }
        assert_eq!(together[0], together[1], "one check for all steps");
    }
    Ok(())
}

/// A conversation on the fixture's thread that has read a goal, its source and a repository.
struct Talk {
    fixture: Fixture,
    actor: Uuid,
    id: Uuid,
    repository: Uuid,
    _environment: Environment,
}

const TITLE: &str = "Launch in the spring";

impl Talk {
    async fn seed(pool: &sqlx::PgPool) -> anyhow::Result<Self> {
        let environment = Environment::capture();
        let fixture = Fixture::seed(pool.clone()).await?;
        // Nothing here calls the agent. SAFETY: database tests run one per process.
        unsafe {
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "history");
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({fixture.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"rev"}}).to_string());
        }
        let actor = fixture.members[0];
        let id = conversations::ensure(
            &fixture.state,
            actor,
            fixture.org,
            Some(fixture.thread),
            None,
            &Uuid::new_v4().to_string(),
        )
        .await?;
        let source = fixture.plain().await?;
        let goal = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'goal',$5)")
            .bind(goal).bind(fixture.org).bind(fixture.thread).bind(fixture.project).bind(actor)
            .execute(pool).await?;
        sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version) VALUES($1,$2,'Fixture',$3,1)")
            .bind(goal).bind(TITLE).bind(source)
            .execute(pool).await?;
        for read in [source, goal] {
            sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) SELECT id,$2,$3,1,$4,auth_revision FROM organizations WHERE id=$1")
                .bind(fixture.org).bind(id).bind(read).bind(actor)
                .execute(pool).await?;
        }
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'history','our-git','token','source','organization',$2,'Our Git','source','default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
            .bind(repository).bind(fixture.org)
            .execute(pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/shop','main',true)")
            .bind(repository).bind(fixture.project)
            .execute(pool).await?;
        sqlx::query("INSERT INTO intelligence_repository_sources(conversation_id,repository_id,provider,access_project_id) VALUES($1,$2,'our_git',$3)")
            .bind(id).bind(repository.to_string()).bind(fixture.project)
            .execute(pool).await?;
        Ok(Self {
            fixture,
            actor,
            id,
            repository,
            _environment: environment,
        })
    }

    async fn context(&self) -> AppResult<ExecutionContext> {
        let mut context = self.fixture.context().await?;
        context.conversation_id = Some(self.id);
        Ok(context)
    }

    /// The status and the whole text a person gets who opens the conversation's records.
    async fn open(&self) -> anyhow::Result<(axum::http::StatusCode, String)> {
        let response = presentation(
            State(self.fixture.state.clone()),
            CurrentUser {
                user_id: self.actor,
                session_id: Uuid::new_v4(),
            },
            Query(PresentationQuery {
                org_id: self.fixture.org,
                resource_id: Some(self.fixture.thread),
                conversation_id: Some(self.id),
            }),
        )
        .await
        .into_response();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await?;
        Ok((status, String::from_utf8(body.to_vec())?))
    }
}

/// Returns once a session waits for a lock.
async fn somebody_waits(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    for _ in 0..200 {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity \
             WHERE datname=current_database() AND wait_event_type='Lock')",
        )
        .fetch_one(pool)
        .await?;
        if waits {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("nobody waits for a lock")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_slow_read_of_a_history_holds_no_change_up_and_shows_nothing_lost_meanwhile()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("history_lock_last", lock_last).await
}

async fn lock_last(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let talk = Talk::seed(&pool).await?;
    let (status, shown) = talk.open().await?;
    anyhow::ensure!(status == 200 && shown.contains(TITLE), "{status}: {shown}");

    let access = "UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1";
    let closed = "UPDATE our_git_repositories SET selected=false WHERE id=$1";
    let opened = "UPDATE our_git_repositories SET selected=true WHERE id=$1";
    let org = talk.fixture.org;
    for (name, change) in [
        ("nothing", None),
        ("an access rule", Some((access, org))),
        ("the repository", Some((closed, talk.repository))),
    ] {
        let context = talk.context().await?;
        // Reading the records takes as long as this table is held.
        let mut slow = pool.begin().await?;
        sqlx::query("LOCK TABLE intelligence_records IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *slow)
            .await?;
        let recheck = tokio::spawn({
            let state = talk.fixture.state.clone();
            async move { sources::revalidate(&state, &context).await }
        });
        somebody_waits(&pool).await?;
        // Meanwhile another person's change gets the organization's row at once.
        let mut other = pool.begin().await?;
        tokio::time::timeout(
            SOON,
            talk.fixture.state.authz.check_in_tx(
                &mut other,
                talk.fixture.founder,
                org,
                talk.fixture.project,
                "edit",
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("{name}: a change waited for the read of the records"))??;
        other.commit().await?;
        if let Some((change, id)) = change {
            tokio::time::timeout(SOON, talk.fixture.set(change, id)).await??;
        }
        anyhow::ensure!(!recheck.is_finished(), "{name}: the read did not wait");
        slow.commit().await?;
        let checked = recheck.await?;
        // What was lost while the records were read refuses them, though each was readable.
        let right = match name {
            "nothing" => checked.is_ok(),
            "an access rule" => matches!(checked, Err(AppError::Conflict(_))),
            _ => matches!(checked, Err(AppError::Forbidden)),
        };
        anyhow::ensure!(right, "{name}: {checked:?}");
    }

    // The repository is still closed: the records themselves may be read, and none is shown.
    let (status, shown) = talk.open().await?;
    anyhow::ensure!(status == 403 && !shown.contains(TITLE), "{status}: {shown}");
    talk.fixture.set(opened, talk.repository).await?;

    // The same when it is closed while the person's page is being read.
    let mut slow = pool.begin().await?;
    sqlx::query("LOCK TABLE intelligence_records IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *slow)
        .await?;
    let (opening, ()) = tokio::try_join!(talk.open(), async {
        somebody_waits(&pool).await?;
        talk.fixture.set(closed, talk.repository).await?;
        slow.commit().await?;
        anyhow::Ok(())
    })?;
    let (status, shown) = opening;
    anyhow::ensure!(status == 403 && !shown.contains(TITLE), "{status}: {shown}");
    talk.fixture.set(opened, talk.repository).await?;
    let (status, shown) = talk.open().await?;
    anyhow::ensure!(status == 200 && shown.contains(TITLE), "{status}: {shown}");
    Ok(())
}
