use super::super::{ExecutionContext, coordination as c, knowledge as store};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConnectionRequest {
    operation_id: String,
    project_id: Uuid,
    ownership: String,
    provider: String,
}
fn connection_projection(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"projectId":row.get::<Uuid,_>("project_id"),"ownership":row.get::<String,_>("ownership"),"provider":row.get::<String,_>("provider"),"state":row.get::<String,_>("state"),"expiresAt":row.get::<chrono::DateTime<chrono::Utc>,_>("expires_at"),"connectionId":row.get::<Option<Uuid>,_>("connection_id"),"humanAuthorizationRequired":true})
}
pub(super) async fn request_connection(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: ConnectionRequest = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid("Select a project, connection ownership and provider.".into())
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let personal = input.ownership == "personal";
    if !["personal", "organization"].contains(&input.ownership.as_str())
        || !(if personal {
            ["claude", "openai", "grok", "other"].contains(&input.provider.as_str())
        } else {
            input.provider == "email"
        })
    {
        return Err(AppError::Invalid(
            "Choose an existing personal agent or organization channel provider.".into(),
        ));
    }
    // Personal account authorization must not be discussed in a shared agent context.
    if personal && ctx.audience.iter().any(|id| *id != ctx.actor_id) {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    store::guard(state, &mut tx, ctx, input.project_id, "read", true).await?;
    let project: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(input.project_id)
            .bind(ctx.organization_id)
            .fetch_one(&mut *tx)
            .await?;
    if !project {
        return Err(AppError::NotFound);
    }
    let hash = c::digest(&args)?;
    if let Some(row)=sqlx::query("SELECT * FROM intelligence_connection_requests WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(ctx.organization_id).bind(ctx.actor_id).bind(&input.operation_id).fetch_optional(&mut *tx).await? {
        if row.get::<String,_>("request_hash")!=hash{return Err(AppError::Conflict("This operation identifies another connection request.".into()));}
        tx.commit().await?;return Ok(connection_projection(&row));
    }
    let id = Uuid::new_v4();
    let expiry = chrono::Utc::now() + chrono::Duration::days(1);
    sqlx::query("INSERT INTO intelligence_connection_requests(id,org_id,actor_id,project_id,ownership,provider,audience,policy_revision,operation_id,request_hash,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)").bind(id).bind(ctx.organization_id).bind(ctx.actor_id).bind(input.project_id).bind(&input.ownership).bind(&input.provider).bind(&ctx.audience).bind(ctx.policy_revision).bind(&input.operation_id).bind(hash).bind(expiry).execute(&mut *tx).await?;
    super::super::events::emit_in_tx(
        &mut tx,
        ctx.organization_id,
        input.project_id,
        "connection.requested",
        &id.to_string(),
        json!({"requestId":id,"ownership":input.ownership,"provider":input.provider}),
    )
    .await?;
    let row = sqlx::query("SELECT * FROM intelligence_connection_requests WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(connection_projection(&row))
}
pub(super) async fn connection(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let id = store::id(&args, "id")?;
    // Reading a request shares the organization's row; completing or withdrawing one does not.
    let sharing;
    let state = if operation == "connection.get" {
        sharing = state.sharing_revision();
        &sharing
    } else {
        state
    };
    let mut tx = state.pool.begin().await?;
    let row =
        sqlx::query("SELECT * FROM intelligence_connection_requests WHERE id=$1 AND org_id=$2")
            .bind(id)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    let project: Uuid = row.get("project_id");
    let owner: Uuid = row.get("actor_id");
    let personal = row.get::<String, _>("ownership") == "personal";
    store::guard(state, &mut tx, ctx, project, "read", true).await?;
    if personal && (owner != ctx.actor_id || ctx.audience.iter().any(|id| *id != owner)) {
        return Err(AppError::Forbidden);
    }
    if !personal && (operation != "connection.get" || owner != ctx.actor_id) {
        store::guard(
            state,
            &mut tx,
            ctx,
            ctx.organization_id,
            "manage_org",
            false,
        )
        .await?;
    }
    let row = sqlx::query("SELECT * FROM intelligence_connection_requests WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if operation == "connection.get" {
        tx.commit().await?;
        return Ok(connection_projection(&row));
    }
    // Completing a connection is an authenticated human action, never a model action.
    if ctx.conversation_id.is_some() {
        return Err(AppError::Forbidden);
    }
    if row.get::<chrono::DateTime<chrono::Utc>, _>("expires_at") <= chrono::Utc::now()
        || row.get::<i64, _>("policy_revision") != ctx.policy_revision
    {
        return Err(AppError::Conflict(
            "The connection request expired or its authority changed.".into(),
        ));
    }
    let linked = store::id(&args, "connectionId")?;
    if row.get::<String, _>("state") != "pending" {
        if row.get::<String, _>("state") != "authorized"
            || row.get::<Option<Uuid>, _>("connection_id") != Some(linked)
        {
            return Err(AppError::Conflict(
                "This request already has a different outcome.".into(),
            ));
        }
        tx.commit().await?;
        return Ok(connection_projection(&row));
    }
    let provider: String = row.get("provider");
    if personal {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_connections WHERE id=$1 AND actor_id=$2 AND org_id=$3 AND agent_connection_covers(id,$4) AND client_id=$5 AND revoked_at IS NULL AND expires_at>now() AND last_used_at IS NOT NULL)").bind(linked).bind(owner).bind(ctx.organization_id).bind(project).bind(&provider).fetch_one(&mut *tx).await?;
        if !valid {
            return Err(AppError::Conflict(
                "Finish connecting the requested personal account in Settings first.".into(),
            ));
        }
    } else {
        let configured = super::super::channels::configured(linked)?;
        if configured.organization_id != ctx.organization_id || configured.provider != provider {
            return Err(AppError::Forbidden);
        }
        let scope:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND (id=$3 OR project_id=$3))").bind(configured.resource_id).bind(ctx.organization_id).bind(project).fetch_one(&mut *tx).await?;
        let binding:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_channel_bindings WHERE connection_id=$1 AND org_id=$2 AND resource_id=$3 AND provider=$4 AND revoked_at IS NULL)").bind(linked).bind(ctx.organization_id).bind(configured.resource_id).bind(&provider).fetch_one(&mut *tx).await?;
        if !scope || !binding {
            return Err(AppError::Conflict(
                "An administrator must register the configured organization connection first."
                    .into(),
            ));
        }
    }
    for recipient in row.get::<Vec<Uuid>, _>("audience") {
        state
            .authz
            .check_in_tx(&mut tx, recipient, ctx.organization_id, project, "read")
            .await?;
    }
    sqlx::query("UPDATE intelligence_connection_requests SET state='authorized',connection_id=$2,authorized_by=$3 WHERE id=$1").bind(id).bind(linked).bind(ctx.actor_id).execute(&mut *tx).await?;
    super::super::events::emit_in_tx(
        &mut tx,
        ctx.organization_id,
        project,
        "connection.authorized",
        &id.to_string(),
        json!({"requestId":id}),
    )
    .await?;
    let row = sqlx::query("SELECT * FROM intelligence_connection_requests WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(connection_projection(&row))
}
