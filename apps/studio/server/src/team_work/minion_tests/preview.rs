//! Thread previews: the current generation's agent declares ports, members who can
//! run the thread open them, their use holds suspension, and a wake restores them.
use super::*;
use crate::team_work::preview::{list, open, resolve};

pub(super) const START: &str = "cd /sandbox/app && npm run dev";

/// The contract thread at its first, active generation.
#[derive(Clone, Copy)]
pub(super) struct Thread {
    pub org: Uuid,
    pub actor: Uuid,
    pub project: Uuid,
    pub thread: Uuid,
    pub conversation: Uuid,
    pub grant: Uuid,
    pub binding: Uuid,
}

fn declare(port: i64, operation: &str) -> Value {
    json!({"operationId":operation,"port":port,"name":"web","start":START})
}

async fn authorize(
    state: &AppState,
    t: &Thread,
    member: Uuid,
    port: Option<u16>,
) -> AppResult<Value> {
    let mut input = json!({"tenant_id":"contract","actor_id":member,"organization_id":t.org,
        "conversation_id":t.conversation,"operation_id":Uuid::new_v4(),"backend_project":null,
        "action":"execute","sandbox_ref":"tm-contract","external_grant_id":null});
    if let Some(port) = port {
        input["port"] = json!(port);
    }
    crate::integrations::sandbox_access::authorize_member(state, "contract", input).await
}

/// Declares, lists, authorizes, resolves and holds; returns the member who can run
/// the thread without having started it.
pub(super) async fn declared(state: &AppState, pool: &PgPool, t: &Thread) -> anyhow::Result<Uuid> {
    let (gen1, _) = active(state, t.binding).await?;
    let delivery = crate::intelligence::ExecutionContext {
        organization_id: t.org,
        actor_id: t.actor,
        initiating_actor_id: t.actor,
        conversation_id: Some(t.conversation),
        audience: vec![t.actor],
        project_id: Some(t.project),
        resource_id: Some(t.thread),
        policy_revision: 0,
        external_grant_id: Some(t.grant),
        capabilities: vec![],
    };
    let opened = open(state, &delivery, &gen1, &declare(3000, "p-1"))
        .await
        .map_err(|error| anyhow::anyhow!("the agent declares a preview: {error:?}"))?;
    assert_eq!(
        (
            &opened["preview"]["active"],
            &opened["preview"]["start"],
            &opened["preview"]["sandboxId"]
        ),
        (&json!(true), &json!(START), &json!("tm-contract"))
    );
    assert!(opened["preview"].get("path").is_none(), "no relay path");
    assert_eq!(
        open(state, &delivery, &gen1, &declare(3000, "p-1")).await?["preview"]["at"],
        opened["preview"]["at"],
        "an operation replays its declaration"
    );
    assert!(matches!(
        open(
            state,
            &delivery,
            &gen1,
            &json!({"operationId":"p-1","port":3000,"name":"api","start":START})
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        open(state, &delivery, &gen1, &declare(3000, "p-2")).await?["preview"]["operationId"],
        "p-1",
        "one preview per generation and port"
    );
    for invalid in [
        declare(80, "p-3"),
        declare(18785, "p-3"),
        json!({"operationId":"p-3","port":3005,"name":"web","start":"npm run dev\nrm -rf /"}),
        json!({"operationId":"p-3","port":3005,"name":"Web"}),
    ] {
        assert!(matches!(
            open(state, &delivery, &gen1, &invalid).await,
            Err(AppError::Invalid(_))
        ));
    }
    open(
        state,
        &delivery,
        &gen1,
        &json!({"operationId":"p-4","port":3001,"name":"api"}),
    )
    .await?;
    for port in 3002..=3003 {
        open(
            state,
            &delivery,
            &gen1,
            &declare(port, &format!("p-{port}")),
        )
        .await?;
    }
    assert!(matches!(
        open(state, &delivery, &gen1, &declare(3004, "p-5")).await,
        Err(AppError::Conflict(_))
    ));
    let ports: Vec<i64> =
        sqlx::query_scalar("SELECT preview_ports FROM team_delivery_bindings WHERE id=$1")
            .bind(t.binding)
            .fetch_one(pool)
            .await?;
    assert_eq!(ports, [3000, 3001, 3002, 3003]);

    // A second member who can run the thread, a reader, and someone outside it.
    let (runner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (user, role) in [
        (runner, Some("Executor")),
        (reader, Some("Viewer")),
        (outsider, None),
    ] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Preview member')")
            .bind(user)
            .execute(pool)
            .await?;
        if let Some(role) = role {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(t.org)
                .bind(user)
                .execute(pool)
                .await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
                .bind(Uuid::new_v4()).bind(t.org).bind(t.thread).bind(user).bind(role).execute(pool).await?;
        }
    }
    let seen = list(state, runner, t.org, t.thread).await?;
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0]["canOpen"], true);
    assert!(
        seen[0].get("start").is_none(),
        "the start command stays the agent's"
    );
    let seen = Box::pin(status(state, reader, t.org, t.thread))
        .await
        .map_err(|error| anyhow::anyhow!("a reader reads the thread: {error:?}"))?;
    assert_eq!(
        (
            &seen["previews"][0]["active"],
            &seen["previews"][0]["canOpen"]
        ),
        (&json!(true), &json!(false)),
        "a reader sees the preview without a link"
    );

    // A delivered thread's conversation carries its execution project, and sandbox
    // access names the sandbox by its provider UUID.
    sqlx::query("UPDATE agent_conversations SET execution_tenant='contract',execution_project='contract' WHERE id=$1")
        .bind(t.conversation)
        .execute(pool)
        .await?;
    let provider_id = |id: String| {
        sqlx::query("WITH b AS (UPDATE team_delivery_bindings SET sandbox_id=$2 WHERE id=$1) UPDATE team_delivery_environments SET sandbox_id=$2 WHERE thread_id=$3")
            .bind(t.binding).bind(id).bind(t.thread)
    };
    provider_id(Uuid::new_v4().to_string())
        .execute(pool)
        .await?;
    let admitted = authorize(state, t, runner, Some(3000))
        .await
        .map_err(|error| anyhow::anyhow!("a runner opens a declared port: {error:?}"))?;
    assert_eq!(
        (
            &admitted["resource_id"],
            &admitted["owner_binding"]["binding_id"]
        ),
        (&json!(t.thread), &json!(t.binding)),
        "a member who can run the thread, not only its starter"
    );
    let used: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT last_preview_at FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(t.thread)
    .fetch_one(pool)
    .await?;
    assert!(used.is_some(), "an authorization with a port records use");
    authorize(state, t, runner, None)
        .await
        .map_err(|error| anyhow::anyhow!("a runner's connection: {error:?}"))?;
    authorize(state, t, t.actor, Some(3001))
        .await
        .map_err(|error| anyhow::anyhow!("the starter opens a declared port: {error:?}"))?;
    for (member, port, why) in [
        (runner, Some(18785), "the agent's own port"),
        (runner, Some(4000), "an undeclared port"),
        (reader, Some(3000), "a reader"),
        (reader, None, "a reader's connection"),
        (outsider, Some(3000), "an outsider"),
    ] {
        assert!(
            authorize(state, t, member, port).await.is_err(),
            "{why} is refused"
        );
    }
    provider_id("sandbox-a".into()).execute(pool).await?;

    let resolved = resolve(state, runner, t.thread, 3000)
        .await
        .map_err(|error| anyhow::anyhow!("a runner resolves a preview: {error:?}"))?;
    assert_eq!(
        resolved,
        json!({"organization_id":t.org,"conversation_id":t.conversation,"sandbox_name":"tm-contract","ready":true})
    );
    for (member, port) in [(reader, 3000), (outsider, 3000), (runner, 4000)] {
        assert!(matches!(
            resolve(state, member, t.thread, port).await,
            Err(AppError::NotFound)
        ));
    }

    // The hold: used a minute ago holds; 11 minutes ago, or a hold past 60 minutes, does not.
    let request =
        json!({"operationId":"minion-suspend-1","generation":1,"draftCheckpoint":"a".repeat(64)});
    let used = |minutes: i32, held: i32| {
        sqlx::query("UPDATE team_delivery_environments SET last_preview_at=now()-make_interval(mins=>$2),preview_hold_started_at=CASE WHEN $3>0 THEN now()-make_interval(mins=>$3) END WHERE thread_id=$1")
            .bind(t.thread).bind(minutes).bind(held)
    };
    let mut tx = pool.begin().await?;
    used(1, 0).execute(&mut *tx).await?;
    assert!(request_suspension(&mut tx, &gen1, &request).await?);
    assert!(request_suspension(&mut tx, &gen1, &request).await?);
    let (phase, recorded): (String, bool) = sqlx::query_as("SELECT phase,EXISTS(SELECT 1 FROM team_delivery_suspensions s WHERE s.thread_id=e.thread_id) FROM team_delivery_environments e WHERE thread_id=$1")
        .bind(t.thread).fetch_one(&mut *tx).await?;
    assert_eq!(
        (phase.as_str(), recorded),
        ("active", false),
        "a hold records nothing"
    );
    tx.rollback().await?;
    for (minutes, held) in [(11, 0), (1, 61)] {
        let mut tx = pool.begin().await?;
        used(minutes, held).execute(&mut *tx).await?;
        assert!(
            !request_suspension(&mut tx, &gen1, &request).await?,
            "released after {minutes} min idle, {held} min held"
        );
        tx.rollback().await?;
    }
    used(11, 0).execute(pool).await?;
    Ok(runner)
}

/// Opening a preview of a sleeping thread asks for one wake, like a delivery.
pub(super) async fn woken(
    state: &AppState,
    pool: &PgPool,
    t: &Thread,
    runner: Uuid,
) -> anyhow::Result<()> {
    let resolved = resolve(state, runner, t.thread, 3000).await?;
    assert_eq!(resolved["ready"], false);
    assert_eq!(
        desired_of(state, t.thread).await?,
        wants("run", "suspended")
    );
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=NULL WHERE thread_id=$1")
        .bind(t.thread)
        .execute(pool)
        .await?;
    Ok(())
}

/// The owner restarts only the previews that recorded a start command; they end
/// with their generation until its agent declares them again.
pub(super) async fn restored(
    state: &AppState,
    t: &Thread,
    runner: Uuid,
    activation: &Value,
) -> anyhow::Result<()> {
    assert_eq!(
        activation["previews"],
        json!([3000, 3002, 3003].map(|port| json!({"port":port,"name":"web","start":START})))
    );
    assert_eq!(
        activation["session"],
        json!({"organizationId":t.org,"actorId":t.actor,
        "externalGrantId":t.grant,"sessionId":"minion-session"})
    );
    let previews = list(state, runner, t.org, t.thread).await?;
    assert_eq!(previews.len(), 4);
    assert!(
        previews
            .iter()
            .all(|preview| preview["active"] == false && preview["canOpen"] == false),
        "a new generation ends earlier previews: {previews:?}"
    );
    let resolved = resolve(state, runner, t.thread, 3000).await?;
    assert_eq!(
        (&resolved["ready"], &resolved["sandbox_name"]),
        (&json!(false), &json!("tm-contract")),
        "a waking preview is starting, not refused"
    );
    Ok(())
}
