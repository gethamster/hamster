//! The three access tiers: Read only, Contributor and Admin.
//!
//! A tier is a built-in role with `authz_roles.tier` set (migration 0156). A member's tier on
//! the organization or a project is one grant with `source='role'`; `authz_scope_grants`
//! applies nearest-scope-wins to these grants and lets an Admin delegate within its scope.
//! They are the only built-in roles an organization offers (migration 0158 removed the
//! earlier ones); custom roles add actions on top and never hold `ADMIN_ONLY_ACTIONS`.
use super::ACTIONS;
use crate::error::AppResult;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// The grant source of a tier assignment.
pub const TIER_SOURCE: &str = "role";
/// Tier numbers stored in `authz_roles.tier`.
pub const READ_ONLY_TIER: i16 = 1;
pub const CONTRIBUTOR_TIER: i16 = 2;
pub const ADMIN_TIER: i16 = 3;
/// Actions a Contributor does not hold.
pub(crate) const ADMIN_ONLY_ACTIONS: [&str; 3] = ["manage_access", "manage_org", "delegate"];
const READ_ONLY_ACTIONS: [&str; 3] = ["read", "comment", "git_read"];

/// Each tier's name, number and actions.
pub fn tier_roles() -> [(&'static str, i16, Vec<&'static str>); 3] {
    [
        ("Read only", READ_ONLY_TIER, READ_ONLY_ACTIONS.to_vec()),
        (
            "Contributor",
            CONTRIBUTOR_TIER,
            ACTIONS
                .iter()
                .copied()
                .filter(|action| !ADMIN_ONLY_ACTIONS.contains(action))
                .collect(),
        ),
        ("Admin", ADMIN_TIER, ACTIONS.to_vec()),
    ]
}

/// Whether `name` is a tier role's name, which custom roles cannot take.
pub(crate) fn is_tier_name(name: &str) -> bool {
    tier_roles().iter().any(|(tier, _, _)| *tier == name)
}

/// The actions a grant's issuer must hold delegably. `manage_org` exists only at the
/// organization, so a tier role granted below it does not ask for it.
pub fn delegated_actions(actions: Vec<String>, tier: Option<i16>, at_org: bool) -> Vec<String> {
    if tier.is_none() || at_org {
        return actions;
    }
    actions
        .into_iter()
        .filter(|action| action != "manage_org")
        .collect()
}

const SEED_TIER: &str = "INSERT INTO authz_roles(id,org_id,name,actions,builtin,tier) \
    SELECT gen_random_uuid(),o.id,$1,$2,true,$3 FROM organizations o \
    WHERE ($4::uuid IS NULL OR o.id=$4) \
      AND NOT EXISTS(SELECT 1 FROM authz_roles r WHERE r.org_id=o.id AND (r.tier=$3 OR r.name=$1)) \
    ON CONFLICT DO NOTHING";

/// Add the missing tier roles to one organization, or to every organization when `org` is
/// `None`. A role that already uses a tier's name is left as it is.
async fn seed(conn: &mut PgConnection, org: Option<Uuid>) -> AppResult<u64> {
    let mut added = 0;
    for (name, tier, actions) in tier_roles() {
        added += sqlx::query(SEED_TIER)
            .bind(name)
            .bind(actions)
            .bind(tier)
            .bind(org)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    }
    Ok(added)
}

pub(super) async fn seed_tier_roles_in_tx(conn: &mut PgConnection, org: Uuid) -> AppResult<()> {
    seed(conn, Some(org)).await.map(|_| ())
}

/// Organizations where another role already uses a tier's name, so its tier role is missing.
async fn name_collisions(pool: &PgPool) -> AppResult<Vec<(Uuid, String)>> {
    let names: Vec<&str> = tier_roles().iter().map(|(name, _, _)| *name).collect();
    Ok(sqlx::query_as(
        "SELECT org_id,name FROM authz_roles WHERE tier IS NULL AND name=ANY($1) ORDER BY org_id,name",
    )
    .bind(names)
    .fetch_all(pool)
    .await?)
}

/// Startup step: seed the tier roles in organizations created before migration 0156. Each run
/// adds only what is missing, so it is idempotent and safe on every pod.
pub async fn converge_tier_roles(pool: PgPool) {
    const TARGET: &str = "studio::authz::tiers";
    let result = async {
        let mut conn = pool.acquire().await?;
        seed(&mut conn, None).await
    }
    .await;
    match result {
        Ok(added) if added > 0 => tracing::info!(target: TARGET, added, "Seeded access tier roles"),
        Ok(_) => {}
        Err(error) => tracing::warn!(target: TARGET, %error, "Seeding access tier roles pending"),
    }
    match name_collisions(&pool).await {
        Ok(collisions) => {
            for (org, name) in collisions {
                tracing::warn!(target: TARGET, %org, name = %name, "A custom role uses an access tier name; the tier role is missing");
            }
        }
        Err(error) => {
            tracing::warn!(target: TARGET, %error, "Checking access tier role names pending")
        }
    }
}
