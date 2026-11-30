//! `authz_permitted_resources` and the short-circuiting `authz_permission_valid` of migration 0210
//! against the policy before it, on an organization the size of Foundry's on 2026-11-26 (about
//! 700 threads and 30,000 grants); fixtures roll back.
use super::*;
use std::time::{Duration, Instant};

/// Actions whose answers are compared: plain, tier-only, admin-root and guest-limited ones.
const COMPARED: [&str; 6] = [
    "read",
    "edit",
    "approve",
    "release",
    "manage_access",
    "delegate",
];

/// Threads in the fixture, as on Foundry.
const THREADS: i32 = 700;

#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_listing_matches_policy() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let f = Fixture::seed(&authz, &mut tx).await?;
    let resources: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM resources WHERE org_id=$1")
        .bind(f.org)
        .fetch_all(&mut *tx)
        .await?;
    let threads = f.thread_ids(&mut tx).await?;
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants WHERE org_id=$1")
        .bind(f.org)
        .fetch_one(&mut *tx)
        .await?;
    assert!(grants > 25_000, "the fixture holds {grants} grants");

    // Every actor, every resource of the organization and every compared action, answered by
    // the set function and by the single check as this migration leaves it...
    let mut answers = std::collections::HashMap::new();
    let mut delegable = std::collections::HashMap::new();
    let mut differing = Vec::new();
    for (name, actor) in f.actors() {
        for action in COMPARED {
            let set = set_ids(&mut tx, f.org, actor, &resources, action).await?;
            if per_row_ids(&mut tx, f.org, actor, &resources, action).await? != set {
                differing.push(format!("{name} {action}: single check"));
            }
            answers.insert((name, action), set);
            delegable.insert(
                (name, action),
                delegable_ids(&mut tx, f.org, actor, &resources, action).await?,
            );
        }
    }
    let mut now = Vec::new();
    for (name, actor) in f.actors() {
        now.push((
            name,
            fastest(&mut tx, f.org, actor, &threads, Filter::Set).await?,
        ));
    }
    let owner_row_now = fastest(&mut tx, f.org, f.owner, &threads, Filter::PerRow).await?;
    // ...and by the single check as it was before it.
    sqlx::query(BEFORE).execute(&mut *tx).await?;
    for (name, actor) in f.actors() {
        for action in COMPARED {
            if per_row_ids(&mut tx, f.org, actor, &resources, action).await?
                != answers[&(name, action)]
            {
                differing.push(format!("{name} {action}: the policy before"));
            }
            if delegable_ids(&mut tx, f.org, actor, &resources, action).await?
                != delegable[&(name, action)]
            {
                differing.push(format!("{name} {action}: delegation before"));
            }
        }
    }
    assert!(differing.is_empty(), "answers differ: {differing:#?}");
    let mut owner_times = None;
    for (name, set) in now {
        let actor = f.actors().into_iter().find(|(n, _)| *n == name).unwrap().1;
        let before = fastest(&mut tx, f.org, actor, &threads, Filter::PerRow).await?;
        println!("{name}: thread list before={before:?} set={set:?}");
        if name == "owner" {
            owner_times = Some((before, set));
        }
    }

    // The cases the fixture exists for gave the answers they should, so the comparison was not
    // vacuous.
    let reads = |name| {
        answers[&(name, "read")]
            .iter()
            .filter(|id| threads.contains(id))
            .count()
    };
    assert_eq!(reads("owner"), threads.len());
    assert_eq!(reads("outsider"), 0);
    assert_eq!(reads("stale share"), 0, "a share whose issuer left is void");
    assert_eq!(reads("expired"), 0, "an expired grant gives nothing");
    assert_eq!(reads("guest"), 10, "a guest reads only shared threads");
    assert_eq!(reads("shared"), 40);
    // Private threads block every grant above them.
    let open = threads.len() - threads.len() / 10;
    assert_eq!(reads("member"), open);
    assert_eq!(reads("grouped"), open);
    assert_eq!(reads("shadowed"), open);
    assert!(reads("denied") < open - open / 4, "denials hide threads");
    assert!(
        delegable[&("owner", "read")].len() > threads.len(),
        "the owner may delegate on every thread"
    );
    assert!(delegable[&("member", "read")].is_empty());

    // The owner's thread list, whose grants carry lineage two levels up, costs a fraction of
    // what it did. Both sides run in one database, so a slow machine slows both.
    let (before, set) = owner_times.expect("the owner is an actor");
    println!(
        "{} threads, {grants} grants, the owner's thread list: before={before:?}, single checks now={owner_row_now:?}, set={set:?}",
        threads.len()
    );
    assert!(
        set * 5 < before,
        "the set took {set:?} against {before:?} before"
    );
    assert!(
        owner_row_now * 2 < before,
        "single checks took {owner_row_now:?} against {before:?} before"
    );
    tx.rollback().await?;
    Ok(())
}

/// `authz_permission_valid` as migration 0156 defined it, before 0210.
pub(super) const BEFORE: &str = r#"CREATE OR REPLACE FUNCTION authz_permission_valid(org uuid, actor uuid, resource uuid, action text, delegation boolean, visited uuid[]) RETURNS boolean
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE kind_value TEXT; guest BOOLEAN; allowed BOOLEAN := FALSE; candidate RECORD; admin_root BOOLEAN := authz_org_admin_implies(action,delegation);
BEGIN
 IF NOT authz_member_valid(org,actor) OR cardinality(visited)>32 THEN RETURN FALSE; END IF;
 SELECT kind INTO kind_value FROM resources WHERE org_id=org AND id=resource;
 IF kind_value IS NULL OR (action='manage_org' AND kind_value<>'organization') THEN RETURN FALSE; END IF;
 SELECT m.kind='guest' INTO guest FROM memberships m WHERE m.org_id=org AND m.user_id=actor;
 IF guest AND (kind_value IN ('organization','business_unit','project') OR action NOT IN ('read','comment','edit','create','review','approve')) THEN RETURN FALSE; END IF;
 FOR candidate IN
 SELECT c.id,c.effect,c.delegable,c.blocked,c.overflow,
  CASE WHEN action=ANY(c.actions) THEN action ELSE 'manage_org' END AS checked_action,
  NOT action=ANY(c.actions) AS via_admin
 FROM authz_scope_grants(org,actor,resource,visited) c
 WHERE c.overflow OR ((action=ANY(c.actions) OR (admin_root AND c.resource_id=org AND c.effect='allow' AND 'manage_org'=ANY(c.actions))) AND (c.expires_at IS NULL OR c.expires_at>now()))
 LOOP
  IF candidate.overflow THEN RETURN FALSE; END IF;
  IF authz_grant_valid(candidate.id,candidate.checked_action,visited) THEN
   IF candidate.effect='deny' THEN RETURN FALSE; END IF;
   IF NOT candidate.blocked AND (NOT delegation OR candidate.delegable OR candidate.via_admin) THEN allowed:=TRUE; END IF;
  END IF;
 END LOOP;
 RETURN allowed;
END $$;"#;

pub(super) struct Fixture {
    pub(super) org: Uuid,
    pub(super) owner: Uuid,
    member: Uuid,
    guest: Uuid,
    denied: Uuid,
    grouped: Uuid,
    shadowed: Uuid,
    shared: Uuid,
    stale_share: Uuid,
    expired: Uuid,
    outsider: Uuid,
}

impl Fixture {
    fn actors(&self) -> [(&'static str, Uuid); 10] {
        [
            ("owner", self.owner),
            ("member", self.member),
            ("guest", self.guest),
            ("denied", self.denied),
            ("grouped", self.grouped),
            ("shadowed", self.shadowed),
            ("shared", self.shared),
            ("stale share", self.stale_share),
            ("expired", self.expired),
            ("outsider", self.outsider),
        ]
    }

    async fn thread_ids(&self, conn: &mut PgConnection) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM resources WHERE org_id=$1 AND kind='thread' ORDER BY updated_at DESC,id",
        )
        .bind(self.org)
        .fetch_all(&mut *conn)
        .await?)
    }

    pub(super) async fn seed(authz: &Authorization, tx: &mut PgConnection) -> anyhow::Result<Self> {
        let owner = Uuid::new_v4();
        user(tx, owner).await?;
        let org = authz.personal_org_in_tx(tx, owner).await?;
        test_roles::seed_test_roles(tx, org).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Listing',$3)")
            .bind(project)
            .bind(org)
            .bind(format!("listing-{project}"))
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
        // The owner created the project too, so their thread grants' lineage reaches the
        // project's owner grants, whose lineage reaches the organization.
        authz.grant_owner_in_tx(tx, org, project, owner).await?;
        let f = Self {
            org,
            owner,
            member: Uuid::new_v4(),
            guest: Uuid::new_v4(),
            denied: Uuid::new_v4(),
            grouped: Uuid::new_v4(),
            shadowed: Uuid::new_v4(),
            shared: Uuid::new_v4(),
            stale_share: Uuid::new_v4(),
            expired: Uuid::new_v4(),
            outsider: Uuid::new_v4(),
        };
        let leaver = Uuid::new_v4();
        for (who, kind) in [
            (f.member, "member"),
            (f.guest, "guest"),
            (f.denied, "member"),
            (f.grouped, "member"),
            (f.shadowed, "member"),
            (f.shared, "member"),
            (f.stale_share, "member"),
            (f.expired, "member"),
            (leaver, "member"),
        ] {
            user(tx, who).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,$3)")
                .bind(org)
                .bind(who)
                .bind(kind)
                .execute(&mut *tx)
                .await?;
        }
        user(tx, f.outsider).await?;
        // Organization tiers: the member and the denied member contribute; the
        // shadowed member reads only at the organization but contributes in the project, so the
        // nearer tier shadows the farther one.
        for who in [f.member, f.denied] {
            authz
                .internal_tier_grant(tx, org, org, who, CONTRIBUTOR_TIER, "role", false)
                .await?;
        }
        authz
            .internal_tier_grant(tx, org, org, f.shadowed, READ_ONLY_TIER, "role", false)
            .await?;
        authz
            .internal_tier_grant(
                tx,
                org,
                project,
                f.shadowed,
                CONTRIBUTOR_TIER,
                "role",
                false,
            )
            .await?;
        // The owner's first thread through the real grant path; the rest copy its grants and
        // lineage, as `postgres_policy_owner_scale` does.
        let first = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)").bind(first).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
        authz.grant_owner_in_tx(tx, org, first, owner).await?;
        // Statistics are taken while the organization is small, as when work grows faster than
        // autovacuum analyzes it.
        sqlx::query("ANALYZE users, memberships, resources, authz_grants, authz_grant_lineage, authz_roles, authz_groups, authz_group_members").execute(&mut *tx).await?;
        sqlx::query("SET LOCAL session_replication_role=replica")
            .execute(&mut *tx)
            .await?;
        // Every tenth thread is private; every seventh carries a document under it.
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,private,updated_at) SELECT md5($1||':thread:'||i)::uuid,$2,$3,$3,'thread',$4,i%10=0,now()-i*interval '1 minute' FROM generate_series(2,$5) i").bind(first.to_string()).bind(org).bind(project).bind(owner).bind(THREADS).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) SELECT md5($1||':document:'||i)::uuid,$2,md5($1||':thread:'||i)::uuid,$3,'document',$4 FROM generate_series(7,$5,7) i").bind(first.to_string()).bind(org).bind(project).bind(owner).bind(THREADS).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source,expires_at) SELECT md5(g.id::text||':'||i)::uuid,g.org_id,md5($1||':thread:'||i)::uuid,g.subject_type,g.subject_id,g.role_id,g.effect,g.delegable,g.source,g.expires_at FROM authz_grants g CROSS JOIN generate_series(2,$4) i WHERE g.org_id=$2 AND g.resource_id=$3").bind(first.to_string()).bind(org).bind(first).bind(THREADS).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions,require_delegable,require_manage_access) SELECT md5(l.grant_id::text||':'||i)::uuid,l.org_id,l.issuer_id,l.authority_resource_id,l.required_actions,l.require_delegable,l.require_manage_access FROM authz_grant_lineage l JOIN authz_grants g ON g.id=l.grant_id CROSS JOIN generate_series(2,$3) i WHERE g.org_id=$1 AND g.resource_id=$2").bind(org).bind(first).bind(THREADS).execute(&mut *tx).await?;
        // Noise the size of Foundry's: 20 more members with one Viewer grant on each thread.
        sqlx::query("INSERT INTO users(id,name) SELECT md5($1||':noise:'||n)::uuid,'Listing noise' FROM generate_series(1,20) n").bind(org.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) SELECT $1,md5($2||':noise:'||n)::uuid FROM generate_series(1,20) n").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,t.id,'user',md5($2||':noise:'||n)::uuid,r.id,'allow' FROM resources t CROSS JOIN generate_series(1,20) n JOIN authz_roles r ON r.org_id=$1 AND r.name='Viewer' WHERE t.org_id=$1 AND t.kind='thread'").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
        let viewer: Uuid =
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Viewer'")
                .bind(org)
                .fetch_one(&mut *tx)
                .await?;
        let editor: Uuid =
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Editor'")
                .bind(org)
                .fetch_one(&mut *tx)
                .await?;
        // Denials on every third thread, one on the project of a member who only holds it there.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,id,'user',$2,$3,'deny' FROM (SELECT id,row_number() OVER (ORDER BY id) n FROM resources WHERE org_id=$1 AND kind='thread') t WHERE n%3=0").bind(org).bind(f.denied).bind(viewer).execute(&mut *tx).await?;
        // A group holding Editor on the project.
        let group = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Listing group')")
            .bind(group)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3),($1,$2,$4)",
        )
        .bind(org)
        .bind(group)
        .bind(f.grouped)
        .bind(f.guest)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'group',$4,$5,'allow')").bind(Uuid::new_v4()).bind(org).bind(project).bind(group).bind(editor).execute(&mut *tx).await?;
        // Shares issued by the owner (valid) and by the leaver (void once they leave), the guest's
        // shares, and an expired share.
        sqlx::query("SET LOCAL session_replication_role=origin")
            .execute(&mut *tx)
            .await?;
        let threads = f.thread_ids(tx).await?;
        for (index, thread) in threads.iter().take(40).enumerate() {
            authz
                .grant_participant_role_in_tx(tx, org, *thread, owner, f.shared)
                .await?;
            if index < 10 {
                authz
                    .grant_participant_role_in_tx(tx, org, *thread, owner, f.guest)
                    .await?;
            }
        }
        for thread in threads.iter().skip(1).step_by(10).take(20) {
            // As `grant_participant_role_in_tx` records it; the leaver's membership ends below.
            let grant = Uuid::new_v4();
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','participant')").bind(grant).bind(org).bind(thread).bind(f.stale_share).bind(editor).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$4,ARRAY['read','comment','edit','create','delegate'])").bind(grant).bind(org).bind(leaver).bind(thread).execute(&mut *tx).await?;
        }
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(leaver)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,expires_at) SELECT gen_random_uuid(),$1,id,'user',$2,$3,'allow',now()-interval '1 day' FROM unnest($4::uuid[]) id").bind(org).bind(f.expired).bind(editor).bind(&threads[..30]).execute(&mut *tx).await?;
        Ok(f)
    }
}

async fn user(conn: &mut PgConnection, id: Uuid) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Listing smoke')")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn per_row_ids(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
    ids: &[Uuid],
    action: &str,
) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar("SELECT id FROM resources WHERE org_id=$1 AND id=ANY($3) AND authz_permission_valid($1,$2,id,$4,false,ARRAY[]::uuid[]) ORDER BY id")
        .bind(org).bind(actor).bind(ids).bind(action).fetch_all(&mut *conn).await?)
}

/// The resources on which `actor` may delegate `action`: the single check with delegation.
async fn delegable_ids(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
    ids: &[Uuid],
    action: &str,
) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar("SELECT id FROM resources WHERE org_id=$1 AND id=ANY($3) AND authz_permission_valid($1,$2,id,$4,true,ARRAY[]::uuid[]) ORDER BY id")
        .bind(org).bind(actor).bind(ids).bind(action).fetch_all(&mut *conn).await?)
}

async fn set_ids(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
    ids: &[Uuid],
    action: &str,
) -> anyhow::Result<Vec<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM authz_permitted_resources($1,$2,$3,$4) id ORDER BY id")
            .bind(org)
            .bind(actor)
            .bind(ids)
            .bind(action)
            .fetch_all(&mut *conn)
            .await?,
    )
}

enum Filter {
    PerRow,
    Set,
}

/// The fastest of five runs, after one to warm the caches, of the thread list's permission
/// filter for `actor`.
async fn fastest(
    conn: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
    threads: &[Uuid],
    filter: Filter,
) -> anyhow::Result<Duration> {
    let mut best = Duration::MAX;
    for run in 0..6 {
        let start = Instant::now();
        match filter {
            Filter::PerRow => per_row_ids(conn, org, actor, threads, "read").await?,
            Filter::Set => set_ids(conn, org, actor, threads, "read").await?,
        };
        if run > 0 {
            best = best.min(start.elapsed());
        }
    }
    Ok(best)
}
