//! Whether one audience holds another (`audience_is_subset_in_tx`), against the single check
//! of every member; fixtures roll back.
use super::*;

/// Members beside the named ones, about the largest organization measured (201).
const CROWD: i32 = 200;

struct Fixture {
    org: Uuid,
    /// Every resource whose audiences are compared, by name.
    places: Vec<(&'static str, Uuid)>,
}

impl Fixture {
    fn place(&self, name: &str) -> Uuid {
        self.places.iter().find(|(n, _)| *n == name).unwrap().1
    }

    async fn seed(authz: &Authorization, tx: &mut PgConnection) -> anyhow::Result<Self> {
        let owner = user(tx).await?;
        let org = authz.personal_org_in_tx(tx, owner).await?;
        test_roles::seed_test_roles(tx, org).await?;
        let mut places = vec![("organization", org)];
        for name in ["project", "other project"] {
            let id = add(tx, org, org, "project", owner, false).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                .bind(id)
                .bind(org)
                .bind(name)
                .bind(format!("audience-{id}"))
                .execute(&mut *tx)
                .await?;
            places.push((name, id));
        }
        let mut f = Self { org, places };

        // Who reads what: the whole organization, one project through a group, one thread
        // alone, nothing any more.
        let [member, refused, gone] = [
            join(tx, org, "member").await?,
            join(tx, org, "member").await?,
            join(tx, org, "member").await?,
        ];
        for who in [member, refused, gone] {
            authz
                .internal_tier_grant(tx, org, org, who, CONTRIBUTOR_TIER, "role", false)
                .await?;
        }
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(gone)
            .execute(&mut *tx)
            .await?;
        let grouped = join(tx, org, "member").await?;
        let group = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Audience group')")
            .bind(group)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org)
            .bind(group)
            .bind(grouped)
            .execute(&mut *tx)
            .await?;
        let project = f.place("project");
        give(tx, org, project, ("group", group), "allow", false).await?;
        let expired = join(tx, org, "member").await?;
        give(tx, org, project, ("user", expired), "allow", true).await?;
        let (participant, guest) = (
            join(tx, org, "member").await?,
            join(tx, org, "guest").await?,
        );

        for (name, parent, kind, private) in [
            ("thread", "project", "thread", false),
            ("private thread", "project", "thread", true),
            ("other thread", "other project", "thread", false),
            ("open", "thread", "conversation", false),
            ("refused", "thread", "conversation", false),
            ("under refused", "refused", "conversation", false),
            ("private", "thread", "conversation", true),
            ("under private", "private", "conversation", false),
            ("private to all", "thread", "conversation", true),
            ("group refused", "thread", "document", false),
            ("no longer refused", "thread", "document", false),
            ("own right", "thread", "conversation", false),
            ("in private thread", "private thread", "conversation", false),
            ("project file", "project", "document", false),
            ("refused project file", "project", "document", false),
            ("private project file", "project", "document", true),
        ] {
            let id = add(tx, org, f.place(parent), kind, owner, private).await?;
            authz.grant_owner_in_tx(tx, org, id, owner).await?;
            f.places.push((name, id));
        }
        for who in [participant, guest] {
            give(tx, org, f.place("thread"), ("user", who), "allow", false).await?;
        }
        for (place, subject, effect, expired) in [
            ("refused", ("user", refused), "deny", false),
            ("refused project file", ("user", refused), "deny", false),
            ("group refused", ("group", group), "deny", false),
            ("no longer refused", ("user", refused), "deny", true),
            ("own right", ("user", member), "allow", false),
            ("private to all", ("user", member), "allow", false),
            ("private to all", ("user", refused), "allow", false),
            ("private to all", ("group", group), "allow", false),
            ("private to all", ("user", participant), "allow", false),
            ("private to all", ("user", guest), "allow", false),
        ] {
            give(tx, org, f.place(place), subject, effect, expired).await?;
        }
        // Deeper than a check walks: nobody reads the last one.
        let mut deep = f.place("thread");
        for _ in 0..130 {
            deep = add(tx, org, deep, "conversation", owner, false).await?;
        }
        f.places.push(("too deep", deep));
        f.places.push(("missing", Uuid::new_v4()));
        Ok(f)
    }
}

async fn user(tx: &mut PgConnection) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Audience smoke')")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    Ok(id)
}

async fn join(tx: &mut PgConnection, org: Uuid, kind: &str) -> anyhow::Result<Uuid> {
    let id = user(tx).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,$3)")
        .bind(org)
        .bind(id)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
    Ok(id)
}

async fn add(
    tx: &mut PgConnection,
    org: Uuid,
    parent: Uuid,
    kind: &str,
    creator: Uuid,
    private: bool,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id,private) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(org).bind(parent).bind(kind).bind(creator).bind(private)
        .execute(&mut *tx).await?;
    Ok(id)
}

/// The Viewer role on `resource`, allowed or denied, still valid or `expired`.
async fn give(
    tx: &mut PgConnection,
    org: Uuid,
    resource: Uuid,
    (subject, id): (&str, Uuid),
    effect: &str,
    expired: bool,
) -> anyhow::Result<()> {
    let done = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,expires_at) SELECT $1,$2,$3,$4,$5,id,$6,CASE WHEN $7 THEN now()-interval '1 day' END FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
        .bind(Uuid::new_v4()).bind(org).bind(resource).bind(subject).bind(id).bind(effect).bind(expired)
        .execute(&mut *tx).await?;
    anyhow::ensure!(done.rows_affected() == 1, "no Viewer role");
    Ok(())
}

/// The members who may read `destination` and not `source`, each asked alone: the answer
/// before only those who can differ were asked.
async fn each_member(
    tx: &mut PgConnection,
    org: Uuid,
    source: Uuid,
    destination: Uuid,
) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar("SELECT m.user_id FROM memberships m WHERE m.org_id=$1 AND m.active AND authz_permission_valid($1,m.user_id,$3,'read',false,ARRAY[]::uuid[]) AND NOT authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id")
        .bind(org).bind(source).bind(destination).fetch_all(&mut *tx).await?)
}

/// Every pair of places, both ways: the comparison answers as the checks of all members do.
#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_an_audience_is_compared_as_each_member_is_checked() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let f = Fixture::seed(&authz, &mut tx).await?;
    let mut differing = Vec::new();
    let mut held = std::collections::HashMap::new();
    for (source, source_id) in &f.places {
        for (destination, destination_id) in &f.places {
            let expected = each_member(&mut tx, f.org, *source_id, *destination_id).await?;
            let subset = authz
                .audience_is_subset_in_tx(&mut tx, f.org, *source_id, *destination_id)
                .await?;
            // The same members, not only the same answer.
            let without: Vec<Uuid> = sqlx::query_scalar(&format!(
                "SELECT user_id FROM ({}) w ORDER BY user_id",
                audience::WITHOUT_SOURCE
            ))
            .bind(f.org)
            .bind(*source_id)
            .bind(*destination_id)
            .fetch_all(&mut *tx)
            .await?;
            if without != expected || subset != expected.is_empty() {
                differing.push(format!("{source} for the readers of {destination}"));
            }
            held.insert((*source, *destination), subset);
        }
    }
    assert!(differing.is_empty(), "answers differ: {differing:#?}");
    // The cases the fixture exists for gave the answers they should.
    for (source, subset) in [
        ("open", true),
        ("own right", true),
        ("no longer refused", true),
        ("private to all", true),
        ("refused", false),
        ("under refused", false),
        ("group refused", false),
        ("private", false),
        ("under private", false),
        ("in private thread", false),
        ("project file", false),
        ("too deep", false),
        ("missing", false),
    ] {
        assert_eq!(
            held[&(source, "thread")],
            subset,
            "{source} for the readers of the thread"
        );
    }
    assert!(held[&("in private thread", "private thread")]);
    assert!(held[&("project file", "other thread")]);
    tx.rollback().await?;
    Ok(())
}

/// A message in a discussion everybody on its thread reads asks this once. It costs the same
/// in an organization of two hundred as in a small one.
#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_an_open_discussion_is_not_checked_for_each_member() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let f = Fixture::seed(&authz, &mut tx).await?;
    sqlx::query("INSERT INTO users(id,name) SELECT md5($1||':crowd:'||n)::uuid,'Audience crowd' FROM generate_series(1,$2) n")
        .bind(f.org.to_string()).bind(CROWD).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) SELECT $1,md5($2||':crowd:'||n)::uuid FROM generate_series(1,$3) n")
        .bind(f.org).bind(f.org.to_string()).bind(CROWD).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT gen_random_uuid(),$1,$1,'user',md5($2||':crowd:'||n)::uuid,r.id,'allow','role' FROM generate_series(1,$3) n JOIN authz_roles r ON r.org_id=$1 AND r.tier=$4")
        .bind(f.org).bind(f.org.to_string()).bind(CROWD).bind(CONTRIBUTOR_TIER).execute(&mut *tx).await?;
    sqlx::query("SET LOCAL track_functions='all'")
        .execute(&mut *tx)
        .await?;
    let earlier = checks(&mut tx).await?;
    let started = std::time::Instant::now();
    let open = authz
        .audience_is_subset_in_tx(&mut tx, f.org, f.place("open"), f.place("thread"))
        .await?;
    let time = started.elapsed();
    let asked = checks(&mut tx).await? - earlier;
    println!("an open discussion among {CROWD} more members: {asked} checks, {time:?}");
    assert!(open, "everybody on the thread reads the open discussion");
    assert!(
        asked < i64::from(CROWD) / 4,
        "{asked} checks for one open discussion"
    );
    // One person who may not read it is still found among them all.
    assert!(
        !authz
            .audience_is_subset_in_tx(&mut tx, f.org, f.place("refused"), f.place("thread"))
            .await?
    );
    tx.rollback().await?;
    Ok(())
}

/// The policy checks this connection has counted; only a difference counts.
async fn checks(tx: &mut PgConnection) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_xact_user_functions WHERE funcname='authz_permission_valid'")
        .fetch_one(&mut *tx)
        .await?)
}
