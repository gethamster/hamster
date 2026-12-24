//! PostgreSQL contract of the skills a turn of Chief starts with: they are read before the
//! organization's row is taken, a turn starts no later for it, and a skill withdrawn while they
//! are read is not used.
use super::*;
use crate::authz::Authorization;
use crate::intelligence::projects_smoke::{
    create_project, insert_conversation, insert_user, make_ctx, test_state,
};
use sqlx::PgPool;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(10);
/// Turns measured for each size, old and new in turn.
const TURNS: usize = 15;

/// An organization with skills, and a turn of Chief in it.
#[derive(Clone)]
struct World {
    state: AppState,
    ctx: ExecutionContext,
    skills: Vec<Uuid>,
}

impl World {
    /// `count` skills, each made from a document of its own.
    async fn new(pool: &PgPool, count: usize) -> anyhow::Result<Self> {
        let state = test_state(pool.clone(), Authorization::new(pool.clone()).await?);
        let alice = insert_user(pool, "Alice").await?;
        let org = state.authz.bootstrap_org(alice).await?;
        let project = create_project(pool, org, alice, "Home", "home", false, false).await?;
        let conversation = insert_conversation(pool, org, project, alice, "turn").await?;
        let skills: Vec<Uuid> = (0..count).map(|_| Uuid::new_v4()).collect();
        let documents: Vec<Uuid> = (0..count).map(|_| Uuid::new_v4()).collect();
        let names: Vec<String> = (0..count).map(|n| format!("skill-{n:03}")).collect();
        let mut tx = pool.begin().await?;
        for (kind, ids) in [("skill", &skills), ("document", &documents)] {
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) SELECT id,$2,$2,$3,$4 FROM unnest($1::uuid[]) id")
                .bind(ids)
                .bind(org)
                .bind(kind)
                .bind(alice)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO intelligence_skills(resource_id,org_id,name) SELECT id,$2,name FROM unnest($1::uuid[],$3::text[]) skill(id,name)")
            .bind(&skills)
            .bind(org)
            .bind(&names)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO intelligence_skill_revisions(skill_id,revision,title,description,markdown,roles,enabled,source_refs,source_policy_revision,authored_by) SELECT skill.id,1,'Ship safely','How the team ships.',repeat('Check the evidence. ',100),ARRAY['chief'],true,jsonb_build_array(jsonb_build_object('sourceId',skill.document,'sourceVersion',r.version)),1,$3 FROM unnest($1::uuid[],$2::uuid[]) skill(id,document) JOIN resources r ON r.id=skill.document")
            .bind(&skills)
            .bind(&documents)
            .bind(alice)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let policy_revision =
            sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
                .bind(org)
                .fetch_one(pool)
                .await?;
        Ok(Self {
            state,
            ctx: ExecutionContext {
                policy_revision,
                ..make_ctx(org, alice, project, conversation, vec![alice], None)
            },
            skills,
        })
    }

    /// The skills a turn starts with, as the agent asks for them.
    async fn package(&self, execution: &str) -> AppResult<Value> {
        list(
            &self.state,
            &self.ctx,
            true,
            json!({"_executionId": execution}),
        )
        .await
    }

    async fn pinned(&self, execution: &str) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar("SELECT p.skill_id FROM intelligence_guidance_pins p JOIN intelligence_skills s ON s.resource_id=p.skill_id WHERE p.execution_id=$1 ORDER BY s.name")
            .bind(execution)
            .fetch_all(&self.state.pool)
            .await?)
    }
}

fn ids(package: &Value) -> Vec<Uuid> {
    package["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| store::id(item, "id").ok())
        .collect()
}

/// Returns once a session of this test waits for a lock.
async fn waiting(pool: &PgPool) -> anyhow::Result<()> {
    for _ in 0..200 {
        let waits: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')")
            .fetch_one(pool)
            .await?;
        if waits {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("nothing waits for a lock")
}

/// The list as it was: the organization's row is held while each skill is checked, read and
/// recorded, one after the other.
async fn one_by_one(world: &World, execution: &str) -> AppResult<Value> {
    let (state, ctx) = (&world.state, &world.ctx);
    let mut tx = state.pool.begin().await?;
    let resource = ctx.resource_id.unwrap_or(ctx.organization_id);
    store::guard(state, &mut tx, ctx, resource, "read", false).await?;
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT s.resource_id FROM intelligence_skills s JOIN intelligence_skill_revisions v ON v.skill_id=s.resource_id AND v.revision=s.current_revision WHERE s.org_id=$1 AND (NOT $2 OR(s.disabled_at IS NULL AND v.enabled AND $3=ANY(v.roles))) AND authz_permission_valid($1,$4,s.resource_id,'read',false,ARRAY[]::uuid[]) ORDER BY s.name LIMIT 100").bind(ctx.organization_id).bind(true).bind(CHIEF).bind(ctx.actor_id).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    let mut budget = 64000usize;
    for id in ids {
        if !store::accessible(state, &mut tx, ctx, id).await? {
            continue;
        }
        let item = projection(&mut tx, id, None).await?;
        match validate_sources(state, &mut tx, ctx, &item["sources"], None).await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound | AppError::Conflict(_)) => continue,
            Err(error) => return Err(error),
        }
        let length = item["markdown"].as_str().map_or(0, str::len)
            + item["description"].as_str().map_or(0, str::len);
        if length > budget {
            continue;
        }
        budget -= length;
        sqlx::query("INSERT INTO intelligence_guidance_pins(org_id,conversation_id,execution_id,skill_id,revision,actor_id,policy_revision) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING").bind(ctx.organization_id).bind(ctx.conversation_id).bind(execution).bind(id).bind(item["revision"].as_i64()).bind(ctx.actor_id).bind(ctx.policy_revision).execute(&mut *tx).await?;
        items.push(item);
        if items.len() == MOST {
            break;
        }
    }
    tx.commit().await?;
    Ok(json!({"items":items,"instructionsOnly":true,"executionId":execution}))
}

fn middle(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

/// With 1 and with 100 skills: the same skills in the same order, the same records of them, and
/// no later than before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_turn_starts_with_the_same_skills_and_no_later() -> anyhow::Result<()> {
    for count in [1, 100] {
        studio_db::test_util::isolated("skill_list_time", move |pool| async move {
            let world = World::new(&pool, count).await?;
            // Both once before the clock runs, so neither pays for a cold cache.
            let old = one_by_one(&world, "old").await?;
            let new = world.package("new").await?;
            anyhow::ensure!(old["items"] == new["items"], "the skills differ");
            anyhow::ensure!(ids(&new).len() == count.min(MOST));
            anyhow::ensure!(ids(&new) == world.skills[..count.min(MOST)]);
            anyhow::ensure!(world.pinned("new").await? == world.pinned("old").await?);
            let (mut before, mut after) = (Vec::new(), Vec::new());
            for turn in 0..TURNS {
                let at = Instant::now();
                one_by_one(&world, &format!("old-{turn}")).await?;
                before.push(at.elapsed());
                let at = Instant::now();
                world.package(&format!("new-{turn}")).await?;
                after.push(at.elapsed());
            }
            let (before, after) = (middle(before), middle(after));
            println!("TURN START {count} skills | before {before:?} | after {after:?}");
            // A few milliseconds are the clock's own spread on a busy machine.
            anyhow::ensure!(
                after <= before + Duration::from_millis(5),
                "a turn with {count} skills starts later: {before:?}, now {after:?}"
            );
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// While a turn reads its skills, a change to the organization goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_slow_read_of_the_skills_holds_no_change_up() -> anyhow::Result<()> {
    studio_db::test_util::isolated("skill_list_slow", |pool| async move {
        let world = World::new(&pool, 3).await?;
        let mut slow = pool.begin().await?;
        sqlx::query("LOCK TABLE intelligence_skill_revisions IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *slow)
            .await?;
        let turn = tokio::spawn({
            let world = world.clone();
            async move { world.package("slow").await }
        });
        waiting(&pool).await?;
        let ctx = &world.ctx;
        let mut change = pool.begin().await?;
        tokio::time::timeout(
            Duration::from_secs(1),
            world.state.authz.check_in_tx(
                &mut change,
                ctx.actor_id,
                ctx.organization_id,
                ctx.organization_id,
                "manage_org",
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("a change waited for the skills of a turn"))??;
        change.commit().await?;
        slow.rollback().await?;
        let package = tokio::time::timeout(PATIENCE, turn).await???;
        anyhow::ensure!(ids(&package) == world.skills);
        Ok(())
    })
    .await
}

/// The turn has read its skills and waits for its check. What is withdrawn meanwhile is neither
/// used nor recorded, and after a change of the access rules nothing is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_skill_withdrawn_while_a_turn_reads_is_not_used() -> anyhow::Result<()> {
    studio_db::test_util::isolated("skill_list_withdrawn", |pool| async move {
        let world = World::new(&pool, 5).await?;
        let [disabled, switched_off, moved_on, kept, edited] = world.skills[..] else {
            anyhow::bail!("five skills")
        };
        let ctx = &world.ctx;
        let hold = async || -> anyhow::Result<_> {
            let mut change = pool.begin().await?;
            world
                .state
                .authz
                .check_in_tx(
                    &mut change,
                    ctx.actor_id,
                    ctx.organization_id,
                    ctx.organization_id,
                    "manage_org",
                )
                .await?;
            Ok(change)
        };
        let start = |execution: &'static str| {
            let world = world.clone();
            tokio::spawn(async move { world.package(execution).await })
        };
        let mut change = hold().await?;
        let turn = start("withdrawn");
        waiting(&pool).await?;
        sqlx::query("UPDATE intelligence_skills SET disabled_at=now() WHERE resource_id=$1")
            .bind(disabled)
            .execute(&mut *change)
            .await?;
        for (skill, enabled) in [(switched_off, false), (edited, true)] {
            sqlx::query("INSERT INTO intelligence_skill_revisions(skill_id,revision,title,description,markdown,roles,enabled,source_refs,source_policy_revision,authored_by) SELECT skill_id,2,title,description,'Edited.',roles,$2,source_refs,source_policy_revision,authored_by FROM intelligence_skill_revisions WHERE skill_id=$1 AND revision=1")
                .bind(skill)
                .bind(enabled)
                .execute(&mut *change)
                .await?;
            sqlx::query("UPDATE intelligence_skills SET current_revision=2 WHERE resource_id=$1")
                .bind(skill)
                .execute(&mut *change)
                .await?;
        }
        sqlx::query("UPDATE resources SET version=version+1 WHERE id=(SELECT (source_refs->0->>'sourceId')::uuid FROM intelligence_skill_revisions WHERE skill_id=$1)")
            .bind(moved_on)
            .execute(&mut *change)
            .await?;
        change.commit().await?;
        let package = tokio::time::timeout(PATIENCE, turn).await???;
        // An edited skill is used as it was read, and recorded as that revision.
        anyhow::ensure!(ids(&package) == [kept, edited], "{:?}", ids(&package));
        anyhow::ensure!(package["items"][1]["revision"] == 1);
        anyhow::ensure!(world.pinned("withdrawn").await? == [kept, edited]);

        let mut change = hold().await?;
        let turn = start("rules-changed");
        waiting(&pool).await?;
        Authorization::bump_in_tx(
            &mut change,
            ctx.organization_id,
            ctx.actor_id,
            ctx.organization_id,
            "membership.suspended",
            json!({}),
        )
        .await?;
        change.commit().await?;
        let refused = tokio::time::timeout(PATIENCE, turn).await??;
        anyhow::ensure!(
            refused.as_ref().is_err_and(store::access_rules_changed),
            "{refused:?}"
        );
        anyhow::ensure!(world.pinned("rules-changed").await?.is_empty());
        Ok(())
    })
    .await
}
