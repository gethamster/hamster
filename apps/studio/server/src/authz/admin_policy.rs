use crate::error::{AppError, AppResult};
use sqlx::PgConnection;
use uuid::Uuid;

/// Existing grants retain the issuer's original action ceiling. An expanded
/// permission set needs a new role and newly authorized grants.
pub(super) async fn ensure_role_change_in_tx(
    conn: &mut PgConnection,
    org: Uuid,
    role: Uuid,
    previous: &[String],
    desired: &[String],
) -> AppResult<()> {
    if desired.iter().any(|action| !previous.contains(action)) {
        let assigned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM authz_grants WHERE org_id=$1 AND role_id=$2)",
        )
        .bind(org)
        .bind(role)
        .fetch_one(conn)
        .await?;
        if assigned {
            return Err(AppError::Conflict(
                "Create a new role to add permissions to existing grants.".into(),
            ));
        }
    }
    Ok(())
}
