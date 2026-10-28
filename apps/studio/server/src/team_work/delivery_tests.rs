//! PostgreSQL contract probe, not a model, client or in-sandbox minion scenario.
use super::*;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn ordered_delivery_and_authorized_recovery() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("team_order_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(&pool, url).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}

async fn exercise(pool: &PgPool, url: String) -> anyhow::Result<()> {
    // Exercise the upgrade with outstanding legacy messages, not only empty tables.
    for migration in sqlx::migrate!().iter().filter(|m| m.version < 38) {
        sqlx::raw_sql(&migration.sql).execute(pool).await?;
    }
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "delivery-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Delivery contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let threads = [Uuid::new_v4(), Uuid::new_v4()];
    for thread in threads {
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Delivery','Contract')").bind(thread).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant.id).execute(&mut *tx).await?;
    }
    let legacy = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'legacy message')")
        .bind(legacy)
        .bind(threads[0])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sqlx::raw_sql(include_str!(
        "../../migrations/0038_team_delivery_order.sql"
    ))
    .execute(pool)
    .await?;
    let legacy_state: String =
        sqlx::query_scalar("SELECT failure_code FROM team_deliveries WHERE id=$1")
            .bind(legacy)
            .fetch_one(pool)
            .await?;
    assert_eq!(legacy_state, "legacy_order_unverified");
    // Continue the upgrade through later migrations before exercising current code.
    for migration in sqlx::migrate!().iter().filter(|m| m.version > 38) {
        sqlx::raw_sql(&migration.sql).execute(pool).await?;
    }
    assert!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_optional(pool)
            .await?
            .is_none()
    );
    // This fixture now models a separately reconciled historical receipt.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(legacy)
        .execute(pool)
        .await?;
    let mut tx = pool.begin().await?;
    // Reverse UUID order deliberately; admission sequence must determine delivery.
    let first = Uuid::from_u128(3);
    let second = Uuid::from_u128(1);
    let independent = Uuid::from_u128(2);
    for (delivery, thread) in [
        (first, threads[0]),
        (second, threads[0]),
        (independent, threads[1]),
    ] {
        sqlx::query(
            "INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'immutable message')",
        )
        .bind(delivery)
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let mut owner = pool.begin().await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(&mut *owner)
            .await?
            .get::<Uuid, _>("id"),
        first
    );
    let mut competitor = pool.begin().await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(&mut *competitor)
            .await?
            .get::<Uuid, _>("id"),
        independent
    );
    competitor.rollback().await?;
    // Releasing an uncommitted claim models a disconnected worker before admission.
    owner.rollback().await?;
    let mut recovered = pool.begin().await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(&mut *recovered)
            .await?
            .get::<Uuid, _>("id"),
        first
    );
    recovered.rollback().await?;
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(independent)
        .execute(pool)
        .await?;
    for attempt in 1..=DELIVERY_ATTEMPTS {
        let mut tx = pool.begin().await?;
        record_transient_failure(&mut tx, first, threads[0]).await?;
        tx.commit().await?;
        let row = sqlx::query("SELECT state,attempts FROM team_deliveries WHERE id=$1")
            .bind(first)
            .fetch_one(pool)
            .await?;
        assert_eq!(row.get::<i32, _>("attempts"), attempt);
        assert_eq!(
            row.get::<String, _>("state"),
            if attempt == DELIVERY_ATTEMPTS {
                "exhausted"
            } else {
                "queued"
            }
        );
        assert!(
            sqlx::query(NEXT_DELIVERY)
                .fetch_optional(pool)
                .await?
                .is_none(),
            "delayed/exhausted predecessor blocks its successor"
        );
    }
    let snapshot = status(&state, actor, org, threads[0]).await?;
    assert!(
        snapshot["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == first.to_string() && d["state"] == "exhausted")
    );
    assert!(!snapshot.to_string().contains("immutable message"));
    let retry = json!({"threadId":threads[0],"deliveryId":first,"operationId":"retry-1"});
    let unauthorized_actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Unprivileged teammate')")
        .bind(unauthorized_actor)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(unauthorized_actor)
        .execute(pool)
        .await?;
    let unauthorized = Grant {
        id: Uuid::new_v4(),
        actor_id: unauthorized_actor,
        ..grant.clone()
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract denied',$5,now()+interval '1 hour')")
        .bind(unauthorized.id).bind(unauthorized_actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    assert!(
        external(&state, &unauthorized, "team.retry", &retry)
            .await
            .is_err()
    );
    let outside_scope = Grant {
        project_id: Uuid::new_v4(),
        ..grant.clone()
    };
    assert!(
        external(&state, &outside_scope, "team.retry", &retry)
            .await
            .is_err()
    );
    external(&state, &grant, "team.retry", &retry).await?;
    // A replay cannot refill a retry budget after another failed attempt.
    let mut tx = pool.begin().await?;
    record_transient_failure(&mut tx, first, threads[0]).await?;
    tx.commit().await?;
    external(&state, &grant, "team.retry", &retry).await?;
    let baseline: i32 =
        sqlx::query_scalar("SELECT retry_after_attempt FROM team_deliveries WHERE id=$1")
            .bind(first)
            .fetch_one(pool)
            .await?;
    assert_eq!(baseline, DELIVERY_ATTEMPTS);
    let changed = json!({"threadId":threads[0],"deliveryId":second,"operationId":"retry-1"});
    assert!(matches!(
        external(&state, &grant, "team.retry", &changed).await,
        Err(AppError::Conflict(_))
    ));
    // A blocked predecessor cannot be skipped or revived using transient recovery.
    sqlx::query("UPDATE team_deliveries SET state='blocked' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    assert!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_optional(pool)
            .await?
            .is_none()
    );
    let retry2 = json!({"threadId":threads[0],"deliveryId":first,"operationId":"retry-2"});
    assert!(matches!(
        external(&state, &grant, "team.retry", &retry2).await,
        Err(AppError::Conflict(_))
    ));
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(grant.id)
        .execute(pool)
        .await?;
    assert!(
        external(&state, &grant, "team.retry", &retry)
            .await
            .is_err()
    );
    // Only durable admission of the predecessor releases the next position.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE id=$1")
        .bind(first)
        .execute(pool)
        .await?;
    assert_eq!(
        sqlx::query(NEXT_DELIVERY)
            .fetch_one(pool)
            .await?
            .get::<Uuid, _>("id"),
        second
    );
    Ok(())
}
