use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    operation_id: String,
    provider_id: String,
}

pub(super) async fn prepare(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Prepare = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Select an approved outbound provider.".into()))?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let provider = configured(&input.provider_id)?;
    if provider.organization_id != ctx.organization_id {
        return Err(AppError::Forbidden);
    }
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    let target = ctx.resource_id.unwrap_or(conversation);
    let owner = if ctx.automation_grant_id.is_some() {
        ctx.initiating_actor_id
    } else {
        ctx.actor_id
    };
    // Initial personal connector qualification is private. Shared delegation needs its own
    // explicit credential-owner audience grant; ordinary work read permission is insufficient.
    if provider.ownership == Ownership::Personal
        && (ctx.audience != vec![owner] || ctx.actor_id != owner)
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    c::authorize(state, &mut tx, ctx, target, "read").await?;
    if !knowledge::valid_source(state, &mut tx, ctx, provider.resource_id).await? {
        return Err(AppError::Forbidden);
    }
    let session:Option<String>=sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND application_id='system-agent'").bind(conversation).bind(ctx.organization_id).fetch_optional(&mut *tx).await?.flatten();
    let session = session.ok_or(AppError::Forbidden)?;
    if let Some(old)=sqlx::query("SELECT * FROM intelligence_outbound_connections WHERE org_id=$1 AND conversation_id=$2 AND operation_id=$3 FOR UPDATE").bind(ctx.organization_id).bind(conversation).bind(&input.operation_id).fetch_optional(&mut *tx).await?{
        if old.get::<String,_>("request_hash")!=c::digest(&args)?{return Err(AppError::Conflict("This operation identifies another connection request.".into()));}
        same_execution(&context(&old)?,ctx)?;
        let provider=guard::valid(state,&mut tx,&old,false).await?;
        let response=native_projection(state,&mut tx,&old,&provider).await?;
        tx.commit().await?;return Ok(response);
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(target)
            .bind(ctx.organization_id)
            .fetch_one(&mut *tx)
            .await?;
    let snapshot = presentation::capture_source_snapshot(
        state,
        &mut tx,
        ctx,
        &json!({"sourceId":provider.resource_id}),
    )
    .await?;
    let invocation: Option<Uuid> = if let Some(grant) = ctx.automation_grant_id {
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM intelligence_invocations WHERE org_id=$1 AND grant_id=$2 AND work_ref->>'conversationId'=$3 AND work_ref->>'sessionId'=$4 AND state='running'").bind(ctx.organization_id).bind(grant).bind(conversation.to_string()).bind(&session).fetch_all(&mut *tx).await?;
        if ids.len() != 1 {
            return Err(AppError::Forbidden);
        }
        Some(ids[0])
    } else {
        None
    };
    let id = Uuid::new_v4();
    let connection = if provider.ownership == Ownership::Organization {
        Some(organization::prepare(&mut tx, ctx, &provider, id).await?)
    } else {
        None
    };
    sqlx::query("INSERT INTO intelligence_outbound_connections(id,org_id,conversation_id,session_id,owner_id,actor_id,target_id,target_version,execution_context,source_snapshot,provider_id,provider,provider_hash,operation_id,request_hash,invocation_id,ownership,organization_connection_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)")
        .bind(id).bind(ctx.organization_id).bind(conversation).bind(session).bind(if connection.is_some(){None}else{Some(owner)}).bind(ctx.actor_id).bind(target).bind(version).bind(serde_json::to_value(ctx).map_err(|e|AppError::Internal(e.into()))?).bind(snapshot).bind(provider.id.clone()).bind(serde_json::to_value(&provider).map_err(|e|AppError::Internal(e.into()))?).bind(provider_digest(&provider)?).bind(input.operation_id).bind(c::digest(&args)?).bind(invocation).bind(if connection.is_some(){"organization"}else{"personal"}).bind(connection).execute(&mut *tx).await?;
    let row = load(&mut tx, id).await?;
    guard::valid(state, &mut tx, &row, false).await?;
    let response = native_projection(state, &mut tx, &row, &provider).await?;
    tx.commit().await?;
    Ok(response)
}
async fn native_projection(
    state: &AppState,
    conn: &mut PgConnection,
    row: &PgRow,
    provider: &Provider,
) -> AppResult<Value> {
    let mut value = organization::effective_projection(state, conn, row, provider).await?;
    value["operationId"] = json!(row.get::<String, _>("operation_id"));
    value["provider"] = row.get("provider");
    value["scope"] = json!(format!("outbound-{}", row.get::<Uuid, _>("id")));
    Ok(value)
}

pub(super) async fn update(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let id = c::id(&args, "bindingId")?;
    let mut tx = state.pool.begin().await?;
    // Acquire the organization's policy serialization lock before the binding row.
    c::authorize(
        state,
        &mut tx,
        ctx,
        ctx.resource_id
            .or(ctx.conversation_id)
            .ok_or(AppError::Forbidden)?,
        "read",
    )
    .await?;
    let row = load(&mut tx, id).await?;
    same_execution(&context(&row)?, ctx)?;
    let provider = guard::valid(
        state,
        &mut tx,
        &row,
        operation == "outbound.verified" || args["phase"] == "use",
    )
    .await?;
    match operation {
        "outbound.challenge" => {
            let address = c::text(&args, "authorizationUrl", 4096)?;
            let authorization = provider_url(address, provider.synthetic)?;
            if authorization.origin()
                != provider_url(&provider.authorization_origin, provider.synthetic)?.origin()
                || authorization.fragment().is_some()
                || !authorization
                    .query_pairs()
                    .any(|(key, value)| key == "state" && value.len() >= 32 && value.len() <= 256)
            {
                return Err(AppError::Forbidden);
            }
            let callback = url::Url::parse(c::text(&args, "callbackUrl", 4096)?)
                .map_err(|_| AppError::Forbidden)?;
            let runtime: String =
                sqlx::query_scalar("SELECT runtime_url FROM agent_conversations WHERE id=$1")
                    .bind(ctx.conversation_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if callback.origin()
                != url::Url::parse(&runtime)
                    .map_err(|_| AppError::Forbidden)?
                    .origin()
                || callback.query().is_some()
                || callback.fragment().is_some()
            {
                return Err(AppError::Forbidden);
            }
            let segments: Vec<_> = callback
                .path_segments()
                .ok_or(AppError::Forbidden)?
                .collect();
            let i = segments
                .iter()
                .rposition(|s| *s == "connections")
                .ok_or(AppError::Forbidden)?;
            let scope = format!("outbound-{id}");
            if segments.len() != i + 5
                || segments[i + 1] != scope
                || segments[i + 2] != "callback"
                || segments[i + 3].is_empty()
                || segments[i + 3].len() > 256
                || segments[i + 4].is_empty()
            {
                return Err(AppError::Forbidden);
            }
            let runtime_url = url::Url::parse(&runtime).map_err(|_| AppError::Forbidden)?;
            let base = runtime_url.path().trim_end_matches('/');
            let named = base.strip_prefix("/eve/").filter(|name| {
                !name.is_empty()
                    && name.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                    })
            });
            let protocol = base
                .strip_prefix("/eve/")
                .and_then(|name| name.strip_suffix("/v1"))
                .filter(|name| {
                    !name.is_empty()
                        && name.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                        })
                });
            let prefix = if named.is_some() {
                format!("{base}/v1/connections/")
            } else if protocol.is_some() {
                format!("{base}/connections/")
            } else {
                format!("{base}/eve/v1/connections/")
            };
            if callback.path()[..callback
                .path()
                .rfind("/connections/")
                .ok_or(AppError::Forbidden)?
                + "/connections/".len()]
                != prefix
            {
                return Err(AppError::Forbidden);
            }
            let attempt = segments[i + 3];
            if let Some(old) = row.get::<Option<String>, _>("attempt_id") {
                if old != attempt
                    || row.get::<Option<String>, _>("authorization_url").as_deref() != Some(address)
                {
                    return Err(AppError::Conflict(
                        "This connection already has another native challenge.".into(),
                    ));
                }
            } else {
                sqlx::query("UPDATE intelligence_outbound_connections SET attempt_id=$2,authorization_url=$3,callback_digest=$4,callback_url=$5 WHERE id=$1").bind(id).bind(attempt).bind(address).bind(c::digest(&json!(callback.as_str()))?).bind(callback.as_str()).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            Ok(
                json!({"challengeUrl":format!("{}/api/v1/outbound-connections/{id}/challenge",state.config.public_origin)}),
            )
        }
        "outbound.verified" => {
            let digest = c::text(&args, "contentDigest", 64)?;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(AppError::Invalid(
                    "Protected content needs its exact digest.".into(),
                ));
            }
            sqlx::query("UPDATE intelligence_outbound_connections SET state='approved',verified_at=coalesce(verified_at,now()),last_content_digest=$2 WHERE id=$1 AND (state='approved' OR ownership='organization' AND state='pending')").bind(id).bind(digest).execute(&mut *tx).await?;
            tx.commit().await?;
            Ok(
                json!({"bindingId":id,"verified":true,"sourceId":provider.resource_id,"synthetic":provider.synthetic,"untrustedContent":true}),
            )
        }
        "outbound.guard" => {
            let result =
                organization::effective_projection(state, &mut tx, &row, &provider).await?;
            tx.commit().await?;
            Ok(result)
        }
        _ => Err(AppError::NotFound),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Resume {
    binding_id: Uuid,
    attempt_id: String,
    callback_url: String,
}
pub(super) async fn resume(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Resume = serde_json::from_value(args).map_err(|_| AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    c::authorize(
        state,
        &mut tx,
        ctx,
        ctx.resource_id
            .or(ctx.conversation_id)
            .ok_or(AppError::Forbidden)?,
        "read",
    )
    .await?;
    let row = load(&mut tx, input.binding_id).await?;
    same_execution(&context(&row)?, ctx)?;
    let provider = guard::valid(state, &mut tx, &row, true).await?;
    if row.get::<Option<String>, _>("attempt_id").as_deref() != Some(&input.attempt_id)
        || row.get::<Option<String>, _>("callback_digest").as_deref()
            != Some(&c::digest(&json!(input.callback_url))?)
    {
        return Err(AppError::Forbidden);
    }
    let result = native_projection(state, &mut tx, &row, &provider).await?;
    tx.commit().await?;
    Ok(result)
}
