//! Real database regression smoke; rolls all fixtures back.
use super::*;
use std::time::{Duration, Instant};
#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL"]
async fn postgres_policy_smoke() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let owner = Uuid::new_v4();
    let member = Uuid::new_v4();
    let outsider = Uuid::new_v4();
    let org = Uuid::new_v4();
    for user in [owner, member, outsider] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Authorization smoke')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Authorization smoke',$2)")
        .bind(org)
        .bind(format!("smoke-{org}"))
        .execute(&mut *tx)
        .await?;
    for user in [owner, member] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    seed_roles(&mut tx, org).await?;
    authz.grant_owner_in_tx(&mut tx, org, org, owner).await?;
    let private = Uuid::new_v4();
    let doc = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'thread',true,$3),($4,$2,$1,'document',false,$3)").bind(private).bind(org).bind(owner).bind(doc).execute(&mut *tx).await?;
    assert!(
        matches!(
            authz.check_in_tx(&mut tx, owner, org, doc, "read").await,
            Err(AppError::Forbidden)
        ),
        "private blocks inherited owner allows"
    );
    authz
        .grant_owner_in_tx(&mut tx, org, private, owner)
        .await?;
    authz
        .grant_participant(&mut tx, org, private, owner, member, false)
        .await?;
    authz.check_in_tx(&mut tx, member, org, doc, "edit").await?;
    assert!(matches!(
        authz
            .check_in_tx(&mut tx, member, org, doc, "manage_access")
            .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        authz.check_in_tx(&mut tx, outsider, org, doc, "read").await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        authz
            .check_in_tx(&mut tx, member, Uuid::new_v4(), doc, "read")
            .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        authz
            .require_delegation_in_tx(&mut tx, member, org, doc, &["read".into()])
            .await,
        Err(AppError::Forbidden)
    ));
    let candidates = vec![org, private, doc];
    assert_eq!(
        authz
            .filter_visible_in_tx(&mut tx, member, org, candidates.clone(), "read")
            .await?,
        vec![private, doc]
    );
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(member).execute(&mut *tx).await?;
    assert!(
        matches!(
            authz.check_in_tx(&mut tx, member, org, doc, "read").await,
            Err(AppError::Forbidden)
        ),
        "ancestor deny crosses privacy break"
    );
    assert!(
        authz
            .filter_visible_in_tx(&mut tx, member, org, candidates, "read")
            .await?
            .is_empty()
    );
    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Readers')")
        .bind(group)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
        .bind(org)
        .bind(group)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND effect='deny'")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    authz
        .remove_participant_in_tx(&mut tx, org, private, member, owner)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'group',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(doc).bind(group).execute(&mut *tx).await?;
    authz.check_in_tx(&mut tx, member, org, doc, "read").await?;
    assert_eq!(
        authz
            .filter_visible_in_tx(&mut tx, member, org, vec![private, doc], "read")
            .await?,
        vec![doc]
    );
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(member).execute(&mut *tx).await?;
    sqlx::query("UPDATE resources SET parent_id=NULL WHERE id=$1")
        .bind(doc)
        .execute(&mut *tx)
        .await?;
    assert!(
        matches!(
            authz.check_in_tx(&mut tx, member, org, doc, "read").await,
            Err(AppError::Forbidden)
        ),
        "mandatory organization deny survives an orphan resource"
    );
    assert!(
        authz
            .filter_visible_in_tx(&mut tx, member, org, vec![doc], "read")
            .await?
            .is_empty()
    );
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND effect='deny'")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE resources SET parent_id=$2 WHERE id=$1")
        .bind(doc)
        .bind(private)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    assert!(matches!(
        authz.check_in_tx(&mut tx, member, org, doc, "read").await,
        Err(AppError::Forbidden)
    ));
    sqlx::query("SAVEPOINT cycle").execute(&mut *tx).await?;
    assert!(
        sqlx::query("UPDATE resources SET parent_id=$2 WHERE id=$1")
            .bind(private)
            .bind(doc)
            .execute(&mut *tx)
            .await
            .is_err(),
        "parent cycle rejected by database"
    );
    sqlx::query("ROLLBACK TO SAVEPOINT cycle")
        .execute(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "optional real PostgreSQL scale qualification; fixtures roll back"]
async fn postgres_policy_scale() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    // As on the connections of Studio's own pools.
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let org = Uuid::new_v4();
    let owner = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Scale fixture owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Scale fixture',$2)")
        .bind(org)
        .bind(format!("scale-{org}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    seed_roles(&mut tx, org).await?;
    sqlx::query("SET LOCAL session_replication_role=replica")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO users(id,name) SELECT md5($1 || ':user:' || i::text)::uuid,'Scale user ' || i FROM generate_series(1,10000) i").bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) SELECT $1,md5($2 || ':user:' || i::text)::uuid FROM generate_series(1,10000) i").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) SELECT md5($2 || ':resource:' || i::text)::uuid,$1,$1,'document',$3 FROM generate_series(1,1000000) i").bind(org).bind(org.to_string()).bind(owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT md5($2 || ':grant:' || i::text)::uuid,$1,md5($2 || ':resource:' || i::text)::uuid,'user',md5($2 || ':user:' || ((i-1)%10000+1)::text)::uuid,r.id,'allow' FROM generate_series(1,100000) i CROSS JOIN authz_roles r WHERE r.org_id=$1 AND r.name='Viewer'").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("SET LOCAL session_replication_role=origin")
        .execute(&mut *tx)
        .await?;
    // Fresh bulk fixtures need realistic planner statistics before timing.
    sqlx::query("ANALYZE users, memberships, resources, authz_grants, authz_roles, authz_groups, authz_group_members").execute(&mut *tx).await?;

    let ids = sqlx::query_scalar::<_, Uuid>(
        "SELECT md5($1 || ':resource:' || i::text)::uuid FROM generate_series(1,500) i",
    )
    .bind(org.to_string())
    .fetch_all(&mut *tx)
    .await?;
    let actor: Uuid = sqlx::query_scalar("SELECT md5($1 || ':user:1')::uuid")
        .bind(org.to_string())
        .fetch_one(&mut *tx)
        .await?;
    let start = std::time::Instant::now();
    authz
        .check_in_tx(&mut tx, actor, org, ids[0], "read")
        .await?;
    let point = start.elapsed();
    println!("Scale point check: {point:?}");
    let start = std::time::Instant::now();
    let filtered = authz
        .filter_visible_in_tx(&mut tx, actor, org, ids.clone(), "read")
        .await?;
    let batch = start.elapsed();
    assert_eq!(filtered, vec![ids[0]]);
    println!(
        "PostgreSQL authorization scale: 10,000 users / 1,000,000 resources / 100,000 grants; point={point:?}; 500-resource batch={batch:?}"
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_policy_owner_scale() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    // As on the connections of Studio's own pools.
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let owner = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner scale smoke')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = authz.personal_org_in_tx(&mut tx, owner).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Owner scale',$3)")
        .bind(project)
        .bind(org)
        .bind(format!("owner-scale-{project}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    // A newcomer with the owner's organization roles who has created one thread, and the
    // owner's first thread, both through the real grant path.
    let newcomer = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner scale newcomer')")
        .bind(newcomer)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(newcomer)
        .execute(&mut *tx)
        .await?;
    authz
        .internal_grant(&mut tx, org, org, newcomer, "Admin", "bootstrap", true)
        .await?;
    let (thread, first) = (Uuid::new_v4(), Uuid::new_v4());
    for (resource, creator) in [(thread, owner), (first, newcomer)] {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)").bind(resource).bind(org).bind(project).bind(creator).execute(&mut *tx).await?;
        authz
            .grant_owner_in_tx(&mut tx, org, resource, creator)
            .await?;
    }
    // Bulk rows skip per-row triggers, whose cached plans assume the tables are still small.
    sqlx::query("SET LOCAL session_replication_role=replica")
        .execute(&mut *tx)
        .await?;
    // The rest of the organization: 20,000 members with 5 documents each, each document
    // granted to its member.
    sqlx::query("INSERT INTO users(id,name) SELECT md5($1||':member:'||i)::uuid,'Owner scale member' FROM generate_series(1,20000) i").bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) SELECT $1,md5($2||':member:'||i)::uuid FROM generate_series(1,20000) i").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) SELECT md5($1||':document:'||i)::uuid,$2,$2,'document',md5($1||':member:'||(i%20000+1))::uuid FROM generate_series(1,100000) i").bind(org.to_string()).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT md5($1||':grant:'||i)::uuid,$2,md5($1||':document:'||i)::uuid,'user',md5($1||':member:'||(i%20000+1))::uuid,r.id,'allow' FROM generate_series(1,100000) i CROSS JOIN authz_roles r WHERE r.org_id=$2 AND r.name='Editor'").bind(org.to_string()).bind(org).execute(&mut *tx).await?;
    // Statistics are taken before the owner's grants grow, as when an owner creates work faster
    // than autovacuum analyzes it. They count the owner among the organization's ordinary
    // members, with a handful of grants each.
    sqlx::query(
        "ANALYZE users, memberships, resources, authz_grants, authz_grant_lineage, authz_roles",
    )
    .execute(&mut *tx)
    .await?;
    // The owner's first thread's grants and their lineage, copied onto 1,200 more threads: one
    // owner holding over 30,000 grants.
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) SELECT md5($1||':thread:'||i)::uuid,$2,$3,$3,'thread',$4 FROM generate_series(1,1200) i").bind(thread.to_string()).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source,expires_at) SELECT md5(g.id::text||':'||i)::uuid,g.org_id,md5($1||':thread:'||i)::uuid,g.subject_type,g.subject_id,g.role_id,g.effect,g.delegable,g.source,g.expires_at FROM authz_grants g CROSS JOIN generate_series(1,1200) i WHERE g.org_id=$2 AND g.resource_id=$3").bind(thread.to_string()).bind(org).bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions,require_delegable,require_manage_access) SELECT md5(l.grant_id::text||':'||i)::uuid,l.org_id,l.issuer_id,l.authority_resource_id,l.required_actions,l.require_delegable,l.require_manage_access FROM authz_grant_lineage l JOIN authz_grants g ON g.id=l.grant_id CROSS JOIN generate_series(1,1200) i WHERE g.org_id=$1 AND g.resource_id=$2").bind(org).bind(thread).execute(&mut *tx).await?;
    sqlx::query("SET LOCAL session_replication_role=origin")
        .execute(&mut *tx)
        .await?;
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2",
    )
    .bind(org)
    .bind(owner)
    .fetch_one(&mut *tx)
    .await?;
    assert!(grants > 30_000, "the owner holds {grants} grants");

    // With 0115's OFFSET 0 fences each grant lookup is an index lookup per ancestor, so a check
    // costs the owner about what it costs the newcomer. In the pre-0115 join form, under these
    // statistics, each check and each lineage check under it reads every grant the actor holds:
    // the owner's checks cost about 13 times the newcomer's. The bound sits between the two and
    // compares them in one database, so a slow machine slows both sides. The predicate is timed
    // over many calls in one statement: a round trip added to both sides of one call would pull
    // the ratio under the bound on a slow link to the database. An evaluation can't share a
    // statement (it makes four round trips), so its bound holds only up to about a millisecond
    // a round trip; the predicate reads the same `authz_scope_grants`, so it catches a lost
    // fence on any link, and is asserted first.
    // `authz_permission_expiry` isn't timed: it calls `authz_permission_valid` first, then reads
    // the same fenced `authz_scope_grants`, so a lost fence already shows in the predicate's
    // time; `postgres_policy_boundaries` checks its answer for every actor, resource and action.
    let (owner_evaluation, owner_predicate) =
        fastest_checks(&authz, &mut tx, owner, org, thread).await?;
    let (newcomer_evaluation, newcomer_predicate) =
        fastest_checks(&authz, &mut tx, newcomer, org, first).await?;
    println!(
        "Owner with {grants} grants: every action={owner_evaluation:?}, authz_permission_valid={owner_predicate:?}; newcomer: every action={newcomer_evaluation:?}, authz_permission_valid={newcomer_predicate:?}"
    );
    assert!(
        owner_predicate < newcomer_predicate * 6,
        "authz_permission_valid for an owner of {grants} grants took {owner_predicate:?}, against {newcomer_predicate:?} for a newcomer"
    );
    assert!(
        owner_evaluation < newcomer_evaluation * 6,
        "every action for an owner of {grants} grants took {owner_evaluation:?}, against {newcomer_evaluation:?} for a newcomer"
    );
    tx.rollback().await?;
    Ok(())
}

/// How many `authz_permission_valid` calls `fastest_checks` times in one statement, so the round
/// trip to the database is paid once and the time is the function's.
const PREDICATE_CALLS: u32 = 50;

/// The fastest of five runs, after one to warm the caches, of one evaluation of every action
/// on the resource and of the SQL predicate for `release` (per call, of `PREDICATE_CALLS` calls
/// in one statement), both of which the actor holds.
async fn fastest_checks(
    authz: &Authorization,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
    resource: Uuid,
) -> anyhow::Result<(Duration, Duration)> {
    let (mut evaluation, mut predicate) = (Duration::MAX, Duration::MAX);
    for run in 0..6 {
        let start = Instant::now();
        let allowed = authz
            .evaluate_all(conn, actor, org, resource, ACTIONS, false)
            .await?;
        let evaluated = start.elapsed();
        assert!(allowed[ACTIONS.iter().position(|a| *a == "release").unwrap()]);
        let start = Instant::now();
        let allowed: bool = sqlx::query_scalar(
            "SELECT bool_and(authz_permission_valid($1,$2,$3,'release',false,ARRAY[]::uuid[])) FROM generate_series(1,$4)",
        )
        .bind(org)
        .bind(actor)
        .bind(resource)
        .bind(PREDICATE_CALLS as i32)
        .fetch_one(&mut *conn)
        .await?;
        let checked = start.elapsed() / PREDICATE_CALLS;
        assert!(allowed, "the creator may release the thread");
        if run > 0 {
            evaluation = evaluation.min(evaluated);
            predicate = predicate.min(checked);
        }
    }
    Ok((evaluation, predicate))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; canonical policy and request scopes"]
async fn postgres_policy_boundaries() -> anyhow::Result<()> {
    studio_db::test_util::isolated("policy_boundaries", policy_boundaries).await
}

async fn policy_boundaries(pool: PgPool) -> anyhow::Result<()> {
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let org = Uuid::new_v4();
    let other_org = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let editor = Uuid::new_v4();
    let issuer = Uuid::new_v4();
    let recipient = Uuid::new_v4();
    let guest = Uuid::new_v4();
    for user in [owner, editor, issuer, recipient, guest] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Policy boundary smoke')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let subject = format!("policy-smoke:{issuer}");
    sqlx::query("UPDATE users SET google_subject=$2 WHERE id=$1")
        .bind(issuer)
        .bind(&subject)
        .execute(&mut *tx)
        .await?;
    for o in [org, other_org] {
        sqlx::query(
            "INSERT INTO organizations(id,name,slug) VALUES($1,'Policy boundary smoke',$2)",
        )
        .bind(o)
        .bind(format!("boundaries-{o}"))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)",
        )
        .bind(o)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        seed_roles(&mut tx, o).await?;
    }
    for user in [owner, editor, issuer, recipient, guest] {
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,$3)")
            .bind(org)
            .bind(user)
            .bind(if user == guest { "guest" } else { "member" })
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(other_org)
        .bind(issuer)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO browser_invitations(id,google_subject,org_id) VALUES($1,$2,$3)")
        .bind(Uuid::new_v4())
        .bind(&subject)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    authz.grant_owner_in_tx(&mut tx, org, org, owner).await?;
    authz
        .internal_grant(&mut tx, org, org, editor, "Editor", "explicit", false)
        .await?;
    authz
        .internal_grant(
            &mut tx, other_org, other_org, issuer, "Admin", "explicit", true,
        )
        .await?;
    assert!(
        matches!(
            authz
                .check_in_tx(&mut tx, issuer, other_org, other_org, "read")
                .await,
            Err(AppError::Forbidden)
        ),
        "invitation in one organization does not authorize another membership"
    );
    let private = Uuid::new_v4();
    let doc = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'thread',true,$3),($4,$2,$2,'document',false,$5)").bind(private).bind(org).bind(editor).bind(doc).bind(owner).execute(&mut *tx).await?;
    authz
        .grant_owner_in_tx(&mut tx, org, private, editor)
        .await?;
    authz
        .check_in_tx(&mut tx, editor, org, private, "edit")
        .await?;
    for action in ["execute", "release", "approve", "delegate", "manage_access"] {
        assert!(
            matches!(
                authz
                    .check_in_tx(&mut tx, editor, org, private, action)
                    .await,
                Err(AppError::Forbidden)
            ),
            "create/edit never mints {action}"
        );
    }
    let authority = Uuid::new_v4();
    let expiry = chrono::Utc::now() + chrono::Duration::minutes(1);
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,expires_at) SELECT $1,$2,$2,'user',$3,id,'allow',true,$4 FROM authz_roles WHERE org_id=$2 AND name='Admin'").bind(authority).bind(org).bind(issuer).bind(expiry).execute(&mut *tx).await?;
    let delegated = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(delegated).bind(org).bind(doc).bind(recipient).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$4,ARRAY['read','delegate'])").bind(delegated).bind(org).bind(issuer).bind(doc).execute(&mut *tx).await?;
    authz
        .check_in_tx(&mut tx, recipient, org, doc, "read")
        .await?;
    let ceiling: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT authz_grant_expiry($1,'read',ARRAY[]::uuid[])")
            .bind(delegated)
            .fetch_one(&mut *tx)
            .await?;
    assert!(
        (ceiling - expiry).num_milliseconds().abs() < 10,
        "child authority expires with its source"
    );
    sqlx::query(
        "UPDATE browser_invitations SET revoked_at=now() WHERE google_subject=$1 AND org_id=$2",
    )
    .bind(&subject)
    .bind(org)
    .execute(&mut *tx)
    .await?;
    assert!(
        matches!(
            authz
                .check_in_tx(&mut tx, recipient, org, doc, "read")
                .await,
            Err(AppError::Forbidden)
        ),
        "issuer invitation revocation invalidates delegation"
    );
    sqlx::query(
        "UPDATE browser_invitations SET revoked_at=NULL WHERE google_subject=$1 AND org_id=$2",
    )
    .bind(&subject)
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(authority)
        .execute(&mut *tx)
        .await?;
    assert!(
        matches!(
            authz
                .check_in_tx(&mut tx, recipient, org, doc, "read")
                .await,
            Err(AppError::Forbidden)
        ),
        "source revocation invalidates delegation"
    );
    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Delegation authority')")
        .bind(group)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
        .bind(org)
        .bind(group)
        .bind(issuer)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) SELECT $1,$2,$2,'group',$3,id,'allow',true FROM authz_roles WHERE org_id=$2 AND name='Admin'").bind(Uuid::new_v4()).bind(org).bind(group).execute(&mut *tx).await?;
    authz
        .check_in_tx(&mut tx, recipient, org, doc, "read")
        .await?;
    sqlx::query("DELETE FROM authz_group_members WHERE org_id=$1 AND group_id=$2 AND user_id=$3")
        .bind(org)
        .bind(group)
        .bind(issuer)
        .execute(&mut *tx)
        .await?;
    assert!(
        matches!(
            authz
                .check_in_tx(&mut tx, recipient, org, doc, "read")
                .await,
            Err(AppError::Forbidden)
        ),
        "group membership revocation invalidates dependent delegation"
    );
    for (subject, delegator) in [(issuer, recipient), (recipient, issuer)] {
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) SELECT $1,$2,$2,'user',$3,id,'allow',true FROM authz_roles WHERE org_id=$2 AND name='Admin'").bind(grant).bind(org).bind(subject).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$2,ARRAY['read','delegate'])").bind(grant).bind(org).bind(delegator).execute(&mut *tx).await?;
    }
    assert!(
        matches!(
            authz
                .check_in_tx(&mut tx, recipient, org, org, "read")
                .await,
            Err(AppError::Forbidden)
        ),
        "mutual grants cannot preserve authority after their original source is revoked"
    );
    authz
        .internal_grant(&mut tx, org, org, guest, "Admin", "explicit", true)
        .await?;
    assert!(
        matches!(
            authz.check_in_tx(&mut tx, guest, org, org, "read").await,
            Err(AppError::Forbidden)
        ),
        "guest cannot browse organization via broad grant"
    );
    authz
        .internal_grant(&mut tx, org, private, guest, "Viewer", "explicit", false)
        .await?;
    authz
        .check_in_tx(&mut tx, guest, org, private, "read")
        .await?;
    assert!(matches!(
        authz
            .check_in_tx(&mut tx, guest, org, private, "execute")
            .await,
        Err(AppError::Forbidden)
    ));
    // One evaluation of many actions decides each exactly as its own check would, across
    // owners, guests, delegated lineage, a deny, a live group grant, an expired and an
    // expiring grant, a private subtree and every scope view; each view's batch filter agrees
    // too. An unscoped view also agrees with the canonical SQL predicate, and its expiry is
    // `now()` exactly when the check denies. Otherwise the issuer's own read lasts through a
    // standing, non-delegable Viewer grant; every other authority the issuer and recipient
    // hold ends with the issuer's expiring grant, and everyone else's never ends.
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(doc).bind(editor).execute(&mut *tx).await?;
    let reviewers = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Matrix reviewers')")
        .bind(reviewers)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for user in [editor, guest] {
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org)
            .bind(reviewers)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'group',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Reviewer'").bind(Uuid::new_v4()).bind(org).bind(doc).bind(reviewers).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,expires_at) SELECT $1,$2,$2,'user',$3,id,'allow',now()-interval '1 minute' FROM authz_roles WHERE org_id=$2 AND name='Release manager'").bind(Uuid::new_v4()).bind(org).bind(editor).execute(&mut *tx).await?;
    let ends = chrono::Utc::now() + chrono::Duration::minutes(5);
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,expires_at,source) SELECT $1,$2,$2,'user',$3,id,'allow',true,$4,'expiring' FROM authz_roles WHERE org_id=$2 AND name='Admin'").bind(Uuid::new_v4()).bind(org).bind(issuer).bind(ends).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(issuer).execute(&mut *tx).await?;
    let views = [
        authz.clone(),
        authz.within_resource(org, private),
        authz
            .within_resource(org, private)
            .within_approved_read_sources(org, vec![(doc, 1)])?,
        authz.within_project(org, private, Uuid::new_v4()),
    ];
    let resources = [org, other_org, private, doc];
    for (index, view) in views.iter().enumerate() {
        for actor in [owner, editor, issuer, recipient, guest] {
            for resource in resources {
                for delegation in [false, true] {
                    let batch = view
                        .evaluate_all(&mut tx, actor, org, resource, ACTIONS, delegation)
                        .await?;
                    for (action, allowed) in ACTIONS.iter().zip(batch) {
                        let single = view
                            .evaluate(&mut tx, actor, org, resource, action, delegation)
                            .await
                            .is_ok();
                        assert_eq!(
                            allowed, single,
                            "{action} on {resource} for {actor}, delegation {delegation}"
                        );
                        if index == 0 {
                            let canonical: bool = sqlx::query_scalar(
                                "SELECT authz_permission_valid($1,$2,$3,$4,$5,ARRAY[]::uuid[])",
                            )
                            .bind(org)
                            .bind(actor)
                            .bind(resource)
                            .bind(action)
                            .bind(delegation)
                            .fetch_one(&mut *tx)
                            .await?;
                            assert_eq!(
                                allowed, canonical,
                                "{action} on {resource} for {actor}, delegation {delegation}, against the SQL predicate"
                            );
                            let expiry: String = sqlx::query_scalar("SELECT CASE WHEN e=now() THEN 'now' WHEN e='infinity' THEN 'never' WHEN e=$6 THEN 'with the expiring grant' ELSE e::text END FROM authz_permission_expiry($1,$2,$3,$4,$5,ARRAY[]::uuid[]) e").bind(org).bind(actor).bind(resource).bind(action).bind(delegation).bind(ends).fetch_one(&mut *tx).await?;
                            let expected = if !allowed {
                                "now"
                            } else if actor == issuer && *action == "read" && !delegation {
                                "never"
                            } else if [issuer, recipient].contains(&actor) {
                                "with the expiring grant"
                            } else {
                                "never"
                            };
                            assert_eq!(
                                expiry, expected,
                                "expiry of {action} on {resource} for {actor}, delegation {delegation}"
                            );
                        }
                    }
                }
            }
            for action in ACTIONS {
                let mut expected = Vec::new();
                for resource in resources {
                    if view
                        .evaluate(&mut tx, actor, org, resource, action, false)
                        .await
                        .is_ok()
                    {
                        expected.push(resource);
                    }
                }
                assert_eq!(
                    view.filter_visible_in_tx(&mut tx, actor, org, resources.to_vec(), action)
                        .await?,
                    expected,
                    "{action} for {actor}, batch filter of view {index}"
                );
            }
        }
    }
    // Respondent batches transpose the resource filter without widening request scopes.
    // Preserve input order and duplicates, including read-only approved source exceptions.
    let actors = vec![guest, recipient, owner, editor, issuer, guest];
    for (index, view) in views.iter().enumerate() {
        for resource in resources {
            for action in ["read", "comment"] {
                let mut expected = Vec::new();
                for actor in &actors {
                    if view
                        .evaluate(&mut tx, *actor, org, resource, action, false)
                        .await
                        .is_ok()
                    {
                        expected.push(*actor);
                    }
                }
                assert_eq!(
                    view.filter_actors_in_tx(&mut tx, org, resource, actors.clone(), action)
                        .await?,
                    expected,
                    "{action} audience on {resource}, view {index}"
                );
            }
        }
    }
    // A created resource's owner grants follow the creator's single decisions on its parent.
    for creator in [owner, editor, issuer, recipient, guest] {
        for parent in [private, doc] {
            let mut expected = std::collections::BTreeSet::new();
            let delegate = authz
                .evaluate(&mut tx, creator, org, parent, "delegate", true)
                .await
                .is_ok();
            for action in ACTIONS.iter().filter(|a| **a != "manage_org") {
                let role = format!("Owner: {action}");
                if ["read", "comment", "edit", "create"].contains(action) {
                    expected.insert((role.clone(), false, "owner_authored".to_owned()));
                } else if authz
                    .evaluate(&mut tx, creator, org, parent, action, false)
                    .await
                    .is_ok()
                {
                    expected.insert((role.clone(), false, "owner_cap".to_owned()));
                }
                if delegate
                    && authz
                        .evaluate(&mut tx, creator, org, parent, action, true)
                        .await
                        .is_ok()
                {
                    expected.insert((role, true, "owner_delegate".to_owned()));
                }
            }
            let child = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,'document',$4)").bind(child).bind(org).bind(parent).bind(creator).execute(&mut *tx).await?;
            authz
                .grant_owner_in_tx(&mut tx, org, child, creator)
                .await?;
            let granted: std::collections::BTreeSet<(String, bool, String)> = sqlx::query_as("SELECT r.name,g.delegable,g.source FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.org_id=$1 AND g.resource_id=$2").bind(org).bind(child).fetch_all(&mut *tx).await?.into_iter().collect();
            assert_eq!(
                granted, expected,
                "owner grants for {creator} under {parent}"
            );
        }
    }
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires PostgreSQL; fixtures roll back"]
async fn postgres_role_expansion_ceiling() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let org = Uuid::new_v4();
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let role = Uuid::new_v4();
    for user in [alice, bob] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Role expansion smoke')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Role expansion smoke',$2)")
        .bind(org)
        .bind(format!("role-expansion-{org}"))
        .execute(&mut *tx)
        .await?;
    for user in [alice, bob] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(alice)
        .execute(&mut *tx)
        .await?;
    seed_roles(&mut tx, org).await?;
    authz.grant_owner_in_tx(&mut tx, org, org, alice).await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Delegated reader',ARRAY['read'])").bind(role).bind(org).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')").bind(grant).bind(org).bind(bob).bind(role).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$2,ARRAY['read','delegate'])").bind(grant).bind(org).bind(alice).execute(&mut *tx).await?;
    authz.check_in_tx(&mut tx, bob, org, org, "read").await?;
    let old = vec!["read".to_owned()];
    let expanded = vec!["read".to_owned(), "execute".to_owned()];
    assert!(matches!(
        admin_policy::ensure_role_change_in_tx(&mut tx, org, role, &old, &expanded).await,
        Err(AppError::Conflict(_))
    ));
    let actual: Vec<String> = sqlx::query_scalar("SELECT actions FROM authz_roles WHERE id=$1")
        .bind(role)
        .fetch_one(&mut *tx)
        .await?;
    assert_eq!(actual, old);
    assert!(matches!(
        authz.check_in_tx(&mut tx, bob, org, org, "execute").await,
        Err(AppError::Forbidden)
    ));
    admin_policy::ensure_role_change_in_tx(&mut tx, org, role, &old, &old).await?;
    // Unassigned roles can expand; new grants will bind the full action ceiling.
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(grant)
        .execute(&mut *tx)
        .await?;
    admin_policy::ensure_role_change_in_tx(&mut tx, org, role, &old, &expanded).await?;
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL"]
async fn postgres_org_admin_assigns_roles_smoke() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let (owner, admin, org, private) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for user in [owner, admin] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Admin smoke')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Admin smoke',$2)")
        .bind(org)
        .bind(format!("smoke-{org}"))
        .execute(&mut *tx)
        .await?;
    for user in [owner, admin] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'thread',true,$3)").bind(private).bind(org).bind(owner).execute(&mut *tx).await?;
    seed_roles(&mut tx, org).await?;
    // A later administrator: the Admin tier, not delegable (as role sync and the Access page grant it).
    authz
        .internal_grant(&mut tx, org, org, admin, "Admin", "smoke", false)
        .await?;
    let every_role: Vec<String> = ACTIONS
        .iter()
        .filter(|a| **a != "manage_org")
        .map(|a| a.to_string())
        .collect();
    authz
        .require_delegation_in_tx(&mut tx, admin, org, org, &every_role)
        .await?;
    let ceiling: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar("SELECT CASE WHEN c='infinity'::timestamptz THEN NULL ELSE c END FROM authz_permission_expiry($1,$2,$1,'read',true,ARRAY[]::uuid[]) c").bind(org).bind(admin).fetch_one(&mut *tx).await?;
    assert_eq!(
        ceiling, None,
        "admin-issued grants must not expire at issue time"
    );
    authz
        .check_in_tx(&mut tx, admin, org, org, "read")
        .await
        .expect("the Admin tier holds every action, including read");
    authz
        .require_delegation_in_tx(&mut tx, admin, org, org, &["manage_org".into()])
        .await
        .expect("an Admin tier holder delegates manage_org without a delegable grant");
    assert!(
        matches!(
            authz
                .require_delegation_in_tx(&mut tx, admin, org, private, &["read".into()])
                .await,
            Err(AppError::Forbidden)
        ),
        "private resources block admin authority"
    );
    tx.rollback().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; literal built-in role definitions"]
async fn postgres_builtin_role_definitions() -> anyhow::Result<()> {
    studio_db::test_util::isolated("builtin_role_definitions", builtin_role_definitions).await
}

async fn builtin_role_definitions(pool: PgPool) -> anyhow::Result<()> {
    // This product oracle is literal, independent of ACTIONS and the seeded action arrays.
    const ACTIONS_TO_CHECK: [&str; 14] = [
        "read",
        "create",
        "comment",
        "edit",
        "review",
        "approve",
        "execute",
        "release",
        "git_read",
        "git_write",
        "git_merge",
        "manage_access",
        "manage_org",
        "delegate",
    ];
    const ROLES: [(&str, &[&str]); 9] = [
        (
            "Admin",
            &[
                "read",
                "create",
                "comment",
                "edit",
                "review",
                "approve",
                "execute",
                "release",
                "git_read",
                "git_write",
                "git_merge",
                "manage_access",
                "manage_org",
                "delegate",
            ],
        ),
        (
            "Contributor",
            &[
                "read",
                "create",
                "comment",
                "edit",
                "review",
                "approve",
                "execute",
                "release",
                "git_read",
                "git_write",
                "git_merge",
            ],
        ),
        ("Read only", &["read", "comment", "git_read"]),
        ("Viewer", &["read"]),
        ("Commenter", &["read", "comment"]),
        ("Editor", &["read", "comment", "edit", "create"]),
        ("Reviewer", &["read", "comment", "review", "approve"]),
        ("Executor", &["read", "execute"]),
        ("Release manager", &["read", "release"]),
    ];
    const OWNER_ROLES: [(&str, &[&str]); 13] = [
        ("Owner: read", &["read"]),
        ("Owner: create", &["create"]),
        ("Owner: comment", &["comment"]),
        ("Owner: edit", &["edit"]),
        ("Owner: review", &["review"]),
        ("Owner: approve", &["approve"]),
        ("Owner: execute", &["execute"]),
        ("Owner: release", &["release"]),
        ("Owner: git_read", &["git_read"]),
        ("Owner: git_write", &["git_write"]),
        ("Owner: git_merge", &["git_merge"]),
        ("Owner: manage_access", &["manage_access"]),
        ("Owner: delegate", &["delegate"]),
    ];

    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let org = Uuid::new_v4();
    let project = Uuid::new_v4();
    let child = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let private = Uuid::new_v4();
    let creator = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Role definition fixture creator')")
        .bind(creator)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Role definitions',$2)")
        .bind(org)
        .bind(format!("role-definitions-{org}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(creator)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'project',$3)",
    )
    .bind(project)
    .bind(org)
    .bind(creator)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Role definitions',$3)")
        .bind(project)
        .bind(org)
        .bind(format!("role-definitions-{project}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$3,'thread',$4)",
    )
    .bind(child)
    .bind(org)
    .bind(project)
    .bind(creator)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'project',$3)",
    )
    .bind(sibling)
    .bind(org)
    .bind(creator)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sibling role definitions',$3)",
    )
    .bind(sibling)
    .bind(org)
    .bind(format!("role-definitions-{sibling}"))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,'thread',true,$4)",
    )
    .bind(private)
    .bind(org)
    .bind(project)
    .bind(creator)
    .execute(&mut *tx)
    .await?;
    seed_roles(&mut tx, org).await?;
    let stored_admin_actions: Vec<String> = sqlx::query_scalar(
        "SELECT actions FROM authz_roles WHERE org_id=$1 AND name='Admin' AND builtin AND tier=3",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(
        stored_admin_actions,
        ACTIONS_TO_CHECK.map(String::from).to_vec(),
        "the Admin tier stores every action"
    );
    let mut actors = Vec::with_capacity(ROLES.len() + ROLES.len() - 1);
    for (role, allowed_actions) in ROLES {
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,active) VALUES($1,$2,true)")
            .bind(actor)
            .bind(role)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,'member',true)",
        )
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        authz
            .internal_grant(&mut tx, org, org, actor, role, "explicit", false)
            .await?;
        let grants: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_id=$2",
        )
        .bind(org)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(
            grants, 1,
            "{role}/organization-root grant on organization {org} must hold only its single seeded role"
        );
        actors.push((role, allowed_actions, actor, "organization-root", org));
    }
    for &(role, allowed_actions) in &ROLES[1..] {
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,active) VALUES($1,$2,true)")
            .bind(actor)
            .bind(role)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,'member',true)",
        )
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        authz
            .internal_grant(&mut tx, org, project, actor, role, "explicit", false)
            .await?;
        let grants: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_id=$2",
        )
        .bind(org)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        assert_eq!(
            grants, 1,
            "{role}/project-local grant on project {project} must hold only its single seeded role"
        );
        actors.push((role, allowed_actions, actor, "project-local", project));
    }
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,'member',true)")
        .bind(org)
        .bind(creator)
        .execute(&mut *tx)
        .await?;
    authz
        .grant_owner_in_tx(&mut tx, org, child, creator)
        .await?;
    let owner_role_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM authz_roles WHERE org_id=$1 AND name LIKE 'Owner: %'",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(owner_role_count, 13, "only the thirteen owner roles exist");
    for (role, allowed_actions) in OWNER_ROLES {
        let (stored_actions, builtin): (Vec<String>, bool) =
            sqlx::query_as("SELECT actions,builtin FROM authz_roles WHERE org_id=$1 AND name=$2")
                .bind(org)
                .bind(role)
                .fetch_one(&mut *tx)
                .await?;
        assert!(builtin, "{role} must be a built-in role");
        for action in ACTIONS_TO_CHECK {
            assert_eq!(
                stored_actions.iter().any(|stored| stored == action),
                allowed_actions.contains(&action),
                "{role}/{action}: stored owner action must match its literal definition"
            );
        }
        assert_eq!(
            stored_actions, allowed_actions,
            "{role} must store exactly its singleton action"
        );
    }
    tx.commit().await?;
    let admin = actors[0].2;
    let admin_boundaries = [
        ("manage_access", "organization", org, true),
        ("delegate", "organization", org, true),
        ("manage_access", "private child", private, false),
        ("delegate", "private child", private, false),
        ("read", "private child", private, false),
    ];

    // Collect every mismatch so an early discrepancy cannot hide the remaining cells.
    let mut mismatches = Vec::new();
    let mut root_mismatches = 0;
    for (role, allowed_actions, actor, grant_scope, grant_resource) in actors {
        let root_pass = grant_scope == "organization-root";
        let baseline = ACTIONS_TO_CHECK.into_iter().flat_map(|action| {
            let (target_scope, resource) = if root_pass && action == "manage_org" {
                ("organization", org)
            } else {
                ("project", project)
            };
            let expected = allowed_actions.contains(&action);
            [
                (action, target_scope, resource, expected),
                (action, "child", child, expected),
                (action, "sibling", sibling, false),
            ]
            .into_iter()
            .take(if root_pass { 1 } else { 3 })
        });
        let boundaries = if root_pass && role == "Admin" {
            admin_boundaries.as_slice()
        } else {
            &[]
        };
        for (action, target_scope, resource, expected) in baseline.chain(boundaries.iter().copied())
        {
            let point = match authz.check(actor, org, resource, action).await {
                Ok(()) => true,
                Err(AppError::Forbidden) => false,
                Err(error) => {
                    anyhow::bail!(
                        "{role}/{action}/Rust point check: {grant_scope} grant on {grant_resource}, target {target_scope} {resource}: unexpected error: {error}"
                    );
                }
            };
            let predicate: bool = sqlx::query_scalar(
                "SELECT authz_permission_valid($1,$2,$3,$4,false,ARRAY[]::uuid[])",
            )
            .bind(org)
            .bind(actor)
            .bind(resource)
            .bind(action)
            .fetch_one(&pool)
            .await
            .map_err(|error| {
                anyhow::anyhow!("{role}/{action}/SQL authz_permission_valid: {grant_scope} grant on {grant_resource}, target {target_scope} {resource}: {error}")
            })?;
            for (entry, actual) in [
                ("Rust point check", point),
                ("SQL authz_permission_valid", predicate),
            ] {
                if actual != expected {
                    mismatches.push(format!(
                        "{role}/{action}/{entry}: {grant_scope} grant on {grant_resource}, target {target_scope} {resource}: expected {expected}, got {actual}"
                    ));
                    if root_pass {
                        root_mismatches += 1;
                    }
                }
            }
        }
    }
    let mut tx = pool.begin().await?;
    for (resource, target_scope, action, expected, wording) in [
        (
            org,
            "organization",
            "manage_org",
            true,
            "an Admin tier holder delegates manage_org",
        ),
        (
            private,
            "private child",
            "read",
            false,
            "private resources block admin authority",
        ),
    ] {
        let rust = authz
            .require_delegation_in_tx(&mut tx, admin, org, resource, &[action.into()])
            .await;
        let rust = match rust {
            Ok(()) => true,
            Err(AppError::Forbidden) => false,
            Err(error) => {
                anyhow::bail!(
                    "Admin/{action}/Rust delegation: organization-root grant on {org}, target {target_scope} {resource}: {error}"
                );
            }
        };
        let sql: bool =
            sqlx::query_scalar("SELECT authz_permission_valid($1,$2,$3,$4,true,ARRAY[]::uuid[])")
                .bind(org)
                .bind(admin)
                .bind(resource)
                .bind(action)
                .fetch_one(&mut *tx)
                .await
                .map_err(|error| {
                    anyhow::anyhow!("Admin/{action}/SQL authz_permission_valid delegation: organization-root grant on {org}, target {target_scope} {resource}: {error}")
                })?;
        for (entry, actual) in [
            ("Rust require_delegation_in_tx", rust),
            ("SQL authz_permission_valid delegation", sql),
        ] {
            if actual != expected {
                mismatches.push(format!(
                    "Admin/{action}/{entry}: organization-root grant on {org}, target {target_scope} {resource}: {wording}: expected {expected}, got {actual}"
                ));
                root_mismatches += 1;
            }
        }
    }
    tx.rollback().await?;
    assert!(
        mismatches.is_empty(),
        "built-in role definition mismatches (126 organization-root baseline cells + 7 administrator boundaries, 336 project-local cells per entry point; organization-root mismatches: {root_mismatches}; project-local mismatches: {}):\n{}",
        mismatches.len() - root_mismatches,
        mismatches.join("\n")
    );
    Ok(())
}

/// The roles these smoke tests grant: the three tiers and the narrow test roles.
async fn seed_roles(conn: &mut PgConnection, org: Uuid) -> AppResult<()> {
    tiers::seed_tier_roles_in_tx(conn, org).await?;
    test_roles::seed_test_roles(conn, org).await
}

/// Owner grants on a record its own transaction created leave the access-rule revision where
/// it is (decision 5915c1e7); on an existing record they still move it. Both are audited.
#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_owner_grants_on_a_new_record_keep_the_revision() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let (owner, org) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Revision smoke')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Revision smoke',$2)")
        .bind(org)
        .bind(format!("smoke-{org}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(org)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    seed_roles(&mut tx, org).await?;
    authz.grant_owner_in_tx(&mut tx, org, org, owner).await?;
    let audited = "SELECT count(*) FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action IN ('access.grant','access.owner_cap')";

    let fresh = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(fresh)
    .bind(org)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    let before = auth_revision(&mut tx, org).await?;
    authz.grant_owner_in_tx(&mut tx, org, fresh, owner).await?;
    assert_eq!(
        auth_revision(&mut tx, org).await?,
        before,
        "a new record's owner grants keep the revision"
    );
    let events: i64 = sqlx::query_scalar(audited)
        .bind(org)
        .bind(fresh)
        .fetch_one(&mut *tx)
        .await?;
    assert!(events > 0, "a new record's owner grants are still audited");
    authz
        .check_in_tx(&mut tx, owner, org, fresh, "edit")
        .await?;

    // A record that existed before this transaction: created earlier.
    let existing = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id,created_at) VALUES($1,$2,$2,'thread',$3,now()-interval '1 day')")
        .bind(existing)
        .bind(org)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let before = auth_revision(&mut tx, org).await?;
    authz
        .grant_owner_in_tx(&mut tx, org, existing, owner)
        .await?;
    assert!(
        auth_revision(&mut tx, org).await? > before,
        "an existing record's owner grants move the revision"
    );
    tx.rollback().await?;
    Ok(())
}

async fn auth_revision(conn: &mut PgConnection, org: Uuid) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(&mut *conn)
            .await?,
    )
}
