use super::*;

fn definition() -> Definition {
    serde_json::from_value(json!({"name":"Lock errors","projectId":Uuid::new_v4(),"agentId":Uuid::new_v4(),"environment":"production","service":"tenant-manager","kind":"log_count","message":"lock retained","threshold":0,"windowSeconds":60,"durationSeconds":0,"enabled":true})).unwrap()
}

#[test]
fn validates_condition_and_destination_boundaries() {
    let value = definition();
    assert!(value.validate().is_ok());
    let invalid = [
        Definition {
            window_seconds: 0,
            ..value.clone()
        },
        Definition {
            duration_seconds: 61,
            ..value.clone()
        },
        Definition {
            threshold: f64::NAN,
            ..value.clone()
        },
        Definition {
            destination_id: Some(Uuid::new_v4()),
            ..value.clone()
        },
        Definition {
            message: None,
            ..value.clone()
        },
        Definition {
            status_code: Some(423),
            ..value.clone()
        },
        Definition {
            agent_id: None,
            ..value.clone()
        },
    ];
    for value in invalid {
        assert!(value.validate().is_err());
    }
    assert!(
        Definition {
            kind: Kind::HttpStatusCount,
            message: None,
            status_code: Some(423),
            ..value
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn configuration_does_not_serialize_operation_identity() {
    let value = Definition {
        operation_id: Some(Uuid::new_v4()),
        ..definition()
    };
    assert!(json!(value).get("operationId").is_none());
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; migrated isolated schema and HTTP receiver"]
async fn postgres_alert_retry_scope_and_edit() -> anyhow::Result<()> {
    studio_db::test_util::isolated("alert_workflow", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        routing::post,
    };
    use chrono::{TimeDelta, Timelike};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;
    let config = crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:18760".parse()?,
        database_url: "test-only".into(),
        public_origin: "http://localhost:18760".into(),
        web_dir: "/nonexistent".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "alerts-smoke".into(),
        smoke_token: Some("alerts-smoke-secret-with-32-characters".into()),
        local_container: false,
        harness_service_secret: None,
        agent_oauth_clients: vec![],
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let app = crate::router(state.clone());
    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header(
                    "x-studio-smoke-token",
                    "alerts-smoke-secret-with-32-characters",
                )
                .body(Body::from(
                    json!({"identity":"alerts-smoke-owner"}).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|h| {
            h.to_str()
                .ok()
                .filter(|s| s.contains("studio-session-"))
                .map(|s| s.split(';').next().unwrap().to_owned())
        })
        .unwrap();
    let session = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/auth/session")
                .header("cookie", cookie)
                .body(Body::empty())?,
        )
        .await?;
    let session: Value = serde_json::from_slice(&to_bytes(session.into_body(), 100000).await?)?;
    let actor: Uuid = session["user"]["id"].as_str().unwrap().parse()?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .unwrap()
        .parse()?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Alert test','alert-test','tenant','backend')").bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(actor).execute(&pool).await?;
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let receiver = Router::new().route(
        "/",
        post({
            let seen = seen.clone();
            move |headers: axum::http::HeaderMap, body: String| {
                let seen = seen.clone();
                async move {
                    let mut deliveries = seen.lock().unwrap();
                    deliveries.push((
                        headers.get("webhook-id").unwrap().to_str().unwrap().into(),
                        body,
                    ));
                    if deliveries.len() <= 4 {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    }
                }
            }
        }),
    );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", socket.local_addr()?);
    let http = tokio::spawn(async move { axum::serve(socket, receiver).await.unwrap() });
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-studio-test-secret-for-column-sealing",
            );
        }
    }
    let destination = Uuid::new_v4();
    sqlx::query("INSERT INTO alert_destinations(id,actor_id,name,url,headers,signing_secret,request_hash) VALUES($1,$2,'Test bot',$3,'{}',$4,'fixture')").bind(destination).bind(actor).bind(url).bind(format!("whsec_{}",base64::Engine::encode(&base64::engine::general_purpose::STANDARD,[5u8;32]))).execute(&pool).await?;
    studio_core::column_seal::backfill(&pool, None).await?;
    #[derive(Clone, Copy)]
    enum Evaluation {
        Unavailable,
        Empty,
        Observed(f64),
        /// The product and system counts; none where Signals has no such source.
        Scoped(Option<f64>, Option<f64>),
    }
    let evaluation = Arc::new(Mutex::new(Evaluation::Unavailable));
    let queries = Arc::new(Mutex::new(Vec::<Value>::new()));
    let evaluator = Router::new().route(
        "/v1/telemetry/alerts/evaluate",
        post({
            let queries = queries.clone();
            let evaluation = evaluation.clone();
            move |axum::Json(body): axum::Json<Value>| {
                let queries = queries.clone();
                let evaluation = evaluation.clone();
                async move {
                    queries.lock().unwrap().push(body.clone());
                    let mode = *evaluation.lock().unwrap();
                    let mode = match mode {
                        Evaluation::Scoped(product, system) => {
                            let count = if body["scope"] == "product" { product } else { system };
                            let Some(count) = count else {
                                return (
                                    StatusCode::CONFLICT,
                                    axum::Json(json!({"error":"telemetry_source_unavailable"})),
                                );
                            };
                            Evaluation::Observed(count)
                        }
                        mode => mode,
                    };
                    match mode {
                        Evaluation::Scoped(..) => unreachable!("resolved above"),
                        Evaluation::Unavailable => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            axum::Json(json!({"error":"Alert evaluation is temporarily unavailable."})),
                        ),
                        Evaluation::Empty => (
                            StatusCode::OK,
                            axum::Json(json!({"value":0,"observed":false,"start":body["start"],"end":body["end"]})),
                        ),
                        Evaluation::Observed(value) => (
                            StatusCode::OK,
                            axum::Json(json!({"value":value,"observed":true,"start":body["start"],"end":body["end"]})),
                        ),
                    }
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let evaluation_url = format!("http://{}", listener.local_addr()?);
    let evaluation_server =
        tokio::spawn(async move { axum::serve(listener, evaluator).await.unwrap() });
    let identity = tempfile::NamedTempFile::new()?;
    std::fs::write(identity.path(),json!({"issuer":"https://identity.example","subject":"studio","audience":"studio","client_id":"studio","client_secret_file":"/tmp/unused","introspection_client_id":"studio","introspection_client_secret_file":"/tmp/unused","scopes":["openid"]}).to_string())?;
    unsafe {
        std::env::set_var("SYSTEM_SERVICE_IDENTITY_FILE", identity.path());
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
        std::env::set_var("STUDIO_SIGNALS_URL", &evaluation_url);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON",json!({"backend":{"organizationId":org,"tenantId":"tenant","signalsToken":"test-operator-token"}}).to_string());
    }
    let input = Definition {
        operation_id: Some(Uuid::new_v4()),
        project_id: project,
        agent_id: None,
        destination_id: Some(destination),
        ..definition()
    };
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let saved = create(State(state.clone()), user, Json(input.clone())).await?;
    let saved: Value = serde_json::from_slice(&to_bytes(saved.into_body(), 100000).await?)?;
    assert_eq!(saved["id"], json!(input.operation_id.unwrap()));
    assert!(saved.get("url").is_none());
    assert!(saved.get("headers").is_none());
    let again = create(State(state.clone()), user, Json(input.clone())).await?;
    assert_eq!(again.status(), StatusCode::OK);
    assert!(authorize(&state, Uuid::new_v4(), &input).await.is_err());
    let id = input.operation_id.unwrap();
    let latest = chrono::Utc::now()
        .with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap();
    let delivery_error = || async {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT last_delivery_error FROM telemetry_alerts WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
    };
    // Failed and empty evaluations remain visible until an observed window succeeds.
    assert!(worker::evaluate(&state, id, latest).await.is_err());
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some("Studio could not evaluate this alert. It will retry.")
    );
    *evaluation.lock().unwrap() = Evaluation::Observed(0.0);
    worker::evaluate(&state, id, latest).await?;
    assert_eq!(delivery_error().await?, None);
    *evaluation.lock().unwrap() = Evaluation::Empty;
    worker::evaluate(&state, id, latest + TimeDelta::minutes(1)).await?;
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some("Telemetry has no observations for this alert window.")
    );
    *evaluation.lock().unwrap() = Evaluation::Observed(0.0);
    worker::evaluate(&state, id, latest + TimeDelta::minutes(2)).await?;
    assert_eq!(delivery_error().await?, None);
    let deliveries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM telemetry_alert_deliveries WHERE alert_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        deliveries, 0,
        "Healthy evidence does not need a notification to clear evaluation warnings"
    );
    // A retention-gap warning also ends at the next complete observed window.
    sqlx::query("UPDATE telemetry_alerts SET last_evaluated_at=$2 WHERE id=$1")
        .bind(id)
        .bind(latest - TimeDelta::days(30))
        .execute(&pool)
        .await?;
    worker::evaluate(&state, id, latest + TimeDelta::minutes(3)).await?;
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some("Evaluation resumed after a gap beyond telemetry retention.")
    );
    worker::evaluate(&state, id, latest + TimeDelta::minutes(3)).await?;
    assert_eq!(delivery_error().await?, None);
    *evaluation.lock().unwrap() = Evaluation::Observed(1.0);
    worker::evaluate(&state, id, latest + TimeDelta::minutes(4)).await?;
    {
        let queries = queries.lock().unwrap();
        assert_eq!(queries.len(), 6);
        assert!(queries.iter().all(|query| query["scope"] == "product"));
        assert!(queries.iter().all(|query| query["project_id"] == "backend"));
    }
    let lease = Uuid::new_v4();
    sqlx::query("UPDATE telemetry_alerts SET lease_id=$2 WHERE id=$1")
        .bind(id)
        .bind(lease)
        .execute(&pool)
        .await?;
    let row = sqlx::query("SELECT * FROM telemetry_alerts WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    worker::commit(
        &state,
        &row,
        &input,
        lease,
        latest + TimeDelta::minutes(4),
        1.0,
    )
    .await?;
    let delivery: Uuid =
        sqlx::query_scalar("SELECT id FROM telemetry_alert_deliveries WHERE alert_id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    // An unfinished process's lease expires; the next process resumes the same persisted ID.
    sqlx::query("UPDATE telemetry_alert_deliveries SET lease_id=$2,lease_until=now()-interval '1 minute',attempts=1 WHERE id=$1").bind(delivery).bind(Uuid::new_v4()).execute(&pool).await?;
    worker::deliver(&state, delivery, &crate::webhooks::Sender::loopback()).await?;
    assert_eq!(seen.lock().unwrap().len(), 4);
    let pending: String =
        sqlx::query_scalar("SELECT state FROM telemetry_alert_deliveries WHERE id=$1")
            .bind(delivery)
            .fetch_one(&pool)
            .await?;
    assert_eq!(pending, "pending");
    let failed_delivery = delivery_error()
        .await?
        .expect("The failed webhook delivery needs a warning");
    // Evaluation cannot overwrite a real delivery failure, even when evaluation also
    // fails, sees no observations, resumes after a gap, or subsequently recovers.
    *evaluation.lock().unwrap() = Evaluation::Unavailable;
    assert!(
        worker::evaluate(&state, id, latest + TimeDelta::minutes(5))
            .await
            .is_err()
    );
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some(failed_delivery.as_str())
    );
    *evaluation.lock().unwrap() = Evaluation::Empty;
    worker::evaluate(&state, id, latest + TimeDelta::minutes(5)).await?;
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some(failed_delivery.as_str())
    );
    sqlx::query("UPDATE telemetry_alerts SET last_evaluated_at=$2 WHERE id=$1")
        .bind(id)
        .bind(latest - TimeDelta::days(30))
        .execute(&pool)
        .await?;
    worker::evaluate(&state, id, latest + TimeDelta::minutes(6)).await?;
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some(failed_delivery.as_str())
    );
    *evaluation.lock().unwrap() = Evaluation::Observed(1.0);
    worker::evaluate(&state, id, latest + TimeDelta::minutes(6)).await?;
    assert_eq!(
        delivery_error().await?.as_deref(),
        Some(failed_delivery.as_str())
    );
    sqlx::query("UPDATE telemetry_alert_deliveries SET next_attempt_at=now()-interval '1 minute' WHERE id=$1").bind(delivery).execute(&pool).await?;
    worker::deliver(&state, delivery, &crate::webhooks::Sender::loopback()).await?;
    assert_eq!(seen.lock().unwrap().len(), 5);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|row| row.0 == delivery.to_string())
    );
    let outcome: String =
        sqlx::query_scalar("SELECT state FROM telemetry_alert_deliveries WHERE id=$1")
            .bind(delivery)
            .fetch_one(&pool)
            .await?;
    assert_eq!(outcome, "delivered");
    assert_eq!(
        delivery_error().await?,
        None,
        "A successful delivery clears its own warning"
    );
    // A project with its own Signals connection holds the platform's records and its
    // applications'. A rule there counts both, and either may have no source yet.
    unsafe {
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON",json!({"backend":{"organizationId":org,"tenantId":"tenant","signalsToken":"signals","signalsConnection":{"studioProjectId":project,"url":evaluation_url,"token":"platform"}}}).to_string());
    }
    queries.lock().unwrap().clear();
    for (minutes, product, system, fires) in [
        (7, None, Some(0.0), false),
        (8, None, Some(1.0), true),
        (9, Some(0.0), Some(0.0), false),
        (10, Some(1.0), Some(0.0), true),
        (11, Some(0.0), None, false),
    ] {
        *evaluation.lock().unwrap() = Evaluation::Scoped(product, system);
        worker::evaluate(&state, id, latest + TimeDelta::minutes(minutes)).await?;
        let firing: bool = sqlx::query_scalar("SELECT firing FROM telemetry_alerts WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(firing, fires, "product {product:?}, system {system:?}");
        let scopes: Vec<Value> = std::mem::take(&mut *queries.lock().unwrap())
            .iter()
            .map(|query| query["scope"].clone())
            .collect();
        assert_eq!(scopes, ["product", "system"]);
    }
    *evaluation.lock().unwrap() = Evaluation::Scoped(None, None);
    assert!(
        worker::evaluate(&state, id, latest + TimeDelta::minutes(12))
            .await
            .is_err()
    );
    // A saved edit cancels an old, pending revision before it can send.
    let old = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO telemetry_alert_deliveries(id,alert_id,revision,payload) VALUES($1,$2,1,'{}')",
    )
    .bind(old)
    .bind(id)
    .execute(&pool)
    .await?;
    update(
        State(state.clone()),
        user,
        Path(id),
        Json(Definition {
            enabled: false,
            ..input
        }),
    )
    .await?;
    worker::deliver(&state, old, &crate::webhooks::Sender::loopback()).await?;
    assert_eq!(seen.lock().unwrap().len(), 5);
    evaluation_server.abort();
    unsafe {
        std::env::remove_var("SYSTEM_SERVICE_IDENTITY_FILE");
        std::env::remove_var("STUDIO_HARNESS_URL");
        std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET");
        std::env::remove_var("STUDIO_SIGNALS_URL");
        std::env::remove_var("STUDIO_BACKEND_CREDENTIALS_JSON");
    }
    http.abort();
    Ok(())
}
