use super::*;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, Row, postgres::PgRow};
pub(super) fn projection(row: &PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"provider":row.get::<String,_>("provider"),"ownership":row.get::<String,_>("ownership"),"label":row.get::<String,_>("label"),"revision":row.get::<i64,_>("revision"),"state":row.get::<String,_>("state"),"selected":row.get::<bool,_>("is_default"),"binding":row.get::<Option<Value>,_>("provider_binding")})
}
/// The label a platform connection shows for its provider.
fn platform_label(provider: &str) -> &'static str {
    match provider {
        platform::ROUTER => "Platform OpenRouter",
        "openai.responses" => "Platform OpenAI",
        "google.vertex.chat" => "Google Agent Platform",
        "anthropic.messages" => "Platform Claude",
        // These hosted wires are not given a platform connection today; keep the old label.
        "tuara.chat" | "openai.chat" | "codex.responses" => "Platform Claude",
        other => {
            tracing::warn!(
                provider = other,
                "unknown platform provider; using the Claude platform label"
            );
            "Platform Claude"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::platform_label;

    #[test]
    fn platform_labels_stay_on_todays_names() {
        assert_eq!(platform_label("openrouter.chat"), "Platform OpenRouter");
        assert_eq!(platform_label("openai.responses"), "Platform OpenAI");
        assert_eq!(
            platform_label("google.vertex.chat"),
            "Google Agent Platform"
        );
        assert_eq!(platform_label("anthropic.messages"), "Platform Claude");
        assert_eq!(platform_label("tuara.chat"), "Platform Claude");
    }
}

/// The id of the platform connection Studio adds from its configured binding. A hosted
/// production or release-test tenant's broker entry names the same id at revision 1,
/// computed from the same values, so neither side has to tell the other. The formula is
/// published to the broker side; changing it orphans every existing broker entry. No
/// input can contain `/`: the tenant is letters, digits and `-` (`Config::new`), the
/// organization is printed as a canonical UUID, and providers are fixed dotted names.
pub(super) fn platform_connection_id(tenant: &str, org: Uuid, provider: &str) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("model-connection/{provider}/{tenant}/{org}").as_bytes(),
    )
}

/// An operator who configures a hosted model for this installation has authorized it for
/// the installation's organizations, so an organization starts with that model's platform
/// connection selected. It is created once: an organization that has had a connection for
/// the provider (an administrator may have revoked it) keeps its own choice. The operator's
/// configuration authorizes it, so no person is recorded. Its id is derived, so a database
/// that lost the row adds the same connection again. Returns whether a connection was added.
pub(super) async fn ensure_platform(
    conn: &mut PgConnection,
    tenant: &str,
    provider: &str,
    binding: Option<Value>,
    org: Uuid,
) -> AppResult<bool> {
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3)",
    )
    .bind(org)
    .bind(tenant)
    .bind(provider)
    .fetch_one(&mut *conn)
    .await?;
    if known {
        return Ok(false);
    }
    // Without a configured binding the connection must be enrolled first; a Vertex binding,
    // native or brokered, supplies it.
    let Some(binding) = binding else {
        return Err(ModelRefusal::HostedModelNotEnrolled.into());
    };
    let id = platform_connection_id(tenant, org, provider);
    let added = sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,is_default) VALUES($1,$2,$3,$4,'platform',$5,'active',$6,true) ON CONFLICT DO NOTHING")
        .bind(id).bind(org).bind(tenant).bind(provider).bind(if binding["kind"] == "bedrock" { "Amazon Bedrock" } else { platform_label(provider) }).bind(binding)
        .execute(&mut *conn).await?.rows_affected() == 1;
    if !added {
        // A concurrent first call may have added the same row; that is the normal case.
        let ours: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM model_connections WHERE id=$1 AND org_id=$2 AND tenant_id=$3 AND provider=$4)",
        )
        .bind(id)
        .bind(org)
        .bind(tenant)
        .bind(provider)
        .fetch_one(&mut *conn)
        .await?;
        if ours {
            return Ok(false);
        }
        // Another row holds the derived id or this organization's default for the provider.
        // Only a database change outside Studio's own paths leaves that state.
        tracing::error!(%org, provider, connection = %id, "platform model connection not added: a conflicting row exists");
        return Err(operator_refusal());
    }
    tracing::info!(%org, provider, "added the operator-configured hosted model connection");
    Ok(true)
}
/// Only an operator can repair this organization's platform connection: the documented
/// replacement procedure in docs/native-vertex-models.md.
pub(super) fn operator_refusal() -> AppError {
    ModelRefusal::PlatformConnectionNotAdded.into()
}
pub(super) async fn admin(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    org: Uuid,
) -> AppResult<()> {
    state
        .authz
        .check_in_tx(conn, actor, org, org, "manage_org")
        .await
}
/// Whether a stored connection may still be used. A platform-owned connection is
/// authorized by the installation's operator, who configured or enrolled it, so no
/// person's standing decides it, whoever `authorized_by` records. A customer-owned
/// connection spends the organization's own provider account, so the administrator
/// recorded as its authorizer (its creator, or whoever last selected it) is revalidated
/// on every use, independently of the workload's project grant.
pub(super) async fn authorized(
    state: &AppState,
    conn: &mut PgConnection,
    row: &PgRow,
) -> AppResult<()> {
    if row.get::<String, _>("ownership") == "platform" {
        return Ok(());
    }
    let actor = row
        .get::<Option<Uuid>, _>("authorized_by")
        .ok_or_else(|| super::denied("connection has no authorizer"))?;
    let org = row.get::<Uuid, _>("org_id");
    // Lock the organization row as the caller did. Admission shares it: a second, exclusive
    // lock in the same transaction made two concurrent claims each wait for the other's
    // share, and Postgres ended one as a deadlock (a 500 instead of the claim).
    let authz = crate::authz::Authorization::new(state.pool.clone()).await?;
    let authz = if state.authz.callback_reads() {
        authz.for_callback_reads()
    } else {
        authz
    };
    authz.check_in_tx(conn, actor, org, org, "manage_org").await
}

pub(super) fn validate_enrollment(value: &Value, tenant: &str) -> AppResult<()> {
    if text(value, "tenant_id", 128)? != tenant {
        return Err(AppError::Forbidden);
    }
    route(text(value, "provider", 128)?)?;
    if value["provider"] == super::vertex::PROVIDER && value["ownership"] != "platform" {
        return Err(AppError::Forbidden);
    }
    if !matches!(text(value, "ownership", 16)?, "platform" | "customer")
        || number(value, "connection_revision")? < 1
    {
        return Err(AppError::Forbidden);
    }
    let subject = text(value, "google_subject", 32)?;
    if subject.len() < 10 || !subject.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::Forbidden);
    }
    let enrollment = text(value, "enrollment_id", 128)?;
    if !enrollment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
    {
        return Err(AppError::Forbidden);
    }
    for key in ["exchange_verified_at", "inference_verified_at"] {
        let time = text(value, key, 64)?
            .parse::<DateTime<Utc>>()
            .map_err(|_| AppError::Forbidden)?;
        if time > Utc::now() || time < Utc::now() - chrono::Duration::hours(24) {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}
/// Only an independently authenticated broker can attest an enrollment it actually tested.
pub(super) async fn enroll(
    state: &AppState,
    cfg: &config::Config,
    args: &Value,
) -> AppResult<Value> {
    if text(args, "tenant_id", 128)? != cfg.tenant {
        return Err(AppError::Forbidden);
    }
    let org = id(args, "organization_id")?;
    let connection = id(args, "connection_id")?;
    let provider = text(args, "provider", 128)?;
    let owner = text(args, "ownership", 16)?;
    let revision = number(args, "connection_revision")?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(org)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::Forbidden)?;
    // Lock every hosted enrollment update, including platform entries: customers must
    // never reuse the platform subject or another tenant's subject.
    sqlx::query("SELECT pg_advisory_xact_lock(713502331)")
        .execute(&mut *tx)
        .await?;
    let subject = text(args, "google_subject", 32)?;
    let conflict:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM model_connections WHERE google_subject=$1 AND id<>$2 AND ((ownership='customer' OR $3='customer') AND (org_id<>$4 OR ownership<>$3)))").bind(subject).bind(connection).bind(owner).bind(org).fetch_one(&mut *tx).await?;
    if conflict {
        return Err(AppError::Forbidden);
    }
    let exchange_verified_at = text(args, "exchange_verified_at", 64)?
        .parse::<DateTime<Utc>>()
        .map_err(|_| AppError::Forbidden)?;
    let inference_verified_at = text(args, "inference_verified_at", 64)?
        .parse::<DateTime<Utc>>()
        .map_err(|_| AppError::Forbidden)?;
    let current = sqlx::query("SELECT *, exchange_verified_at=$2 AND inference_verified_at=$3 AS same_verification_times FROM model_connections WHERE id=$1 FOR UPDATE")
        .bind(connection)
        .bind(exchange_verified_at)
        .bind(inference_verified_at)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(row) = &current {
        if row.get::<Uuid, _>("org_id") != org
            || row.get::<String, _>("tenant_id") != cfg.tenant
            || row.get::<String, _>("state") == "revoked"
        {
            return Err(AppError::Forbidden);
        }
        let same_target = row.get::<String, _>("provider") == provider
            && row.get::<String, _>("ownership") == owner
            && row.get::<i64, _>("revision") == revision;
        if row.get::<String, _>("state") == "active" {
            let same_proof = row.get::<Option<String>, _>("enrollment_id").as_deref()
                == Some(text(args, "enrollment_id", 128)?)
                && row.get::<Option<String>, _>("google_subject").as_deref() == Some(subject);
            if same_target
                && same_proof
                && row.get::<Option<bool>, _>("same_verification_times") == Some(true)
            {
                let result = projection(row);
                tx.commit().await?;
                return Ok(result);
            }
            return Err(AppError::Conflict(
                "Enroll a new connection to replace a verified target.".into(),
            ));
        }
        if !same_target {
            return Err(AppError::Forbidden);
        }
    } else if owner != "platform" || revision != 1 || connection.get_version_num() != 4 {
        // A new connection is named by a random (version 4) UUID, never a derived one.
        return Err(AppError::Forbidden);
    }
    validate_enrollment(args, &cfg.tenant)?;
    if current.is_none() {
        sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label) VALUES($1,$2,$3,$4,'platform',$5)").bind(connection).bind(org).bind(&cfg.tenant).bind(provider).bind(platform_label(provider)).execute(&mut *tx).await?;
    }
    let row=sqlx::query("UPDATE model_connections SET state='active',enrollment_id=$2,google_subject=$3,exchange_verified_at=$4,inference_verified_at=$5,updated_at=now() WHERE id=$1 RETURNING *")
 .bind(connection).bind(text(args,"enrollment_id",128)?).bind(subject).bind(exchange_verified_at).bind(inference_verified_at).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(projection(&row))
}
pub(super) async fn valid(
    state: &AppState,
    conn: &mut PgConnection,
    call: &PgRow,
) -> AppResult<PgRow> {
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1 AND org_id=$2 FOR SHARE")
        .bind(call.get::<Uuid, _>("connection_id"))
        .bind(call.get::<Uuid, _>("org_id"))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::Forbidden)?;
    if row.get::<String, _>("tenant_id") != call.get::<String, _>("tenant_id")
        || row.get::<String, _>("provider") != call.get::<String, _>("provider")
        || row.get::<String, _>("state") != "active"
        || row.get::<i64, _>("revision") != call.get::<i64, _>("connection_revision")
        || !row.get::<bool, _>("is_default")
    {
        return Err(AppError::Forbidden);
    }
    authorized(state, conn, &row).await?;
    Ok(row)
}
