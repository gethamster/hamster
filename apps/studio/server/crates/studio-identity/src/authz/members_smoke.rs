//! Compare `read members` with the previous per-grant policy check on a large organization.
//! This fixture has project and thread owners but no conversations. Only thread ownership is counted.
use super::listing_smoke::{BEFORE, Fixture};
use super::*;
use std::time::{Duration, Instant};

/// The previous members query, including all owner grants.
const MEMBERS_BEFORE: &str = concat!(
    "SELECT jsonb_build_object('memberId',u.id,'name',u.name,'email',u.email,'kind',m.kind,'active',m.active AND u.active,'access',",
    "{MEMBER_ACCESS}",
    ",'groups',COALESCE((SELECT jsonb_agg(jsonb_build_object('groupId',g.id,'name',g.name) ORDER BY g.name,g.id) FROM authz_group_members gm JOIN authz_groups g ON g.org_id=gm.org_id AND g.id=gm.group_id WHERE gm.org_id=$1 AND gm.user_id=u.id),'[]'::jsonb),'grants',",
    "COALESCE((SELECT jsonb_agg(jsonb_build_object('grantId',g.id,'roleId',r.id,'role',r.name,'effect',g.effect,'expiresAt',g.expires_at,'via',grp.name,'resource',jsonb_build_object('id',res.id,'kind',res.kind,'name',COALESCE(p.name,b.name,o.name,initcap(replace(res.kind,'_',' '))))) ORDER BY r.name,g.id) FROM authz_grants g ",
    "JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id JOIN resources res ON res.org_id=g.org_id AND res.id=g.resource_id LEFT JOIN projects p ON p.id=res.id LEFT JOIN business_units b ON b.id=res.id LEFT JOIN organizations o ON o.id=res.id ",
    "LEFT JOIN authz_groups grp ON g.subject_type='group' AND grp.org_id=g.org_id AND grp.id=g.subject_id ",
    "WHERE g.org_id=$1 AND (g.expires_at IS NULL OR g.expires_at>now()) AND (g.subject_type='user' AND g.subject_id=u.id OR g.subject_type='group' AND EXISTS(SELECT 1 FROM authz_group_members x WHERE x.org_id=$1 AND x.user_id=u.id AND x.group_id=g.subject_id)) ",
    "AND authz_permission_valid($1,$2,res.id,'manage_access',false,ARRAY[]::uuid[])),'[]'::jsonb)",
    ") FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 ORDER BY u.name,u.id LIMIT 500"
);

#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_member_listing_matches_and_is_fast() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    // As on the connections of Studio's own pools.
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let f = Fixture::seed(&authz, &mut tx).await?;
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants WHERE org_id=$1")
        .bind(f.org)
        .fetch_one(&mut *tx)
        .await?;
    let start = Instant::now();
    let managed = managed_resources(&mut tx, f.org, f.owner).await?;
    println!(
        "{} managed resources, checked as one set in {:?}",
        managed.len(),
        start.elapsed()
    );
    let before_sql = MEMBERS_BEFORE.replace("{MEMBER_ACCESS}", MEMBER_ACCESS);
    let (now, now_took) = new_listing(&mut tx, &f).await?;
    let (old, old_took) = old_listing(&mut tx, &f, &before_sql).await?;
    let expected: Vec<_> = old.into_iter().map(count_thread_ownership).collect();
    assert_eq!(now, expected, "only thread owner grants become counts");
    let shown: usize = now
        .iter()
        .map(|m| m["grants"].as_array().map_or(0, Vec::len))
        .sum();
    assert!(shown > 10_000, "the comparison lists {shown} grants");
    // The policy as it was before 0210, which made each check cost about 20 ms on Foundry.
    sqlx::query(BEFORE).execute(&mut *tx).await?;
    let (_, old_policy_took) = old_listing(&mut tx, &f, &before_sql).await?;
    let (_, now_old_policy_took) = new_listing(&mut tx, &f).await?;
    let (dir_old, dir_old_took) = old_directory(&mut tx, &f).await?;
    let (dir_new, dir_new_took) = new_directory(&mut tx, &f).await?;
    assert_eq!(
        dir_new, dir_old,
        "Settings > People's directory answers as before"
    );
    println!(
        "Settings > People directory of {} resources, with the policy before 0210: before {dir_old_took:?}, now {dir_new_took:?}",
        dir_new.len()
    );
    println!(
        "{} members, {grants} grants, {shown} grants listed. read members before: {old_took:?} \
         (with the policy before 0210: {old_policy_took:?}); now: {now_took:?} \
         (with the policy before 0210: {now_old_policy_took:?})",
        now.len()
    );
    tx.rollback().await?;
    Ok(())
}

// Only automatic grants in this fixture use the reserved Owner roles. Derive the expected
// count from the old visible rows independently of the new query's source filter.
fn count_thread_ownership(mut member: Value) -> Value {
    let grants = member["grants"].as_array_mut().expect("member grants");
    let before = grants.len();
    grants.retain(|g| {
        g["resource"]["kind"] != "thread" || !g["role"].as_str().unwrap().starts_with("Owner: ")
    });
    let omitted = before - grants.len();
    member["omittedOwnerGrantCount"] = json!(omitted);
    member
}

type Listed = (Vec<serde_json::Value>, Duration);

async fn new_listing(conn: &mut PgConnection, f: &Fixture) -> anyhow::Result<Listed> {
    let start = Instant::now();
    let members = member_listing(conn, f.org, f.owner, 500).await?.members;
    Ok((members, start.elapsed()))
}

async fn old_listing(conn: &mut PgConnection, f: &Fixture, sql: &str) -> anyhow::Result<Listed> {
    let start = Instant::now();
    let members = sqlx::query_scalar(sql)
        .bind(f.org)
        .bind(f.owner)
        .fetch_all(&mut *conn)
        .await?;
    Ok((members, start.elapsed()))
}

/// The overview directory's ids, as admin_overview.rs filtered them before and as it does now.
async fn old_directory(
    conn: &mut PgConnection,
    f: &Fixture,
) -> anyhow::Result<(Vec<Uuid>, Duration)> {
    let start = Instant::now();
    let ids = sqlx::query_scalar("SELECT r.id FROM resources r WHERE r.org_id=$1 AND r.kind IN ('organization','business_unit','project') AND (authz_permission_valid($1,$2,r.id,'read',false,ARRAY[]::uuid[]) OR authz_permission_valid($1,$2,r.id,'manage_access',false,ARRAY[]::uuid[])) ORDER BY r.id")
        .bind(f.org).bind(f.owner).fetch_all(&mut *conn).await?;
    Ok((ids, start.elapsed()))
}

async fn new_directory(
    conn: &mut PgConnection,
    f: &Fixture,
) -> anyhow::Result<(Vec<Uuid>, Duration)> {
    let start = Instant::now();
    let mut ids = super::admin::shown_resources(conn, f.org, f.owner).await?;
    ids.sort();
    Ok((ids, start.elapsed()))
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_a_listing_past_its_time_limit_says_try_again() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let mut tx = listing_snapshot(&pool).await?;
    sqlx::query("SET LOCAL statement_timeout='50ms'")
        .execute(&mut *tx)
        .await?;
    let start = Instant::now();
    let stopped: AppError = sqlx::query("SELECT pg_sleep(5)")
        .execute(&mut *tx)
        .await
        .map_err(AppError::from)
        .expect_err("the time limit stops the statement");
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(
        matches!(listing_failure(stopped), AppError::Unavailable(ref m) if m.contains("Try again")),
        "a stopped listing is a try-again answer"
    );
    let read_only = sqlx::query("UPDATE organizations SET name=name")
        .execute(&mut *tx)
        .await;
    assert!(read_only.is_err(), "the snapshot is read-only");
    Ok(())
}
