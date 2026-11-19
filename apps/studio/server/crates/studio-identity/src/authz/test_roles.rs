//! Test fixture: custom roles with narrow action sets, for tests whose point is one action
//! boundary. Organizations offer only the three tiers by default; these are ordinary custom
//! roles (no admin rights), made the way an admin could make them.
use crate::error::AppResult;
use sqlx::PgConnection;
use uuid::Uuid;

/// Narrow custom roles tests grant by name.
pub const TEST_ROLES: [(&str, &[&str]); 6] = [
    ("Viewer", &["read"]),
    ("Commenter", &["read", "comment"]),
    ("Editor", &["read", "comment", "edit", "create"]),
    ("Reviewer", &["read", "comment", "review", "approve"]),
    ("Executor", &["read", "execute"]),
    ("Release manager", &["read", "release"]),
];

/// Add the `TEST_ROLES` to `org` as custom roles; existing ones are kept.
pub async fn seed_test_roles(conn: &mut PgConnection, org: Uuid) -> AppResult<()> {
    for (name, actions) in TEST_ROLES {
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4) ON CONFLICT(org_id,name) DO NOTHING")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(name)
            .bind(actions)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}
