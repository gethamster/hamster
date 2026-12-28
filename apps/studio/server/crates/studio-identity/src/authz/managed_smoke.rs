//! `managed_resources` against the query it replaced, which asked `authz_permitted_resources`
//! for every resource with a live grant at once: the same answer, over many made-up
//! organizations and on the organization of `listing_smoke`. Fixtures roll back.
use super::listing_smoke::Fixture;
use super::people_access::{MANAGED, managed_in_parts};
use super::*;
use sha2::{Digest, Sha256};

const BEFORE: &str = "SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT DISTINCT resource_id FROM authz_grants WHERE org_id=$1 AND (expires_at IS NULL OR expires_at>now())),'manage_access') id ORDER BY id";

/// Made-up organizations compared.
const WORLDS: u64 = 30;

/// The people of a [`World`] who manage nothing, whatever they hold: the guest, the member who
/// left and the one who never was a member.
const MANAGE_NOTHING: [usize; 3] = [1, 2, 6];

/// The functions that decide `authz_permitted_resources` for a resource, and the SHA-256 of their
/// text in `schema.sql`.
const DECIDING: [&str; 4] = [
    "authz_grant_valid",
    "authz_permission_valid",
    "authz_permitted_resources",
    "authz_scope_grants",
];
const DECIDING_SHA256: &str = "c3dd109f4b09f4f15dbd60774f1a9c5a7803dc1bb5d9e894d7d8bfc0cd9d76a0";

/// `managed_resources` asks for one resource of each class that the policy cannot tell apart. The
/// comparisons below find a new difference only if their made-up organizations happen to hold it,
/// so any change to the policy's text stops here first.
#[test]
fn the_policy_reads_what_the_classes_of_managed_resources_hold() {
    let schema = include_str!("../../../studio-db/schema.sql");
    let texts: Vec<&str> = schema
        .split("\n-- Name: ")
        .filter(|part| {
            DECIDING.iter().any(|name| {
                part.strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with('('))
            })
        })
        .filter_map(|part| part.find("CREATE FUNCTION").map(|at| part[at..].trim_end()))
        .collect();
    assert!(texts.len() >= DECIDING.len(), "a function is missing");
    let now = hex::encode(Sha256::digest(texts.join("\n")));
    assert_eq!(
        now, DECIDING_SHA256,
        "One of {DECIDING:?} changed. If it now reads anything more of a resource or a grant, add \
         that to the classes in `people_access::MANAGED` and to `World` here, or members see \
         wrong access. Then run this file's database tests and set DECIDING_SHA256 to {now}."
    );
}

#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_managed_resources_answers_as_before() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let (mut allowed, mut refused) = (0, 0);
    for seed in 0..WORLDS {
        let mut tx = pool.begin().await?;
        let world = World::made_up(&mut tx, seed).await?;
        let asked: i64 = sqlx::query_scalar("SELECT count(DISTINCT resource_id) FROM authz_grants WHERE org_id=$1 AND (expires_at IS NULL OR expires_at>now())")
            .bind(world.org)
            .fetch_one(&mut *tx)
            .await?;
        for (n, person) in world.people.iter().enumerate() {
            let before = compared(&mut tx, world.org, *person)
                .await
                .map_err(|error| anyhow::anyhow!("organization {seed}, person {n}: {error}"))?;
            assert!(
                before == 0 || !MANAGE_NOTHING.contains(&n),
                "organization {seed}, person {n} manages {before} resources"
            );
            allowed += before;
            refused += usize::try_from(asked)? - before;
        }
        tx.rollback().await?;
    }
    println!("{WORLDS} organizations: {allowed} answers allow, {refused} refuse");
    assert!(allowed > 300, "only {allowed} answers allow");
    assert!(refused > 300, "only {refused} answers refuse");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_managed_resources_answers_as_before_at_full_size() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    let f = Fixture::seed(&authz, &mut tx).await?;
    for (name, actor) in f.actors() {
        let count = compared(&mut tx, f.org, actor)
            .await
            .map_err(|error| anyhow::anyhow!("{name}: {error}"))?;
        println!("{name} manages the access of {count} resources");
        assert!(name != "owner" || count > 700, "the owner manages {count}");
    }
    tx.rollback().await?;
    Ok(())
}

/// Someone who manages nothing is answered before any class is built.
#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_who_manages_nothing_waits_for_no_class() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let mut tx = pool.begin().await?;
    let world = World::made_up(&mut tx, 0).await?;
    for (n, person) in world.people.iter().enumerate() {
        let plan: serde_json::Value =
            sqlx::query_scalar(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {MANAGED}"))
                .bind(world.org)
                .bind(person)
                .bind(500_i64)
                .fetch_one(&mut *tx)
                .await?;
        let mut built = Vec::new();
        parts_run(&plan[0]["Plan"], &mut built);
        if MANAGE_NOTHING.contains(&n) {
            assert!(built.is_empty(), "person {n} waits for {built:?}");
        } else {
            assert!(
                built.iter().any(|part| part == "CTE classed"),
                "person {n} is a member, and only {built:?} ran"
            );
        }
    }
    tx.rollback().await?;
    Ok(())
}

/// The names of the `WITH` parts under `node` that Postgres ran.
fn parts_run(node: &serde_json::Value, built: &mut Vec<String>) {
    if let Some(name) = node["Subplan Name"].as_str()
        && name.starts_with("CTE ")
        && node["Actual Loops"]
            .as_f64()
            .is_some_and(|loops| loops > 0.0)
    {
        built.push(name.to_owned());
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        parts_run(child, built);
    }
}

/// Three documents beside each other, each with the same denial that the person issued to
/// themselves by their authority over the first. On the first, the denial cannot count against
/// its own proof, so it holds. On the others it is proved over the first, where the first's
/// denial holds, so it is void. The grants differ in their IDs only.
#[tokio::test]
#[ignore = "requires a migrated PostgreSQL candidate and TEST_DATABASE_URL; fixtures roll back"]
async fn postgres_a_grant_that_its_own_proof_visits_is_asked_alone() -> anyhow::Result<()> {
    let pool = PgPool::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
    let mut tx = pool.begin().await?;
    let mut world = World::empty(&mut tx, WORLDS).await?;
    let (org, person) = (world.org, world.people[0]);
    let project = world.resource(&mut tx, "project", org, false).await?;
    let mut documents = Vec::new();
    for _ in 0..3 {
        documents.push(world.resource(&mut tx, "document", project, false).await?);
    }
    let first = documents[0];
    let admin = Grant::plain("user", person, world.roles[ADMIN]);
    world.grant(&mut tx, org, &admin).await?;
    let denial = Grant {
        effect: "deny",
        lineage: Some(Lineage {
            issuer: person,
            authority: first,
            required: &["manage_access"],
            delegable: false,
            manage: false,
        }),
        ..Grant::plain("user", person, world.roles[MANAGES])
    };
    for document in &documents {
        world.grant(&mut tx, *document, &denial).await?;
    }
    compared(&mut tx, org, person).await?;
    let managed = managed_resources(&mut tx, org, person).await?;
    assert!(!managed.contains(&first), "the first denial holds");
    assert!(managed.contains(&documents[1]) && managed.contains(&documents[2]));
    tx.rollback().await?;
    Ok(())
}

/// How many resources `reader` manages, when both queries name the same ones, each once.
async fn compared(conn: &mut PgConnection, org: Uuid, reader: Uuid) -> anyhow::Result<usize> {
    let before: Vec<Uuid> = sqlx::query_scalar(BEFORE)
        .bind(org)
        .bind(reader)
        .fetch_all(&mut *conn)
        .await?;
    let mut now = managed_resources(conn, org, reader).await?;
    let mut in_threes = managed_in_parts(conn, org, reader, 3).await?;
    now.sort();
    in_threes.sort();
    for (how, answer) in [("now", now), ("three at a time", in_threes)] {
        anyhow::ensure!(
            answer == before,
            "{how} it manages {answer:?}, before {before:?}"
        );
    }
    Ok(before.len())
}

/// The roles of a made-up organization: name, actions and tier.
const ROLES: [(&str, &[&str], Option<i16>); 7] = [
    ("Manages", &["manage_access"], None),
    ("Delegates", &["manage_access", "delegate"], None),
    ("Administers", &["manage_org"], None),
    ("Reads", &["read"], None),
    ("Tier 1", &["read"], Some(1)),
    ("Tier 2", &["read", "delegate"], Some(2)),
    (
        "Tier 3",
        &["read", "manage_access", "manage_org", "delegate"],
        Some(3),
    ),
];
const MANAGES: usize = 0;
const ADMIN: usize = 6;

const SOURCES: [&str; 7] = [
    "explicit",
    "role",
    "owner_cap",
    "participant",
    "invitation",
    "bootstrap",
    "tenant_identity",
];

const REQUIRED: [&[&str]; 5] = [
    &["manage_access"],
    &["delegate"],
    &["manage_access", "delegate"],
    &["read"],
    &[],
];

#[derive(Clone, Copy)]
struct Grant {
    subject_type: &'static str,
    subject: Uuid,
    role: Uuid,
    effect: &'static str,
    source: &'static str,
    delegable: bool,
    /// Days from now; it has ended when that is below zero.
    ends: Option<i32>,
    lineage: Option<Lineage>,
}

#[derive(Clone, Copy)]
struct Lineage {
    issuer: Uuid,
    authority: Uuid,
    required: &'static [&'static str],
    delegable: bool,
    manage: bool,
}

impl Grant {
    fn plain(subject_type: &'static str, subject: Uuid, role: Uuid) -> Self {
        Self {
            subject_type,
            subject,
            role,
            effect: "allow",
            source: "explicit",
            delegable: false,
            ends: None,
            lineage: None,
        }
    }
}

/// The same numbers for the same seed (SplitMix64), so a difference can be looked at again.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[(self.next() % from.len() as u64) as usize]
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.next().is_multiple_of(n)
    }

    fn id(&mut self) -> Uuid {
        Uuid::from_u64_pair(self.next(), self.next())
    }
}

struct World {
    chance: Chance,
    org: Uuid,
    /// A member, a guest, a member who left, three more members, and one who never was one.
    people: Vec<Uuid>,
    groups: Vec<Uuid>,
    roles: Vec<Uuid>,
}

impl World {
    /// An organization with people, groups and roles, and no grants.
    async fn empty(conn: &mut PgConnection, seed: u64) -> anyhow::Result<Self> {
        // Rows are written without foreign keys and triggers, as in `listing_smoke`.
        sqlx::query("SET LOCAL session_replication_role=replica")
            .execute(&mut *conn)
            .await?;
        let mut chance = Chance(seed);
        let org = chance.id();
        let people: Vec<Uuid> = (0..7).map(|_| chance.id()).collect();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Made up',$2)")
            .bind(org)
            .bind(format!("made-up-{}", org.simple()))
            .execute(&mut *conn)
            .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)",
        )
        .bind(org)
        .bind(people[0])
        .execute(&mut *conn)
        .await?;
        for (n, person) in people.iter().enumerate() {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Made up')")
                .bind(person)
                .execute(&mut *conn)
                .await?;
            if n < 6 {
                sqlx::query(
                    "INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,$3,$4)",
                )
                .bind(org)
                .bind(person)
                .bind(if n == 1 { "guest" } else { "member" })
                .bind(n != 2)
                .execute(&mut *conn)
                .await?;
            }
        }
        let mut roles = Vec::new();
        for (name, actions, tier) in ROLES {
            let role = chance.id();
            sqlx::query(
                "INSERT INTO authz_roles(id,org_id,name,actions,tier) VALUES($1,$2,$3,$4,$5)",
            )
            .bind(role)
            .bind(org)
            .bind(name)
            .bind(actions)
            .bind(tier)
            .execute(&mut *conn)
            .await?;
            roles.push(role);
        }
        let mut groups = Vec::new();
        for n in 0..2 {
            let group = chance.id();
            sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,$3)")
                .bind(group)
                .bind(org)
                .bind(format!("Group {n}"))
                .execute(&mut *conn)
                .await?;
            for person in &people {
                if chance.one_in(2) {
                    sqlx::query(
                        "INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)",
                    )
                    .bind(org)
                    .bind(group)
                    .bind(person)
                    .execute(&mut *conn)
                    .await?;
                }
            }
            groups.push(group);
        }
        Ok(Self {
            chance,
            org,
            people,
            groups,
            roles,
        })
    }

    /// An organization with projects, threads and what lies in them, some of it private, and
    /// grants of every kind: allowing and denying, ended, to people and groups, by tier, and
    /// with a lineage that names a place above, or the resource itself.
    async fn made_up(conn: &mut PgConnection, seed: u64) -> anyhow::Result<Self> {
        let mut world = Self::empty(conn, seed).await?;
        let org = world.org;
        let unit = world.resource(conn, "business_unit", org, false).await?;
        let mut places = vec![org, unit];
        for parent in [org, unit] {
            let private = world.chance.one_in(4);
            places.push(world.resource(conn, "project", parent, private).await?);
        }
        let mut threads = Vec::new();
        for _ in 0..8 {
            let project = world.chance.pick(&places[2..]);
            let private = world.chance.one_in(4);
            let thread = world.resource(conn, "thread", project, private).await?;
            threads.push((thread, project));
        }
        // Beside each other, so that many differ in nothing but their ID.
        let mut inside = Vec::new();
        for _ in 0..50 {
            let (thread, project) = world.chance.pick(&threads);
            let parent = world.chance.pick(&[thread, thread, thread, project]);
            let kind = world.chance.pick(&["conversation", "document"]);
            let private = world.chance.one_in(4);
            let id = world.resource(conn, kind, parent, private).await?;
            inside.push((id, parent));
        }
        // Someone whose authority over everything needs no proof, so many lineages hold.
        let admin = Grant::plain("user", world.people[0], world.roles[ADMIN]);
        world.grant(conn, org, &admin).await?;
        for _ in 0..60 {
            let (on, above) = match world.chance.pick(&[0, 1, 2, 2, 2]) {
                0 => (vec![world.chance.pick(&places)], org),
                1 => {
                    let (thread, project) = world.chance.pick(&threads);
                    (vec![thread], project)
                }
                _ => {
                    let (_, parent) = world.chance.pick(&inside);
                    let beside = inside.iter().filter(|(_, p)| *p == parent);
                    (beside.map(|(id, _)| *id).collect(), parent)
                }
            };
            let grant = world.any_grant(on[0], above);
            for resource in on {
                if !world.chance.one_in(4) {
                    world.grant(conn, resource, &grant).await?;
                }
            }
        }
        Ok(world)
    }

    /// A grant for `resource`, or for others beside it, below `above`.
    fn any_grant(&mut self, resource: Uuid, above: Uuid) -> Grant {
        let (org, chance) = (self.org, &mut self.chance);
        let (subject_type, subject) = if chance.one_in(4) {
            ("group", chance.pick(&self.groups))
        } else {
            ("user", chance.pick(&self.people))
        };
        let issuer = if chance.one_in(2) {
            self.people[0]
        } else {
            chance.pick(&self.people)
        };
        let lineage = Lineage {
            issuer,
            authority: chance.pick(&[org, above, above, resource]),
            required: chance.pick(&REQUIRED),
            delegable: chance.one_in(2),
            manage: chance.one_in(3),
        };
        Grant {
            effect: if chance.one_in(6) { "deny" } else { "allow" },
            source: chance.pick(&SOURCES),
            delegable: chance.one_in(2),
            ends: chance.pick(&[None, None, None, Some(-1), Some(1)]),
            lineage: chance.one_in(2).then_some(lineage),
            ..Grant::plain(subject_type, subject, chance.pick(&self.roles))
        }
    }

    async fn resource(
        &mut self,
        conn: &mut PgConnection,
        kind: &str,
        parent: Uuid,
        private: bool,
    ) -> anyhow::Result<Uuid> {
        let id = self.chance.id();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(id)
            .bind(self.org)
            .bind(parent)
            .bind(kind)
            .bind(private)
            .bind(self.people[0])
            .execute(&mut *conn)
            .await?;
        Ok(id)
    }

    async fn grant(
        &mut self,
        conn: &mut PgConnection,
        resource: Uuid,
        grant: &Grant,
    ) -> anyhow::Result<()> {
        let id = self.chance.id();
        // A subject has one assignment (`role`) on a resource; a second one is not written.
        let written = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source,delegable,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,now()+$10::int*interval '1 day') ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(self.org)
            .bind(resource)
            .bind(grant.subject_type)
            .bind(grant.subject)
            .bind(grant.role)
            .bind(grant.effect)
            .bind(grant.source)
            .bind(grant.delegable)
            .bind(grant.ends)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if let Some(lineage) = grant.lineage.filter(|_| written == 1) {
            sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions,require_delegable,require_manage_access) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(id)
                .bind(self.org)
                .bind(lineage.issuer)
                .bind(lineage.authority)
                .bind(lineage.required)
                .bind(lineage.delegable)
                .bind(lineage.manage)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }
}
