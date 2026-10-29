//! Real owning PostgreSQL and signed native transport; no SDK/provider effects.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use chrono::Timelike;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};
use tower::ServiceExt;

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_origin_assigned_decision() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("origin_decision_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone(), url).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn signed(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let id = ctx.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"adam","aud":"foundry-tools","iat":now,"exp":now+60,"sub":format!("foundry:{}:{id}",ctx.organization_id),"organization_id":ctx.organization_id,"actor_id":ctx.actor_id,"conversation_id":id,"session_id":"origin-decision-native"}),
        &jsonwebtoken::EncodingKey::from_secret(
            std::env::var("FOUNDRY_ADAM_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/internal/agent/conversations/{id}/operations"))
                .header("content-type", "application/json")
                .header("x-adam-tool-assertion", token)
                .body(Body::from(
                    json!({"capability":operation,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}
async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let secret = Uuid::new_v4().to_string();
    unsafe {
        std::env::set_var("FOUNDRY_ADAM_SERVICE_SECRET", &secret);
    }
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "origin-decision-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: Some(secret),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let origin = Uuid::new_v4();
    let target = Uuid::new_v4();
    let source = Uuid::new_v4();
    let later_source = Uuid::new_v4();
    let foreign = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Origin decision smoke')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    for (id, kind) in [
        (origin, "conversation"),
        (foreign, "conversation"),
        (target, "thread"),
        (source, "document"),
        (later_source, "document"),
    ] {
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,$3,$4)",
        )
        .bind(id)
        .bind(org)
        .bind(kind)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    }
    for (id, session) in [
        (origin, "origin-decision-native"),
        (foreign, "foreign-native"),
    ] {
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,creator_id,creation_operation,execution_tenant,execution_project,runtime_url,adam_session_id,application_id,application_revision,isolated) VALUES($1,$2,CASE WHEN $5='origin-decision-native' THEN $2::uuid ELSE NULL END,$3,$4,'fixture','chief','http://localhost',$5,'system-agent','fixture',true)").bind(id).bind(org).bind(actor).bind(Uuid::new_v4().to_string()).bind(session).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    sqlx::query("INSERT INTO intelligence_records(resource_id,title,body) VALUES($1,'Frozen evidence','Verified fixture source')").bind(source).execute(&pool).await?;
    let ctx = ExecutionContext {
        conversation_id: Some(origin),
        ..crate::intelligence::browser_context(&state, actor, org, Some(org)).await?
    };
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,1,$4,$5)").bind(org).bind(origin).bind(source).bind(actor).bind(ctx.policy_revision).execute(&pool).await?;
    let deadline = (Utc::now() + chrono::Duration::hours(1))
        .with_nanosecond(0)
        .unwrap();
    let proposal=crate::intelligence::guidance::execute(&state,&ctx,"automation.request",json!({"operationId":"origin-approval-proposal","targetId":target,"targetVersion":1,"action":"release.accept","intent":"invocation","arguments":{"revision":2,"commitSha":"immutable-fixture"},"expiresAt":deadline,"maxInvocations":1,"maxAttempts":1,"maxModelCalls":5,"maxInputBytes":131072,"maxOutputBytes":65536})).await?;
    let human = ExecutionContext {
        conversation_id: None,
        ..ctx.clone()
    };
    let authorized = crate::intelligence::guidance::execute(
        &state,
        &human,
        "automation.authorize",
        json!({"id":proposal["id"],"decision":"authorize"}),
    )
    .await?;
    let invocation = c::id(&authorized["workRef"], "id")?;
    let grant = c::id(&authorized, "grantId")?;
    // Extra observed evidence after proposal approval must stay frozen in decision replay.
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,1,$4,$5)").bind(org).bind(origin).bind(later_source).bind(actor).bind(ctx.policy_revision).execute(&pool).await?;
    let args = json!({"invocationId":invocation,"kind":"approval","respondentId":actor,"question":"Accept immutable fixture revision2?","operationId":"origin-immutable-decision","expiresAt":deadline});
    let (status, created) = signed(&state, &ctx, "decision.create", args.clone()).await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "legitimate signed origin: {status} {created}"
    );
    assert_eq!(
        execute(&state, &ctx, "decision.create", args.clone()).await?,
        created
    );
    let decision = c::id(&created, "id")?;
    let personal = ExecutionContext {
        conversation_id: None,
        resource_id: None,
        ..ctx.clone()
    };
    assert_eq!(
        execute(&state, &personal, "decision.get", json!({"id":decision})).await?,
        created
    );
    sqlx::query("UPDATE resources SET version=2 WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    assert_eq!(
        execute(&state, &personal, "decision.get", json!({"id":decision})).await?,
        created
    );
    sqlx::query("UPDATE resources SET version=1 WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=now() WHERE resource_id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    assert!(
        execute(&state, &personal, "decision.get", json!({"id":decision}))
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=NULL WHERE resource_id=$1")
        .bind(source)
        .execute(&pool)
        .await?;

    assert!(
        execute(
            &state,
            &ctx,
            "decision.consume",
            json!({"id":decision,"invocationId":invocation})
        )
        .await
        .is_err()
    );
    let mut proof = pool.begin().await?;
    assert!(
        c::grant_authorized(&state, &mut proof, &ctx, grant, target, "release.accept")
            .await
            .is_err()
    );
    proof.rollback().await?;
    for denied in [
        ExecutionContext {
            conversation_id: Some(foreign),
            ..ctx.clone()
        },
        ExecutionContext {
            actor_id: Uuid::new_v4(),
            ..ctx.clone()
        },
        ExecutionContext {
            audience: vec![],
            ..ctx.clone()
        },
        ExecutionContext {
            policy_revision: ctx.policy_revision + 1,
            ..ctx.clone()
        },
        ExecutionContext {
            external_grant_id: Some(Uuid::new_v4()),
            ..ctx.clone()
        },
        ExecutionContext {
            capabilities: ctx
                .capabilities
                .iter()
                .filter(|x| x.as_str() != "automation.request")
                .cloned()
                .collect(),
            ..ctx.clone()
        },
    ] {
        assert!(
            execute(&state, &denied, "decision.create", args.clone())
                .await
                .is_err()
        );
    }
    for changed in [source, later_source, target] {
        sqlx::query("UPDATE resources SET version=2 WHERE id=$1")
            .bind(changed)
            .execute(&pool)
            .await?;
        assert!(
            execute(&state, &ctx, "decision.create", args.clone())
                .await
                .is_err()
        );
        sqlx::query("UPDATE resources SET version=1 WHERE id=$1")
            .bind(changed)
            .execute(&pool)
            .await?;
    }
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=now() WHERE resource_id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    assert!(
        execute(&state, &ctx, "decision.create", args.clone())
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=NULL WHERE resource_id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    let original_args: Value =
        sqlx::query_scalar("SELECT arguments FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&pool)
            .await?;
    sqlx::query("UPDATE intelligence_invocations SET arguments='{}' WHERE id=$1")
        .bind(invocation)
        .execute(&pool)
        .await?;
    assert!(
        execute(&state, &ctx, "decision.create", args.clone())
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_invocations SET arguments=$2 WHERE id=$1")
        .bind(invocation)
        .bind(original_args)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(&pool)
        .await?;
    assert!(
        execute(&state, &ctx, "decision.create", args.clone())
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(&pool)
        .await?;
    let request_id = c::id(&proposal, "id")?;
    let original_hash: String =
        sqlx::query_scalar("SELECT request_hash FROM intelligence_automation_requests WHERE id=$1")
            .bind(request_id)
            .fetch_one(&pool)
            .await?;
    sqlx::query(
        "UPDATE intelligence_automation_requests SET request_hash=repeat('0',64) WHERE id=$1",
    )
    .bind(request_id)
    .execute(&pool)
    .await?;
    assert!(
        execute(&state, &ctx, "decision.create", args.clone())
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_automation_requests SET request_hash=$2 WHERE id=$1")
        .bind(request_id)
        .bind(original_hash)
        .execute(&pool)
        .await?;
    let mut substituted = args.clone();
    substituted["operationId"] = json!("another-decision");
    assert!(
        execute(&state, &ctx, "decision.create", substituted)
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM intelligence_decisions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    let attempt: i32 =
        sqlx::query_scalar("SELECT attempts FROM intelligence_invocations WHERE id=$1")
            .bind(invocation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(attempt, 0);
    // Public target access does not disclose the private-source question.
    let bob = Uuid::new_v4();
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outside decision recipient')")
        .bind(bob)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(bob)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$2,'Target-only decision fixture',$3,true)").bind(role).bind(org).bind(crate::authz::ACTIONS).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'allow',false,'manual')").bind(Uuid::new_v4()).bind(org).bind(target).bind(bob).bind(role).execute(&pool).await?;
    let outside = crate::intelligence::browser_context(&state, bob, org, None).await?;
    state.authz.check(bob, org, target, "read").await?;
    assert!(
        execute(&state, &outside, "decision.get", json!({"id":decision}))
            .await
            .is_err()
    );
    // The browser response is private; native results must fit their conversation audience.
    let broader = ExecutionContext {
        audience: vec![actor, bob],
        ..crate::intelligence::browser_context(&state, actor, org, None).await?
    };
    assert_eq!(
        execute(&state, &broader, "decision.get", json!({"id":decision})).await?,
        created
    );
    let native_broader = ExecutionContext {
        conversation_id: Some(origin),
        ..broader.clone()
    };
    assert!(
        execute(
            &state,
            &native_broader,
            "decision.get",
            json!({"id":decision})
        )
        .await
        .is_err()
    );
    // Reading history after a policy change needs fresh source ACLs, not old policy permission.
    let deny = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')").bind(deny).bind(org).bind(source).bind(actor).bind(role).execute(&pool).await?;
    let fresh = crate::intelligence::browser_context(&state, actor, org, None).await?;
    assert!(
        execute(&state, &fresh, "decision.get", json!({"id":decision}))
            .await
            .is_err()
    );
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(deny)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$1 AND subject_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert!(
        execute(&state, &ctx, "decision.create", args)
            .await
            .is_err()
    );
    Ok(())
}
