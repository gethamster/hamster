//! Explicit installation-admin migration preserves Studio user IDs and legacy credential rows.
use super::{
    identity::{ZitadelClient, segment},
    identity_admin::authorize_identity,
    *,
};
use axum::extract::Path;
use reqwest::Method as HttpMethod;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/identity/{org}/users/{user}/migration/preview",
            post(preview),
        )
        .route(
            "/api/v1/identity/{org}/users/{user}/migration/execute",
            post(execute),
        )
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preview {
    action: Action,
    subject: Option<String>,
    #[serde(default)]
    recovery: bool,
}
#[derive(Deserialize, serde::Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Import,
    Bind,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Bind => "bind",
        }
    }
}
fn import_supported(encoded: &str) -> bool {
    encoded.starts_with("$argon2id$v=19$") && encoded.len() <= 200
}
async fn preview(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, user)): Path<(Uuid, Uuid)>,
    Json(i): Json<Preview>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    let row = sqlx::query("SELECT c.username,c.password_hash,c.active,u.name,u.email,u.active AS user_active FROM local_credentials c JOIN users u ON u.id=c.user_id JOIN memberships m ON m.user_id=u.id AND m.org_id=$1 WHERE c.user_id=$2").bind(org).bind(user).fetch_optional(&s.pool).await?.ok_or(AppError::NotFound)?;
    if !row.get::<bool, _>("active") || !row.get::<bool, _>("user_active") {
        return Err(AppError::Forbidden);
    }
    let encoded: String = row.get("password_hash");
    let subject = match i.action {
        Action::Import => {
            if !import_supported(&encoded) || row.get::<Option<String>, _>("email").is_none() {
                return Err(AppError::Invalid("This account needs an explicitly provisioned identity and recovery; its original credentials are preserved.".into()));
            }
            format!("studio-{user}")
        }
        Action::Bind => segment(i.subject.as_deref().ok_or_else(|| {
            AppError::Invalid("Provide the exact dedicated identity subject.".into())
        })?)?,
    };
    let plan = random()?;
    sqlx::query("DELETE FROM identity_migration_plans WHERE expires_at<=now()")
        .execute(&s.pool)
        .await?;
    sqlx::query("INSERT INTO identity_migration_plans(id_hash,session_id,user_id,org_id,credential_fingerprint,issuer,action,subject,recovery) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)").bind(hash(&plan)).bind(u.session_id).bind(user).bind(org).bind(hash(&encoded)).bind(&z.config.issuer).bind(i.action.name()).bind(&subject).bind(i.recovery).execute(&s.pool).await?;
    Ok(Json(
        json!({"planToken":plan,"expiresIn":300,"action":i.action,"userId":user,"username":row.get::<String,_>("username"),"issuer":z.config.issuer,"subject":subject,"recovery":i.recovery,"preservesUserId":true,"preservesLegacyCredentials":true,"grantsInstallationAdmin":false,"requiredProviderVerifier":if i.action==Action::Import{Some("argon2")}else{None},"importEnabled":std::env::var("STUDIO_IDENTITY_HASH_IMPORT_ENABLED").ok().as_deref()==Some("true")}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Execute {
    plan_token: String,
}
async fn remote_subject(z: &ZitadelClient, subject: &str) -> AppResult<()> {
    let remote = z
        .request(
            HttpMethod::GET,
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
pub(super) async fn install_mapping(
    conn: &mut sqlx::PgConnection,
    user: Uuid,
    issuer: &str,
    subject: &str,
    recovery: bool,
) -> AppResult<()> {
    let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities WHERE issuer=$1 AND (user_id=$2 OR subject=$3))").bind(issuer).bind(user).bind(subject).fetch_one(&mut *conn).await?;
    if exists {
        return Err(AppError::Conflict(
            "The user or provider subject already has a dedicated identity mapping.".into(),
        ));
    }
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject,recovery) VALUES($1,$2,$3,$4,$5)").bind(Uuid::new_v4()).bind(user).bind(issuer).bind(subject).bind(recovery).execute(&mut *conn).await.map_err(|error| {
        if error.as_database_error().is_some_and(|db|db.code().as_deref()==Some("23505")) { AppError::Conflict("The identity binding changed. Preview the migration again.".into()) } else { AppError::Database(error) }
    })?;
    Ok(())
}
async fn execute(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, user)): Path<(Uuid, Uuid)>,
    Json(i): Json<Execute>,
) -> AppResult<Json<Value>> {
    let z = authorize_identity(&s, &u, org).await?;
    let requested = sqlx::query("SELECT subject,action FROM identity_migration_plans WHERE id_hash=$1 AND session_id=$2 AND user_id=$3 AND org_id=$4 AND issuer=$5 AND expires_at>now()").bind(hash(&i.plan_token)).bind(u.session_id).bind(user).bind(org).bind(&z.config.issuer).fetch_optional(&s.pool).await?.ok_or(AppError::LoginExpired)?;
    // Persist the deterministic target before any provider call; FK checks must run
    // before mutation locks are acquired on the organization and source user.
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'identity.migration.requested',$4)").bind(org).bind(u.user_id).bind(user).bind(json!({"subject":requested.get::<String,_>("subject"),"action":requested.get::<String,_>("action"),"outcome":"requested","correlationId":Uuid::new_v4()})).execute(&s.pool).await?;
    let mut tx = s.pool.begin().await?;
    s.authz
        .check_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let plan=sqlx::query("SELECT * FROM identity_migration_plans WHERE id_hash=$1 AND session_id=$2 AND user_id=$3 AND org_id=$4 AND issuer=$5 AND expires_at>now() FOR UPDATE").bind(hash(&i.plan_token)).bind(u.session_id).bind(user).bind(org).bind(&z.config.issuer).fetch_optional(&mut *tx).await?.ok_or(AppError::LoginExpired)?;
    let source=sqlx::query("SELECT c.password_hash,c.username,c.active,u.name,u.email,u.active AS user_active FROM local_credentials c JOIN users u ON u.id=c.user_id JOIN memberships m ON m.user_id=u.id AND m.org_id=$1 WHERE c.user_id=$2 FOR UPDATE OF c,u").bind(org).bind(user).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let encoded: String = source.get("password_hash");
    if hash(&encoded) != plan.get::<String, _>("credential_fingerprint")
        || !source.get::<bool, _>("active")
        || !source.get::<bool, _>("user_active")
    {
        return Err(AppError::Conflict(
            "The source account changed. Preview the migration again.".into(),
        ));
    }
    let subject: String = plan.get("subject");
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM external_identities WHERE issuer=$1 AND (user_id=$2 OR subject=$3))",
    ).bind(&z.config.issuer).bind(user).bind(&subject).fetch_one(&mut *tx).await?;
    if exists {
        return Err(AppError::Conflict(
            "The user or provider subject already has a dedicated identity mapping.".into(),
        ));
    }
    let action: String = plan.get("action");
    if action == "import" {
        if std::env::var("STUDIO_IDENTITY_HASH_IMPORT_ENABLED")
            .ok()
            .as_deref()
            != Some("true")
            || !import_supported(&encoded)
        {
            return Err(AppError::Unavailable("Hash import requires approved dedicated identity verifier configuration. Use explicit identity binding and recovery if import is unavailable.".into()));
        }
        // v4.20.0 still supports AddHumanUser with HashedPassword.hash. The hash is
        // read under lock, never returned or logged, and remains in the original row.
        let email: Option<String> = source.get("email");
        let email = email.ok_or_else(|| {
            AppError::Invalid(
                "Provide an identity through the recovery path for accounts without an email."
                    .into(),
            )
        })?;
        let body = json!({"userId":subject,"username":source.get::<String,_>("username"),"organization":{"orgId":z.config.org_id},"profile":{"givenName":source.get::<String,_>("name"),"familyName":"Member"},"email":{"email":email,"returnCode":{}},"hashedPassword":{"hash":encoded,"changeRequired":false}});
        if z.request(HttpMethod::POST, "/v2/users/human", Some(body))
            .await
            .is_err()
        {
            return Err(AppError::Conflict(format!(
                "Identity import did not confirm completion. The original account is preserved. Inspect dedicated subject {subject} before retrying; bind it explicitly if creation completed."
            )));
        }
    }
    remote_subject(&z, &subject).await?;
    install_mapping(
        &mut tx,
        user,
        &z.config.issuer,
        &subject,
        plan.get::<bool, _>("recovery"),
    )
    .await?;
    sqlx::query("DELETE FROM identity_migration_plans WHERE id_hash=$1")
        .bind(hash(&i.plan_token))
        .execute(&mut *tx)
        .await?;
    crate::authz::Authorization::bump_in_tx(&mut tx,org,u.user_id,user,"identity.migration.completed",json!({"subject":subject,"action":action,"preservedUserId":user,"legacyCredentialsPreserved":true,"outcome":"success","correlationId":Uuid::new_v4()})).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"userId":user,"subject":subject,"legacyCredentialsPreserved":true}),
    ))
}
