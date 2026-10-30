//! Offline recovery binds an exact Studio user to an already provisioned dedicated identity.
use super::{
    hash,
    identity::{IdentityConfig, ZitadelClient, segment},
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

/// A short-lived reviewable plan, containing no provider credentials or password hashes.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BindingPlan {
    pub user_id: Uuid,
    pub subject: String,
    pub issuer: String,
    pub organization: String,
    pub database: String,
    pub installation_admin: bool,
    pub recovery: bool,
    pub expires_at: i64,
    source_fingerprint: String,
}
fn private_credentials(config: &IdentityConfig) -> AppResult<()> {
    let path = config
        .service_key_file
        .as_ref()
        .unwrap_or(&config.service_token_file);
    let metadata = std::fs::symlink_metadata(path).map_err(|_| {
        AppError::Unavailable("Operator identity credentials are unavailable.".into())
    })?;
    if !metadata.is_file() {
        return Err(AppError::Forbidden);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o077 != 0 || metadata.nlink() != 1 {
            return Err(AppError::Invalid(
                "Operator identity credential file must be private and not linked.".into(),
            ));
        }
    }
    Ok(())
}
async fn provider(z: &ZitadelClient, subject: &str) -> AppResult<()> {
    let remote = z
        .request(
            Method::GET,
            &format!("/v2/users/{}", segment(subject)?),
            None,
        )
        .await?;
    if remote["user"]["details"]["resourceOwner"].as_str() != Some(z.config.org_id.as_str())
        || remote["user"]["state"] != "USER_STATE_ACTIVE"
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
async fn source(conn: &mut sqlx::PgConnection, user: Uuid) -> AppResult<String> {
    sqlx::query("SELECT user_id FROM local_credentials WHERE user_id=$1 FOR UPDATE")
        .bind(user)
        .fetch_optional(&mut *conn)
        .await?;
    let row=sqlx::query("SELECT u.id,u.active,u.google_subject,c.username,c.password_hash,c.active AS credential_active FROM users u LEFT JOIN local_credentials c ON c.user_id=u.id WHERE u.id=$1 FOR UPDATE OF u").bind(user).fetch_optional(&mut *conn).await?.ok_or(AppError::NotFound)?;
    if !row.get::<bool, _>("active") {
        return Err(AppError::Forbidden);
    }
    let member: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memberships WHERE user_id=$1 AND active)")
            .bind(user)
            .fetch_one(&mut *conn)
            .await?;
    if !member {
        return Err(AppError::Forbidden);
    }
    let proof = json!({"user":user,"googleSubject":row.get::<Option<String>,_>("google_subject"),"username":row.get::<Option<String>,_>("username"),"credential":row.get::<Option<String>,_>("password_hash"),"credentialActive":row.get::<Option<bool>,_>("credential_active")});
    Ok(hash(&proof.to_string()))
}
/// Preview an exact identity binding using operator-private dedicated identity configuration.
/// This reads provider state and leaves users, credentials, memberships and grants unchanged.
pub async fn preview(
    s: &AppState,
    user: Uuid,
    subject: &str,
    installation_admin: bool,
    recovery: bool,
) -> AppResult<BindingPlan> {
    let z = ZitadelClient::for_state(s)?;
    private_credentials(&z.config)?;
    let subject = segment(subject)?;
    provider(&z, &subject).await?;
    let mut tx = s.pool.begin().await?;
    let fingerprint = source(&mut tx, user).await?;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    Ok(BindingPlan {
        user_id: user,
        subject,
        issuer: z.config.issuer,
        organization: z.config.org_id,
        database,
        installation_admin,
        recovery,
        expires_at: chrono::Utc::now().timestamp() + 300,
        source_fingerprint: fingerprint,
    })
}
/// Apply a reviewed plan only after the caller explicitly confirms the exact user UUID.
/// No membership, grant, original credential row, or Studio user identifier is replaced.
pub async fn execute(s: &AppState, plan: &BindingPlan, confirmation: Uuid) -> AppResult<()> {
    if confirmation != plan.user_id
        || plan.expires_at <= chrono::Utc::now().timestamp()
        || plan.expires_at > chrono::Utc::now().timestamp() + 300
    {
        return Err(AppError::LoginExpired);
    }
    let z = ZitadelClient::for_state(s)?;
    private_credentials(&z.config)?;
    if plan.issuer != z.config.issuer || plan.organization != z.config.org_id {
        return Err(AppError::Forbidden);
    }
    provider(&z, &plan.subject).await?;
    let mut tx = s.pool.begin().await?;
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut *tx)
        .await?;
    if database != plan.database || source(&mut tx, plan.user_id).await? != plan.source_fingerprint
    {
        return Err(AppError::Conflict(
            "The source account changed. Preview the binding again.".into(),
        ));
    }
    sqlx::query("SELECT pg_advisory_xact_lock(170329416)")
        .execute(&mut *tx)
        .await?;
    let existing=sqlx::query("SELECT id,user_id,subject FROM external_identities WHERE issuer=$1 AND (subject=$2 OR user_id=$3)").bind(&plan.issuer).bind(&plan.subject).bind(plan.user_id).fetch_all(&mut *tx).await?;
    if existing.iter().any(|r| {
        r.get::<Uuid, _>("user_id") != plan.user_id || r.get::<String, _>("subject") != plan.subject
    }) {
        return Err(AppError::Conflict(
            "The subject or user already has a different identity binding.".into(),
        ));
    }
    let identity = existing.first().map_or_else(Uuid::new_v4, |r| r.get("id"));
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject,recovery) VALUES($1,$2,$3,$4,$5) ON CONFLICT(id) DO UPDATE SET recovery=excluded.recovery").bind(identity).bind(plan.user_id).bind(&plan.issuer).bind(&plan.subject).bind(plan.recovery).execute(&mut *tx).await?;
    if plan.installation_admin {
        sqlx::query(
            "INSERT INTO identity_administrators(identity_id) VALUES($1) ON CONFLICT DO NOTHING",
        )
        .bind(identity)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) SELECT org_id,$1,$1,'identity.operator.bind',$2 FROM memberships WHERE user_id=$1").bind(plan.user_id).bind(json!({"issuer":plan.issuer,"subject":plan.subject,"installationAdmin":plan.installation_admin,"recovery":plan.recovery,"source":"offline_operator","outcome":"success","correlationId":Uuid::new_v4(),"legacyCredentialsPreserved":true})).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
