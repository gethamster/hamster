//! Organization credentials have their own immutable grant and App vault scope.
use super::*;

pub(super) fn is_organization(row: &PgRow) -> bool {
    row.get::<String, _>("ownership") == "organization"
}

async fn runtime(conn: &mut PgConnection, ctx: &ExecutionContext) -> AppResult<Value> {
    serde_json::to_value(
        super::super::runtime_affinity::conversation_in_tx(
            conn,
            ctx.organization_id,
            ctx.conversation_id.ok_or(AppError::Forbidden)?,
        )
        .await?,
    )
    .map_err(|e| AppError::Internal(e.into()))
}

pub(super) async fn prepare(
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    provider: &Provider,
    binding: Uuid,
) -> AppResult<Uuid> {
    if ctx.audience.is_empty() || ctx.audience.len() > 500 || !ctx.audience.contains(&ctx.actor_id)
    {
        return Err(AppError::Forbidden);
    }
    let owner = runtime(conn, ctx).await?;
    let hash = provider_digest(provider)?;
    let rows = sqlx::query("SELECT * FROM intelligence_organization_outbound_connections WHERE org_id=$1 AND provider_id=$2 AND provider_hash=$3 AND source_id=$4 AND policy_revision=$5 AND runtime_owner=$6 AND state IN('pending','approved') AND expires_at>now() AND $7=ANY(actor_ids) AND $8::uuid[] <@ audience ORDER BY cardinality(audience),cardinality(actor_ids),created_at,id FOR SHARE")
        .bind(ctx.organization_id).bind(&provider.id).bind(&hash).bind(provider.resource_id)
        .bind(ctx.policy_revision).bind(&owner).bind(ctx.actor_id).bind(&ctx.audience)
        .fetch_all(&mut *conn).await?;
    let approved: Vec<_> = rows
        .iter()
        .filter(|r| r.get::<String, _>("state") == "approved")
        .collect();
    if let Some(row) = approved.first() {
        return Ok(row.get("id"));
    }
    if !rows.is_empty() {
        return Err(AppError::Conflict(
            "An organization administrator must finish the original connection request.".into(),
        ));
    }
    let id = Uuid::new_v4();
    let mut audience = ctx.audience.clone();
    audience.sort();
    audience.dedup();
    sqlx::query("INSERT INTO intelligence_organization_outbound_connections(id,org_id,initial_binding_id,provider_id,provider,provider_hash,source_id,actor_ids,audience,policy_revision,runtime_owner,requested_by,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$8,$9,$10,$11,now()+interval '1 hour')")
        .bind(id).bind(ctx.organization_id).bind(binding).bind(&provider.id)
        .bind(serde_json::to_value(provider).map_err(|e|AppError::Internal(e.into()))?)
        .bind(hash).bind(provider.resource_id).bind(audience).bind(ctx.policy_revision)
        .bind(owner).bind(ctx.actor_id).execute(&mut *conn).await?;
    Ok(id)
}

pub(super) async fn valid(
    state: &AppState,
    conn: &mut PgConnection,
    binding: &PgRow,
    provider: &Provider,
    approved: bool,
    allow_denied: bool,
) -> AppResult<String> {
    let ctx = context(binding)?;
    let id: Uuid = binding
        .get::<Option<Uuid>, _>("organization_connection_id")
        .ok_or(AppError::Forbidden)?;
    let row=sqlx::query("SELECT * FROM intelligence_organization_outbound_connections WHERE id=$1 AND org_id=$2 FOR SHARE")
        .bind(id).bind(ctx.organization_id).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    let status: String = row.get("state");
    if provider.ownership != Ownership::Organization
        || row.get::<String, _>("provider_id") != provider.id
        || row.get::<String, _>("provider_hash") != provider_digest(provider)?
        || row.get::<Uuid, _>("source_id") != provider.resource_id
        || row.get::<i64, _>("policy_revision") != ctx.policy_revision
        || row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || row.get::<Value, _>("runtime_owner") != runtime(conn, &ctx).await?
        || !row.get::<Vec<Uuid>, _>("actor_ids").contains(&ctx.actor_id)
        || ctx
            .audience
            .iter()
            .any(|actor| !row.get::<Vec<Uuid>, _>("audience").contains(actor))
        || status == "revoked"
        || !allow_denied && status == "denied"
        || approved && status != "approved"
        || status == "pending"
            && row.get::<Uuid, _>("initial_binding_id") != binding.get::<Uuid, _>("id")
    {
        return Err(AppError::Forbidden);
    }
    if status == "approved" {
        let authorizer: Uuid = row
            .get::<Option<Uuid>, _>("authorized_by")
            .ok_or(AppError::Forbidden)?;
        state
            .authz
            .check_in_tx(
                conn,
                authorizer,
                ctx.organization_id,
                ctx.organization_id,
                "manage_org",
            )
            .await?;
    }
    Ok(status)
}

pub(super) async fn effective_projection(
    state: &AppState,
    conn: &mut PgConnection,
    row: &PgRow,
    provider: &Provider,
) -> AppResult<Value> {
    let mut result = projection(row);
    if is_organization(row) {
        let status = valid(state, conn, row, provider, false, false).await?;
        if row.get::<String, _>("state") == "pending" && status == "approved" {
            result["state"] = json!("approved");
        }
    }
    Ok(result)
}

/// Administration authorizes organization use; it does not grant conversation access.
pub(super) async fn admin(
    state: &AppState,
    conn: &mut PgConnection,
    actor: Uuid,
    row: &PgRow,
) -> AppResult<()> {
    state
        .authz
        .check_in_tx(
            conn,
            actor,
            row.get("org_id"),
            row.get("org_id"),
            "manage_org",
        )
        .await
}

/// Administrators review the frozen recipients, never the private source content.
pub(super) async fn review(conn: &mut PgConnection, row: &PgRow) -> AppResult<Value> {
    let grant=sqlx::query("SELECT audience,actor_ids,expires_at FROM intelligence_organization_outbound_connections WHERE id=$1 AND org_id=$2")
        .bind(row.get::<Option<Uuid>,_>("organization_connection_id")).bind(row.get::<Uuid,_>("org_id"))
        .fetch_one(&mut *conn).await?;
    let audience: Vec<Uuid> = grant.get("audience");
    let people:Vec<(Uuid,String)>=sqlx::query_as("SELECT id,coalesce(nullif(name,''),'Organization member') FROM users WHERE id=ANY($1) ORDER BY id")
        .bind(&audience).fetch_all(&mut *conn).await?;
    Ok(
        json!({"actorIds":grant.get::<Vec<Uuid>,_>("actor_ids"),"audience":people.into_iter().map(|(id,name)|json!({"id":id,"name":name})).collect::<Vec<_>>(),"expiresAt":grant.get::<DateTime<Utc>,_>("expires_at")}),
    )
}

pub(super) async fn respond(
    conn: &mut PgConnection,
    row: &PgRow,
    actor: Uuid,
    decision: &str,
) -> AppResult<()> {
    let id: Uuid = row
        .get::<Option<Uuid>, _>("organization_connection_id")
        .ok_or(AppError::Forbidden)?;
    let grant=sqlx::query("SELECT * FROM intelligence_organization_outbound_connections WHERE id=$1 AND org_id=$2 FOR UPDATE")
        .bind(id).bind(row.get::<Uuid,_>("org_id")).fetch_one(&mut *conn).await?;
    let status: String = grant.get("state");
    if decision == "revoke" {
        sqlx::query("UPDATE intelligence_organization_outbound_connections SET state='revoked',revoked_at=coalesce(revoked_at,now()) WHERE id=$1")
            .bind(id).execute(&mut *conn).await?;
    } else if grant.get::<Uuid, _>("initial_binding_id") == row.get::<Uuid, _>("id") {
        let desired = if decision == "authorize" {
            "approved"
        } else {
            "denied"
        };
        if status == "pending" {
            sqlx::query("UPDATE intelligence_organization_outbound_connections SET state=$2,authorized_by=$3,responded_at=now() WHERE id=$1")
                .bind(id).bind(desired).bind(actor).execute(&mut *conn).await?;
        } else if status != desired {
            return Err(AppError::Conflict(
                "This organization connection already has a different response.".into(),
            ));
        }
    } else if status != "approved" {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
