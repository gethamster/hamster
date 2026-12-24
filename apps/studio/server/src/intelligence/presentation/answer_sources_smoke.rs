//! An answer is delivered while its organization's row is held, so the question's sources are
//! checked together. These prove on PostgreSQL that this decides as the check of each source
//! alone does, that whoever or whatever is lost after the first check is still refused, and
//! what the check costs with up to 1,000 sources. The harness is a mock; no model calls.
use super::super::snapshots::SourceScope;
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use crate::workspace::join_smoke::state;
use std::time::{Duration, Instant};

/// Eight people read the thread: its starter, whose access another admin granted, the founder
/// and six members. Each grant but the founder's has a lineage the policy must prove.
const MEMBERS: usize = 7;

pub(super) struct Fixture {
    pub(super) state: AppState,
    pub(super) org: Uuid,
    pub(super) project: Uuid,
    pub(super) founder: Uuid,
    /// The starter first.
    pub(super) members: Vec<Uuid>,
    pub(super) thread: Uuid,
}

impl Fixture {
    pub(super) async fn seed(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let state = state(pool).await?;
        let (founder, project, thread) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let members: Vec<Uuid> = (0..MEMBERS).map(|_| Uuid::new_v4()).collect();
        let mut tx = state.pool.begin().await?;
        for user in members.iter().chain([&founder]) {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person')")
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        let org = state.authz.bootstrap_org_in_tx(&mut tx, founder).await?;
        for member in &members {
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
                .bind(org)
                .bind(member)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Shop','shop')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(founder).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, project, founder)
            .await?;
        tx.commit().await?;
        for (index, &member) in members.iter().enumerate() {
            let role: Uuid =
                sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND tier=$2")
                    .bind(org)
                    .bind(if index == 0 { 3_i16 } else { 2 })
                    .fetch_one(&state.pool)
                    .await?;
            crate::authz::create_grant_as(
                &state,
                founder,
                org,
                crate::authz::GrantInput {
                    resource_id: org,
                    subject_type: "user".into(),
                    subject_id: member,
                    role_id: role,
                    effect: "allow".into(),
                    delegable: false,
                    expires_at: None,
                },
            )
            .await?;
        }
        let mut tx = state.pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
            .bind(thread).bind(org).bind(project).bind(members[0]).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, members[0])
            .await?;
        sqlx::query(
            "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Launch','When do we launch?')",
        )
        .bind(thread)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            state,
            org,
            project,
            founder,
            members,
            thread,
        })
    }

    pub(super) async fn plain(&self) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
            .bind(id).bind(self.org).bind(self.project).bind(self.founder)
            .execute(&self.state.pool).await?;
        Ok(id)
    }

    pub(super) async fn derived(&self, from: Uuid) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'knowledge',$4)")
            .bind(id).bind(self.org).bind(self.project).bind(self.founder)
            .execute(&self.state.pool).await?;
        sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version) SELECT $1,'Finding','Fixture',id,version FROM resources WHERE id=$2")
            .bind(id).bind(from).execute(&self.state.pool).await?;
        Ok(id)
    }

    /// Changes one record, or changes it back.
    pub(super) async fn set(&self, sql: &str, id: Uuid) -> anyhow::Result<()> {
        let changed = sqlx::query(sql).bind(id).execute(&self.state.pool).await?;
        anyhow::ensure!(changed.rows_affected() == 1, "{sql}");
        Ok(())
    }

    pub(super) async fn context(&self) -> AppResult<ExecutionContext> {
        browser_context(&self.state, self.members[0], self.org, Some(self.thread)).await
    }
}

pub(super) const HIDE: &str = "UPDATE resources SET private=true WHERE id=$1";
const SHOW: &str = "UPDATE resources SET private=false WHERE id=$1";
pub(super) const DELETE: &str =
    "UPDATE intelligence_records SET tombstoned_at=now() WHERE resource_id=$1";
const RESTORE: &str = "UPDATE intelligence_records SET tombstoned_at=NULL WHERE resource_id=$1";
pub(super) const WITHDRAW: &str = "UPDATE memberships SET active=false WHERE user_id=$1";
const REJOIN: &str = "UPDATE memberships SET active=true WHERE user_id=$1";

fn snapshot(sources: &[Uuid]) -> Value {
    sources
        .iter()
        .map(|id| json!({"sourceId":id,"sourceVersion":1}))
        .collect()
}

/// Each source checked alone, as before the sources were checked together.
async fn alone(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    sources: &[Uuid],
) -> AppResult<bool> {
    let mut scope = SourceScope::new();
    for &source in sources {
        if !scope.valid_source(state, conn, context, source).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy"]
async fn postgres_a_questions_sources_checked_together_decide_as_each_alone() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_sources_parity", parity).await
}

async fn parity(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let fixture = Fixture::seed(pool).await?;
    let (first, second) = (fixture.plain().await?, fixture.plain().await?);
    let from_first = fixture.derived(first).await?;
    let from_derived = fixture.derived(from_first).await?;
    let mixed = [first, second, from_first, from_derived];
    let context = fixture.context().await?;
    assert_eq!(context.audience.len(), MEMBERS + 1, "everyone reads it");
    let scoped = |project: Uuid| AppState {
        authz: std::sync::Arc::new(fixture.state.authz.within_project(
            fixture.org,
            project,
            Uuid::new_v4(),
        )),
        ..fixture.state.clone()
    };
    let (in_project, elsewhere) = (scoped(fixture.project), scoped(Uuid::new_v4()));
    let missing = Uuid::new_v4();
    // What changed, to which record, and whether the mixed list is still readable by all.
    let cases = [
        ("nothing", None, true),
        ("a plain source", Some((HIDE, SHOW, second)), false),
        (
            "the source of a derived one",
            Some((HIDE, SHOW, first)),
            false,
        ),
        (
            "a derived source",
            Some((DELETE, RESTORE, from_first)),
            false,
        ),
        (
            "one reader of eight",
            Some((WITHDRAW, REJOIN, fixture.members[4])),
            false,
        ),
        ("nothing again", None, true),
    ];
    for (name, change, readable) in cases {
        if let Some((change, _, id)) = change {
            fixture.set(change, id).await?;
        }
        for sources in [
            &mixed[..],
            &mixed[..2],
            &mixed[2..],
            &[first],
            &[second],
            &[from_first],
            &[from_derived],
            &[second, missing],
            &[],
        ] {
            for (view, state) in [
                ("own", &fixture.state),
                ("project", &in_project),
                ("another project", &elsewhere),
            ] {
                let mut tx = state.pool.begin().await?;
                let expected = alone(state, &mut tx, &context, sources).await?;
                let together = SourceScope::new()
                    .valid_sources(state, &mut tx, &context, sources)
                    .await?;
                assert_eq!(together, expected, "{name}, {view}: {sources:?}");
                if view != "another project" && sources.len() == mixed.len() {
                    assert_eq!(together, readable, "{name}, {view}");
                }
                tx.rollback().await?;
            }
        }
        // An approval also binds each source's version, for every source of the list.
        let mut tx = fixture.state.pool.begin().await?;
        let (state, sources) = (&fixture.state, snapshot(&mixed));
        assert_eq!(
            super::super::snapshot_valid(state, &mut tx, &context, &sources).await?,
            readable,
            "{name}: approval"
        );
        let mut newer = sources;
        newer[1]["sourceVersion"] = json!(2);
        assert!(!super::super::snapshot_valid(state, &mut tx, &context, &newer).await?);
        tx.rollback().await?;
        if let Some((_, undo, id)) = change {
            fixture.set(undo, id).await?;
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_what_is_lost_after_the_first_check_still_refuses_the_answer() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_sources_lost", lost).await
}

async fn lost(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let fixture = Fixture::seed(pool).await?;
    let (state, actor) = (&fixture.state, fixture.members[0]);
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({fixture.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let id = conversations::ensure(
        state,
        actor,
        fixture.org,
        Some(fixture.thread),
        None,
        &Uuid::new_v4().to_string(),
    )
    .await?;
    conversations::send(state, actor, id, "ask-launch", "Plan the launch.").await?;
    let delivery = harness.events("session-1")[0]["meta"]["deliveryIds"].clone();
    harness.emit(
        "session-1",
        json!({"type":"input.requested","meta":{"id":"launch-question","deliveryIds":delivery},"data":{"requests":[
            {"requestId":"date","kind":"question","prompt":"When should we launch?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":"date","input":{}}},
        ]}}),
    );
    let (first, second) = (fixture.plain().await?, fixture.plain().await?);
    let derived = fixture.derived(first).await?;
    // What the conversation read before it asked is what the question keeps as its sources.
    for source in [first, second, derived] {
        sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) SELECT id,$2,$3,1,$4,auth_revision FROM organizations WHERE id=$1")
            .bind(fixture.org).bind(id).bind(source).bind(actor)
            .execute(&state.pool).await?;
    }
    assert_eq!(channel_requests(state, actor, id).await?.len(), 1);
    // The answer is recorded, as `reply_in` does before it delivers one.
    sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id='answer-date',reply_value='{\"text\":\"Friday\"}',replied_by=$2,replied_at=now() WHERE conversation_id=$1")
        .bind(id).bind(actor)
        .execute(&state.pool).await?;
    let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(row.get::<Vec<Uuid>, _>("audience").len(), MEMBERS + 1);
    assert_eq!(
        row.get::<Value, _>("source_snapshot")
            .as_array()
            .map(Vec::len),
        Some(3)
    );
    let response = json!({"requestId":"date","text":"Friday"});
    let delivered = || harness.messages.lock().unwrap().len();
    let before = delivered();

    for (name, change, undo, record, refusal) in [
        (
            "a plain source",
            HIDE,
            SHOW,
            second,
            "A source changed or is no longer accessible.",
        ),
        (
            "the source of a derived one",
            HIDE,
            SHOW,
            first,
            "A source changed or is no longer accessible.",
        ),
        (
            "a derived source",
            DELETE,
            RESTORE,
            derived,
            "A source changed or is no longer accessible.",
        ),
        (
            "another reader",
            WITHDRAW,
            REJOIN,
            fixture.members[4],
            "The audience changed.",
        ),
        (
            "the person who answers",
            WITHDRAW,
            REJOIN,
            actor,
            "The audience changed.",
        ),
    ] {
        let conversation = conversations::load(state, actor, id, "comment").await?;
        let context = input_context(state, actor, &conversation, conversation.steers).await?;
        // The check before the answer takes the organization's row passes.
        assert_eq!(
            input_reason(state, &context, &conversation, &row).await?,
            None
        );
        fixture.set(change, record).await?;
        let refused = dispatch_reply(
            state,
            &context,
            &conversation,
            &row,
            "answer-date",
            &response,
        )
        .await
        .map_err(|failure| failure.error);
        assert!(
            matches!(&refused, Err(AppError::Conflict(reason)) if reason == refusal),
            "{name}: {refused:?}"
        );
        assert_eq!(delivered(), before, "{name}: nothing reached the agent");
        fixture.set(undo, record).await?;
        // Every change of access moves the organization's revision, which refuses on its own.
        let revision = "UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1";
        fixture.set(revision, fixture.org).await?;
        let refused = dispatch_reply(
            state,
            &context,
            &conversation,
            &row,
            "answer-date",
            &response,
        )
        .await
        .map_err(|failure| failure.error);
        assert!(
            matches!(&refused, Err(AppError::Conflict(reason)) if reason == "The input authority changed."),
            "{name}: {refused:?}"
        );
        assert_eq!(delivered(), before, "{name}: nothing reached the agent");
    }

    // With everything back, the same answer goes to the agent once.
    let conversation = conversations::load(state, actor, id, "comment").await?;
    let context = input_context(state, actor, &conversation, conversation.steers).await?;
    let receipt = dispatch_reply(
        state,
        &context,
        &conversation,
        &row,
        "answer-date",
        &response,
    )
    .await
    .map_err(|failure| failure.error)?;
    assert_eq!(receipt["state"], "submitted");
    assert_eq!(delivered(), before + 1);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy; prints the check's cost"]
async fn postgres_a_questions_source_check_does_not_grow_with_its_sources() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_sources_cost", cost).await
}

async fn cost(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let fixture = Fixture::seed(pool).await?;
    let mut sources = Vec::new();
    for _ in 0..1000 {
        sources.push(fixture.plain().await?);
    }
    sqlx::query("ANALYZE").execute(&fixture.state.pool).await?;
    let everyone = fixture.context().await?;
    let five = ExecutionContext {
        audience: everyone.audience[..5].to_vec(),
        ..everyone.clone()
    };
    let mut checks = Vec::new();
    // 195 sources and five readers is the question whose answer held Foundry's organization for
    // over ten seconds (2026-12-23). A long conversation's question keeps more than 500, the
    // most one policy query takes.
    for (count, context) in [
        (10, &five),
        (195, &five),
        (250, &five),
        (500, &five),
        (1000, &five),
        (250, &everyone),
        (1000, &everyone),
    ] {
        let sources = &sources[..count];
        // One by one, the larger lists take minutes.
        let before = if count <= 250 {
            let (time, checks) = timed(&fixture, context, sources, true).await?;
            format!("before {} ms, {checks} policy checks | ", time.as_millis())
        } else {
            String::new()
        };
        let (after, after_checks) = timed(&fixture, context, sources, false).await?;
        println!(
            "COSTS {count} sources, {} readers | {before}after {} ms, {after_checks} policy checks",
            context.audience.len(),
            after.as_millis(),
        );
        checks.push(after_checks);
    }
    assert!(
        checks[..4].iter().all(|&count| count == checks[0]) && checks[4] == 2 * checks[0],
        "one check per reader for every 500 sources: {checks:?}"
    );

    // One source lost in either half of a long list still refuses the whole list.
    for lost in [sources[3], sources[999]] {
        fixture.set(HIDE, lost).await?;
        let mut tx = fixture.state.pool.begin().await?;
        assert!(
            !SourceScope::new()
                .valid_sources(&fixture.state, &mut tx, &everyone, &sources)
                .await?
        );
        let frozen = snapshot(&sources);
        assert!(!super::super::snapshot_valid(&fixture.state, &mut tx, &everyone, &frozen).await?);
        assert!(
            !super::super::snapshot_readable(&fixture.state, &mut tx, &everyone, &frozen).await?
        );
        tx.rollback().await?;
        fixture.set(SHOW, lost).await?;
    }
    Ok(())
}

/// The time an answer's source check takes, and the policy checks it runs: twice each source
/// alone, as a delivery did under the organization's row, or once together.
async fn timed(
    fixture: &Fixture,
    context: &ExecutionContext,
    sources: &[Uuid],
    before: bool,
) -> anyhow::Result<(Duration, i64)> {
    let mut tx = fixture.state.pool.begin().await?;
    sqlx::query("SET LOCAL track_functions='all'")
        .execute(&mut *tx)
        .await?;
    let earlier = policy_checks(&mut tx).await?;
    let started = Instant::now();
    if before {
        for _ in 0..2 {
            assert!(alone(&fixture.state, &mut tx, context, sources).await?);
        }
    } else {
        assert!(
            SourceScope::new()
                .valid_sources(&fixture.state, &mut tx, context, sources)
                .await?
        );
    }
    let time = started.elapsed();
    let checks = policy_checks(&mut tx).await? - earlier;
    tx.rollback().await?;
    Ok((time, checks))
}

/// The policy checks this connection has counted. It may still show those of an earlier
/// transaction, until it hands them to the server's statistics, so only a difference counts.
pub(super) async fn policy_checks(conn: &mut sqlx::PgConnection) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_xact_user_functions WHERE funcname IN ('authz_permission_valid','authz_permitted_resources')")
        .fetch_one(conn)
        .await?)
}
