//! Regression against the real isolated owning PostgreSQL bootstrap, not a mock projection.
use super::*;

pub(super) async fn unknown_without_run(
    state: &AppState,
    ctx: &ExecutionContext,
    claim: &Value,
    active_child: Uuid,
    active_run: &Value,
) -> anyhow::Result<()> {
    let created = native_operation(
        state,
        ctx,
        "workspace.create_thread",
        json!({"operationId":"maintenance-uncertain-child","threadKind":"work",
            "projectId":ctx.resource_id,"parentThreadIds":[],
            "idea":"Preserve an unresolved upstream batch; do not repeat its Build."}),
    )
    .await?;
    let child = c::id(&created, "id")?;
    let operation = "maintenance-old-unknown-build";
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'build',$5,$6,'unknown')")
        .bind(ctx.organization_id)
        .bind(child)
        .bind(ctx.actor_id)
        .bind(operation)
        .bind("a".repeat(64))
        .bind(json!({"synthetic":"old uncertain maintenance submission"}))
        .execute(&state.pool)
        .await?;
    let before = snapshot(state, ctx, c::id(claim, "invocationId")?, operation).await?;
    let bootstrap = crate::intelligence::upstream_maintenance::supervisor::bootstrap(state, ctx)
        .await?
        .unwrap();
    assert_eq!(
        snapshot(state, ctx, c::id(claim, "invocationId")?, operation).await?,
        before,
        "reading uncertainty must not settle an operation or alter authority and usage"
    );
    let work = bootstrap["work"].as_array().unwrap();
    let pending = work
        .iter()
        .find(|row| row["id"] == child.to_string())
        .unwrap();
    assert!(pending["runId"].is_null());
    assert_eq!(
        pending["maintenanceDelivery"]["blockedByUnresolvedOperation"], true,
        "a persisted UNKNOWN Build must be visible even before a backend Run exists"
    );
    assert_eq!(
        pending["maintenanceDelivery"]["ownPendingOperations"],
        json!([{"operationId":operation,"action":"build","state":"unknown"}]),
        "expose only the owning actor's bounded operation identity, not request contents"
    );
    let active = work
        .iter()
        .find(|row| row["id"] == active_child.to_string())
        .unwrap();
    assert_eq!(active["runId"], active_run["runId"]);
    assert_eq!(
        active["maintenanceDelivery"]["blockedByUnresolvedOperation"],
        false
    );
    privacy_and_overflow(state, ctx, child, active_child, operation).await?;
    for required in [
        "never Build or retry a no-Run child",
        "does not duplicate blocked or active work",
        "if eligibility or overlap is uncertain, submit nothing",
        "invocation.finish even when every batch is blocked",
        "blocked-only report may have an empty receiptRefs list",
    ] {
        assert!(
            bootstrap["instructions"]
                .as_str()
                .unwrap()
                .contains(required)
        );
    }
    Ok(())
}

async fn privacy_and_overflow(
    state: &AppState,
    ctx: &ExecutionContext,
    child: Uuid,
    active_child: Uuid,
    original: &str,
) -> anyhow::Result<()> {
    let foreign_actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Synthetic foreign operation actor')")
        .bind(foreign_actor)
        .execute(&state.pool)
        .await?;
    // A different actor's operation still fences a readable child, but its identity is private.
    seed(
        state,
        ctx.organization_id,
        active_child,
        foreign_actor,
        "private-actor-operation",
        "dispatching",
    )
    .await?;
    // Same-org operations on resources outside this project's selected children stay invisible.
    seed(
        state,
        ctx.organization_id,
        ctx.organization_id,
        ctx.actor_id,
        "outside-project-operation",
        "unknown",
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    // The bootstrap owner intentionally reuses slug=workspace; this fixture needs a distinct org.
    let foreign_org = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO organizations(id,name,slug) VALUES($1,'Synthetic foreign organization',$2)",
    )
    .bind(foreign_org)
    .bind(format!("foreign-{foreign_org}"))
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
        .bind(foreign_org)
        .bind(foreign_actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_ne!(foreign_org, ctx.organization_id);
    seed(
        state,
        foreign_org,
        foreign_org,
        foreign_actor,
        "foreign-org-operation",
        "unknown",
    )
    .await?;
    let observed = crate::intelligence::upstream_maintenance::supervisor::bootstrap(state, ctx)
        .await?
        .unwrap();
    let active = observed["work"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == active_child.to_string())
        .unwrap();
    assert_eq!(
        active["maintenanceDelivery"],
        json!({"blockedByUnresolvedOperation":true,"ownPendingOperations":[]})
    );
    let serialized = observed.to_string();
    for secret in [
        "private-actor-operation",
        "outside-project-operation",
        "foreign-org-operation",
        "private synthetic request",
    ] {
        assert!(
            !serialized.contains(secret),
            "operation privacy boundary leaked"
        );
    }
    assert!(!serialized.contains(&foreign_actor.to_string()));
    assert!(!serialized.contains(&foreign_org.to_string()));
    // Overflow is an honest projection hold, not silently dropped pending work.
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) SELECT $1,$2,$3,'maintenance-overflow-'||n,'build',$4,'{}','unknown' FROM generate_series(1,100) n")
        .bind(ctx.organization_id).bind(child).bind(ctx.actor_id).bind("b".repeat(64))
        .execute(&state.pool).await?;
    assert!(matches!(
        crate::intelligence::upstream_maintenance::supervisor::bootstrap(state, ctx).await,
        Err(AppError::Unavailable(_))
    ));
    sqlx::query("DELETE FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id LIKE 'maintenance-overflow-%'")
        .bind(ctx.organization_id).bind(ctx.actor_id).execute(&state.pool).await?;
    let original_state: String = sqlx::query_scalar(
        "SELECT state FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3",
    )
    .bind(ctx.organization_id)
    .bind(ctx.actor_id)
    .bind(original)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(original_state, "unknown");
    Ok(())
}

async fn seed(
    state: &AppState,
    org: Uuid,
    resource: Uuid,
    actor: Uuid,
    operation: &str,
    status: &str,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'build',$5,$6,$7)")
        .bind(org).bind(resource).bind(actor).bind(operation).bind("c".repeat(64))
        .bind(json!({"private":"private synthetic request"})).bind(status)
        .execute(&state.pool).await?;
    Ok(())
}

async fn snapshot(
    state: &AppState,
    ctx: &ExecutionContext,
    invocation: Uuid,
    operation: &str,
) -> anyhow::Result<Value> {
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('invocation',to_jsonb(i),'routine',to_jsonb(r),'grant',to_jsonb(g),'operation',(SELECT to_jsonb(o) FROM backend_operations o WHERE o.org_id=i.org_id AND o.actor_id=i.actor_id AND o.operation_id=$2),'modelCalls',(SELECT COALESCE(jsonb_agg(to_jsonb(m) ORDER BY m.id),'[]'::jsonb) FROM intelligence_model_calls m WHERE m.invocation_id=i.id)) FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id JOIN intelligence_routine_occurrences c ON c.invocation_id=i.id JOIN intelligence_routines r ON r.id=c.routine_id WHERE i.id=$1 AND i.org_id=$3 AND i.actor_id=$4")
        .bind(invocation)
        .bind(operation)
        .bind(ctx.organization_id)
        .bind(ctx.actor_id)
        .fetch_one(&state.pool)
        .await?)
}
