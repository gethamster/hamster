use super::{config::Provider, oidc::Claims};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::Row;
use uuid::Uuid;

pub async fn admit(
    state: &AppState,
    provider: &Provider,
    claims: &Claims,
) -> AppResult<(Uuid, Uuid)> {
    let bootstrap = state.config.federation.bootstrap_provider == provider.id
        && state.config.bootstrap_subject.as_deref() == Some(&claims.sub);
    let invited: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM federation_invitations WHERE provider=$1 AND issuer=$2 AND subject=$3 AND revoked_at IS NULL) OR ($1='google' AND $2='https://accounts.google.com' AND EXISTS(SELECT 1 FROM browser_invitations WHERE google_subject=$3 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())))")
        .bind(&provider.id).bind(&provider.issuer).bind(&claims.sub).fetch_one(&state.pool).await?;
    if !bootstrap && !invited {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "{}:{}:{}",
            provider.id, provider.issuer, claims.sub
        ))
        .execute(&mut *tx)
        .await?;
    let existing=sqlx::query("SELECT i.id,i.user_id,i.active,u.active AS user_active FROM federation_identities i JOIN users u ON u.id=i.user_id WHERE provider=$1 AND issuer=$2 AND subject=$3")
        .bind(&provider.id).bind(&provider.issuer).bind(&claims.sub).fetch_optional(&mut *tx).await?;
    let (identity, user) = if let Some(row) = existing {
        if !row.get::<bool, _>("active") || !row.get::<bool, _>("user_active") {
            return Err(AppError::Forbidden);
        }
        (row.get::<Uuid, _>("id"), row.get::<Uuid, _>("user_id"))
    } else {
        let identity = Uuid::new_v4();
        let user = Uuid::new_v4();
        let google = if provider.id == "google" && provider.issuer == "https://accounts.google.com"
        {
            Some(claims.sub.as_str())
        } else {
            None
        };
        let row=sqlx::query("INSERT INTO users(id,google_subject,name,email) VALUES($1,$2,$3,$4) ON CONFLICT(google_subject) DO UPDATE SET google_subject=excluded.google_subject RETURNING id,active")
            .bind(user)
            .bind(google)
            .bind(
                claims
                    .name
                    .as_deref()
                    .unwrap_or(concat!(studio_core::product_name!(), " member"))
                    .chars()
                    .take(200)
                    .collect::<String>(),
            )
            .bind(
                claims
                    .email
                    .as_deref()
                    .filter(|_| claims.email_verified == Some(true)),
            )
            .fetch_one(&mut *tx)
            .await?;
        if !row.get::<bool, _>("active") {
            return Err(AppError::Forbidden);
        }
        let user: Uuid = row.get("id");
        sqlx::query("INSERT INTO federation_identities(id,provider,issuer,subject,user_id) VALUES($1,$2,$3,$4,$5)")
            .bind(identity).bind(&provider.id).bind(&provider.issuer).bind(&claims.sub).bind(user).execute(&mut *tx).await?;
        (identity, user)
    };
    tx.commit().await?;
    if bootstrap {
        super::super::bootstrap_once(state, user).await?;
    }
    let mut tx = state.pool.begin().await?;
    let invitations=sqlx::query("SELECT org_id,administrator FROM federation_invitations WHERE provider=$1 AND issuer=$2 AND subject=$3 AND revoked_at IS NULL AND accepted_by IS NULL FOR UPDATE")
        .bind(&provider.id).bind(&provider.issuer).bind(&claims.sub).fetch_all(&mut *tx).await?;
    for invitation in invitations {
        let org: Uuid = invitation.get("org_id");
        install_membership(&mut tx, org, user, invitation.get("administrator")).await?;
        sqlx::query("UPDATE federation_invitations SET accepted_by=$4 WHERE provider=$1 AND issuer=$2 AND subject=$3 AND org_id=$5")
            .bind(&provider.id).bind(&provider.issuer).bind(&claims.sub).bind(user).bind(org).execute(&mut *tx).await?;
    }
    let orgs:Vec<Uuid>=sqlx::query_scalar("SELECT org_id FROM federation_invitations WHERE provider=$1 AND issuer=$2 AND subject=$3 AND revoked_at IS NULL UNION SELECT org_id FROM browser_bootstraps WHERE user_id=$4 AND org_id IS NOT NULL UNION SELECT org_id FROM browser_invitations WHERE $1='google' AND $2='https://accounts.google.com' AND google_subject=$3 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())")
        .bind(&provider.id).bind(&provider.issuer).bind(&claims.sub).bind(user).fetch_all(&mut *tx).await?;
    for org in orgs {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(org)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO federation_grants(identity_id,org_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(identity).bind(org).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok((identity, user))
}

pub async fn install_membership(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    user: Uuid,
    administrator: bool,
) -> AppResult<()> {
    let membership =
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(org)
            .bind(user)
            .execute(&mut *conn)
            .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2) ON CONFLICT DO NOTHING")
        .bind(org).bind(user).execute(&mut *conn).await?;
    // Existing local memberships and their grants remain authoritative.
    if membership.rows_affected() == 0 {
        return Ok(());
    }
    let name = if administrator {
        "Federation administrator"
    } else {
        "Federation member"
    };
    let actions: Vec<String> = if administrator {
        crate::authz::ACTIONS
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    } else {
        vec!["read".into()]
    };
    let role:Uuid=sqlx::query_scalar("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4) ON CONFLICT(org_id,name) DO UPDATE SET name=excluded.name RETURNING id")
        .bind(Uuid::new_v4()).bind(org).bind(name).bind(actions).fetch_one(&mut *conn).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','federation') ON CONFLICT DO NOTHING")
        .bind(Uuid::new_v4()).bind(org).bind(user).bind(role).execute(&mut *conn).await?;
    crate::authz::Authorization::bump_in_tx(
        conn,
        org,
        user,
        org,
        "membership.federation_accept",
        serde_json::json!({}),
    )
    .await?;
    Ok(())
}

pub async fn identity_session_active(
    state: &AppState,
    session: Uuid,
    user: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_sessions s JOIN federation_identities i ON i.id=s.federation_identity JOIN federation_grants g ON g.identity_id=i.id JOIN memberships m ON m.org_id=g.org_id AND m.user_id=i.user_id WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now() AND i.active AND g.active AND m.active AND authz_member_valid(g.org_id,i.user_id) AND (EXISTS(SELECT 1 FROM browser_bootstraps b WHERE b.user_id=i.user_id AND b.org_id=g.org_id) OR EXISTS(SELECT 1 FROM federation_invitations n WHERE n.provider=i.provider AND n.issuer=i.issuer AND n.subject=i.subject AND n.org_id=g.org_id AND n.revoked_at IS NULL) OR (i.provider='google' AND i.issuer='https://accounts.google.com' AND EXISTS(SELECT 1 FROM browser_invitations n WHERE n.google_subject=i.subject AND n.org_id=g.org_id AND n.revoked_at IS NULL AND (n.expires_at IS NULL OR n.expires_at>now())))))")
        .bind(session).bind(user).fetch_one(&state.pool).await?)
}

pub async fn session_response(
    state: &AppState,
    identity: Uuid,
    user: Uuid,
    expires: i64,
    destination: &str,
) -> AppResult<axum::response::Response> {
    super::super::reject_legacy_login()?;
    let token = super::super::random()?;
    let csrf = super::super::random()?;
    let age = expires - chrono::Utc::now().timestamp();
    if age <= 0 || !destination.starts_with('/') || destination.starts_with("//") {
        return Err(AppError::Unauthorized);
    }
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at,federation_identity) VALUES($1,$2,$3,$4,'federation',to_timestamp($5),$6)")
        .bind(Uuid::new_v4()).bind(user).bind(super::super::hash(&token)).bind(csrf).bind(expires as f64).bind(identity).execute(&state.pool).await?;
    let mut result =
        super::super::response(axum::http::StatusCode::SEE_OTHER, serde_json::json!({}));
    result.headers_mut().insert(
        axum::http::header::LOCATION,
        destination.parse().map_err(|_| AppError::Unauthorized)?,
    );
    super::super::set_cookie(state, &mut result, "login", "", 0)?;
    super::super::set_cookie(state, &mut result, "session", &token, age)?;
    Ok(result)
}
