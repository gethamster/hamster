//! Exercise real HTTP authentication, PostgreSQL selection and durable native call accounting.
use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;
use tower::ServiceExt;
const AUTH: &str = "isolated-native-existing-service-authority-0000000";
fn config() -> Config {
    Config::new(
        "tenant-fixture".into(),
        Binding {
            project_id: "system-test".into(),
            location: "global".into(),
            model_id: MODEL.into(),
            service_account: "test-vertex@system-test.iam.gserviceaccount.com".into(),
        },
        AUTH.into(),
        super::super::smoke::config().policy,
    )
    .unwrap()
}
async fn post(
    app: &Router,
    path: &str,
    args: Value,
    authority: Option<&str>,
    cookie: &str,
    csrf: &str,
) -> axum::response::Response {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("origin", "http://localhost:18782")
        .header("cookie", cookie)
        .header("x-studio-csrf", csrf);
    if let Some(authority) = authority {
        request = request.header("authorization", format!("Bearer {authority}"));
    }
    app.clone()
        .oneshot(request.body(Body::from(args.to_string())).unwrap())
        .await
        .unwrap()
}
async fn body(response: axum::response::Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
fn reserve(scope: &Value) -> Value {
    json!({"scope":scope,"provider":PROVIDER,"modelId":MODEL,"callId":Uuid::new_v4(),"requestHash":"a".repeat(64),
        "inputBytes":500,"requestedOutputTokens":512})
}
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_native_vertex_connections_and_call_accounting() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("vertex_model_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let options = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(options)
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
    let cfg = config();
    let app = Router::new()
        .merge(crate::auth::router())
        .merge(super::super::routes::router_with_configs(
            None,
            Some(cfg.clone()),
        ))
        .with_state(state.clone());
    let org = id(&session["organizations"][0], "id")?;
    let actor = id(&session["user"], "id")?;
    let csrf = text(&session, "csrfToken", 128)?;
    let scope = super::super::smoke::conversation(&state, actor, org).await?;
    let connection = Uuid::new_v4();
    let endpoint = format!("/api/v1/organizations/{org}/model-connections");
    let listed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&endpoint)
                .header("cookie", &cookie)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = body(listed).await;
    assert_eq!(listed["providers"], json!([PROVIDER]));
    assert_eq!(listed["configured"], true);
    let create = json!({"operationId":connection,"provider":PROVIDER,"label":"Studio Vertex"});
    let initial_policy = execute(&state, &cfg, "budget.policy", &json!({"scope":scope})).await?;
    assert!(initial_policy["connectionId"].as_str().is_some());
    let recorded: Option<Uuid> =
        sqlx::query_scalar("SELECT authorized_by FROM model_connections WHERE id=$1")
            .bind(id(&initial_policy, "connectionId")?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        recorded, None,
        "the operator's configuration, not a person, authorizes the added connection"
    );
    assert_eq!(
        post(&app, &endpoint, create.clone(), None, "", "")
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(&app, &endpoint, create.clone(), None, &cookie, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for (key, value) in [
        ("access_token", json!("must-not-persist")),
        ("binding", cfg.binding.value()?),
        ("inference_verified_at", json!(Utc::now())),
        ("credential_verified_at", json!(Utc::now())),
    ] {
        let mut forged = create.clone();
        forged[key] = value;
        assert_eq!(
            post(&app, &endpoint, forged, None, &cookie, csrf)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    let response = post(&app, &endpoint, create.clone(), None, &cookie, csrf).await;
    assert_eq!(response.status(), StatusCode::OK);
    let created = body(response).await;
    assert_eq!(created["provider"], PROVIDER);
    assert_eq!(created["binding"], cfg.binding.value()?);
    assert!(!created.to_string().contains("access_token"));
    let false_claims:bool=sqlx::query_scalar("SELECT google_subject IS NOT NULL OR exchange_verified_at IS NOT NULL OR inference_verified_at IS NOT NULL OR enrollment_id IS NOT NULL FROM model_connections WHERE id=$1")
        .bind(connection).fetch_one(&pool).await?;
    assert!(
        !false_claims,
        "authorizing a native target must not invent credential/inference evidence"
    );
    assert_eq!(
        post(&app, &endpoint, create, None, &cookie, csrf)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        post(
            &app,
            "/internal/models/vertex/enroll",
            json!({}),
            Some(AUTH),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        execute(&state, &cfg, "budget.policy", &json!({"scope":scope})).await?,
        initial_policy
    );
    let change = format!("/api/v1/organizations/{org}/model-connections/{connection}");
    assert_eq!(
        post(
            &app,
            &change,
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(
            &app,
            &change,
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    let policy = execute(&state, &cfg, "budget.policy", &json!({"scope":scope})).await?;
    assert!(policy["invocationId"].is_null());
    assert!(policy["budgetId"].as_str().is_some());
    assert_eq!(policy["connectionId"], json!(connection));
    let request = reserve(&scope);
    let receipt = execute(&state, &cfg, "budget.reserve", &request).await?;
    assert_eq!(receipt["policy"], policy);
    assert_eq!(receipt["outputTokens"], 512);
    assert!(receipt.get("callPermit").is_none());
    let call = id(&receipt, "callId")?;
    let native: bool = sqlx::query_scalar(
        "SELECT native_call AND lease_id IS NOT NULL FROM model_call_permits WHERE call_id=$1",
    )
    .bind(call)
    .fetch_one(&pool)
    .await?;
    assert!(native);
    assert!(
        execute(&state, &cfg, "budget.reserve", &request)
            .await
            .is_err()
    );
    assert!(
        execute(&state, &cfg, "budget.reserve", &reserve(&scope))
            .await
            .is_err()
    );
    let settlement =
        json!({"scope":scope,"callId":call,"outputBytes":100,"inputTokens":40,"outputTokens":20});
    let mut wrong = settlement.clone();
    wrong["scope"]["sessionId"] = json!("other-session");
    assert!(
        execute(&state, &cfg, "budget.settle", &wrong)
            .await
            .is_err()
    );
    for _ in 0..2 {
        let result = execute(&state, &cfg, "budget.settle", &settlement).await?;
        assert_eq!(result["settled"], true);
        assert_eq!(result["bytesSettled"], true);
        assert_eq!(result["providerBudgetViolation"], false);
    }
    let mut altered = settlement.clone();
    altered["outputBytes"] = json!(101);
    assert!(
        execute(&state, &cfg, "budget.settle", &altered)
            .await
            .is_err()
    );
    let second = execute(&state, &cfg, "budget.reserve", &reserve(&scope)).await?;
    assert_eq!(second["policy"], policy);
    assert_eq!(
        post(
            &app,
            &change,
            json!({"action":"revoke","revision":1}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(
        execute(&state, &cfg, "budget.policy", &json!({"scope":scope}))
            .await
            .is_err()
    );
    assert!(
        execute(&state, &cfg, "budget.reserve", &reserve(&scope))
            .await
            .is_err()
    );
    let finish = json!({"scope":scope,"callId":second["callId"],"outputBytes":90,"inputTokens":30,"outputTokens":10});
    assert_eq!(
        execute(&state, &cfg, "budget.settle", &finish).await?["settled"],
        true
    );
    Ok(())
}

/// The hosted transport: the same configured binding, with the broker claiming calls.
fn brokered() -> Config {
    let mut cfg = config();
    cfg.brokered = true;
    cfg
}
fn brokered_reserve(scope: &Value) -> Value {
    let mut args = reserve(scope);
    args["hostedBroker"] = json!(true);
    args
}
/// An unclaimed permit holds the window's remaining output until it lapses; let it lapse
/// so the next reservation in the same window is admitted.
async fn lapse_unclaimed_permits(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::query("UPDATE model_call_permits SET permit_expires_at=now() WHERE claimed_at IS NULL")
        .execute(pool)
        .await?;
    Ok(())
}

/// The operator's configuration authorizes the platform connection, so no administrator's
/// standing decides whether members can use it: not on the added row, and not on a row
/// that records a person (an administrator's choice, or a row added before Studio
/// stopped recording the first administrator).
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_platform_connection_outlives_every_administrator() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_no_administrator", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let first = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        lapse_unclaimed_permits(&pool).await?;
        sqlx::query("DELETE FROM authz_grants g USING authz_roles r WHERE r.id=g.role_id AND r.org_id=g.org_id AND g.org_id=$1 AND r.name='Admin'")
            .bind(org)
            .execute(&pool)
            .await?;
        // The member keeps working access as a Contributor, which cannot administer.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(actor)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(org)
            .execute(&pool)
            .await?;
        assert!(
            state
                .authz
                .check(actor, org, org, "manage_org")
                .await
                .is_err(),
            "nobody administers the organization"
        );
        for recorded in [None, Some(actor)] {
            sqlx::query("UPDATE model_connections SET authorized_by=$2 WHERE id=$1")
                .bind(id(&first, "connectionId")?)
                .bind(recorded)
                .execute(&pool)
                .await?;
            let next = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
            assert_eq!(next["connectionId"], first["connectionId"]);
            lapse_unclaimed_permits(&pool).await?;
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

async fn connection_rows(
    pool: &PgPool,
    org: Uuid,
) -> anyhow::Result<Vec<(Uuid, String, bool, i64, Option<Uuid>)>> {
    Ok(sqlx::query_as(
        "SELECT id,state,is_default,revision,authorized_by FROM model_connections WHERE org_id=$1 ORDER BY id",
    )
    .bind(org)
    .fetch_all(pool)
    .await?)
}

/// A fresh hosted installation adds the derived connection on its first reserve, active and
/// selected, and reuses it afterwards. A database that lost the row adds the same id again,
/// which is the id the broker's entry already names.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_brokered_first_reserve_adds_the_derived_connection() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_derived_connection", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        for _ in 0..2 {
            let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
            assert_eq!(permit["connectionId"], json!(derived));
            assert_eq!(permit["connectionRevision"], 1);
            lapse_unclaimed_permits(&pool).await?;
            assert_eq!(
                connection_rows(&pool, org).await?,
                vec![(derived, "active".to_owned(), true, 1, None)]
            );
        }
        // The database loses the connection and every call that named it.
        for table in ["model_call_permits", "model_connections"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE org_id=$1"))
                .bind(org)
                .execute(&pool)
                .await?;
        }
        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(derived));
        assert_eq!(
            connection_rows(&pool, org).await?,
            vec![(derived, "active".to_owned(), true, 1, None)]
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The agent's policy read behind a lock held elsewhere answers 503 in about 25 s, inside
/// the agent's 30 s cutoff (local stack, 2026-11-26: it waited past the cutoff).
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_policy_read_behind_a_held_lock_answers_busy_in_time() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_policy_lock_wait", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let args = json!({"scope":scope});
        execute(&state, &cfg, "budget.policy", &args).await?;
        let mut held = pool.begin().await?;
        sqlx::query("LOCK TABLE model_aggregate_budgets IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *held)
            .await?;
        let started = std::time::Instant::now();
        let refused = tokio::time::timeout(
            std::time::Duration::from_secs(35),
            execute(&state, &cfg, "budget.policy", &args),
        )
        .await
        .expect("the policy read stops waiting on its own")
        .expect_err("the lock is still held");
        assert!(matches!(refused, AppError::Unavailable(_)), "{refused:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(28));
        held.rollback().await?;
        execute(&state, &cfg, "budget.policy", &args).await?;
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// An administrator's revocation of the derived connection is the organization's lasting
/// choice: the next reserve neither replaces nor reactivates it.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_brokered_revoked_connection_stays_revoked() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_revoked_connection", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let app = Router::new()
            .merge(crate::auth::router())
            .merge(super::super::routes::router_with_configs(
                Some(cfg.admission.clone()),
                Some(cfg.clone()),
            ))
            .with_state(state.clone());
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        lapse_unclaimed_permits(&pool).await?;
        let revoked = post(
            &app,
            &format!("/api/v1/organizations/{org}/model-connections/{derived}"),
            json!({"action":"revoke","revision":1}),
            None,
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(revoked.status(), StatusCode::OK);
        let refused = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope))
            .await
            .unwrap_err();
        super::super::smoke::assert_refused(refused, "hosted_model_not_turned_on").await;
        assert_eq!(
            connection_rows(&pool, org).await?,
            vec![(derived, "revoked".to_owned(), false, 2, None)]
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The SQL blocks of "Replace an organization's Vertex connection" in
/// docs/native-vertex-models.md, read from the document itself: the read, the deletes and
/// the confirmation, with `<org>` and `<tenant>` filled in.
fn replacement_procedure(org: Uuid, tenant: &str) -> anyhow::Result<Vec<String>> {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../docs/native-vertex-models.md"
    ))?;
    let section = doc
        .split("\n## Replace an organization's Vertex connection\n")
        .nth(1)
        .and_then(|rest| rest.split("\n## ").next())
        .ok_or_else(|| anyhow::anyhow!("the replacement section is missing"))?;
    Ok(section
        .split("```sql\n")
        .skip(1)
        .filter_map(|block| block.split("```").next())
        .map(|block| {
            block
                .replace("'<org>'", &format!("'{org}'"))
                .replace("'<tenant>'", &format!("'{tenant}'"))
        })
        .collect())
}
/// Each statement of one documented block, in order.
fn statements(block: &str) -> impl Iterator<Item = &str> {
    block.split(';').map(str::trim).filter(|s| !s.is_empty())
}

/// The operator replacement in docs/native-vertex-models.md, run as written, on an
/// organization whose selected Vertex row has a random id and a permit (a connection
/// enrolled by hand). Beside it: another organization in the same tenant with its own
/// Vertex row and permit, and a non-Vertex row in the same organization. The read shows
/// exactly the hand-made row and its permit; a permit written for it after the read waits
/// on the lock and is refused; the deletes remove exactly what the read showed and nothing
/// beside it; the next call adds the derived connection, which the confirmation shows.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_operator_replacement_yields_the_derived_connection() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_replacement", 8).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let tenant = cfg.admission.tenant.clone();
        let derived = connections::platform_connection_id(&tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let insert = "INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,is_default) VALUES($1,$2,$3,$4,'platform','Studio Vertex','active',$5,true)";
        // An earlier installation's row: the same binding under a random id, selected.
        let hand = Uuid::new_v4();
        sqlx::query(insert)
            .bind(hand).bind(org).bind(&tenant).bind(PROVIDER).bind(cfg.binding.value()?)
            .execute(&pool).await?;
        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(hand));
        lapse_unclaimed_permits(&pool).await?;
        let call = id(&permit, "callId")?;
        // A copy of that permit, for another organization and connection.
        let copy = "INSERT INTO model_call_permits SELECT (jsonb_populate_record(NULL::model_call_permits, to_jsonb(p) || jsonb_build_object('org_id', $2::uuid, 'connection_id', $3::uuid, 'call_id', gen_random_uuid(), 'permit_hash', md5(random()::text) || md5(random()::text)))).* FROM model_call_permits p WHERE p.call_id = $1";

        // Beside it: a neighbouring organization's Vertex row with a permit, and a
        // non-Vertex row of this organization.
        let neighbour = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Neighbour',$2)")
            .bind(neighbour)
            .bind(format!("neighbour-{}", neighbour.simple()))
            .execute(&pool)
            .await?;
        let neighbours_row = Uuid::new_v4();
        sqlx::query(insert)
            .bind(neighbours_row).bind(neighbour).bind(&tenant).bind(PROVIDER).bind(cfg.binding.value()?)
            .execute(&pool).await?;
        sqlx::query(copy).bind(call).bind(neighbour).bind(neighbours_row).execute(&pool).await?;
        let bystander = Uuid::new_v4();
        sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state) VALUES($1,$2,$3,'openai.responses','platform','OpenAI','pending')")
            .bind(bystander).bind(org).bind(&tenant)
            .execute(&pool).await?;
        let permits = "SELECT count(*) FROM model_call_permits WHERE org_id=$1";
        let held: i64 = sqlx::query_scalar(permits).bind(org).fetch_one(&pool).await?;
        assert_eq!(held, 1);

        let [read, delete, confirm] = <[String; 3]>::try_from(replacement_procedure(org, &tenant)?)
            .map_err(|blocks| anyhow::anyhow!("expected three SQL blocks, found {}", blocks.len()))?;
        let (name, slug): (String, String) =
            sqlx::query_as("SELECT name, slug FROM organizations WHERE id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;

        // Left idle inside the transaction: the session ends by itself and releases the
        // lock, a waiting model call proceeds, and nothing is deleted. The document's
        // statements run unchanged except the idle timeout, shortened from 60 to 3 seconds.
        let documented = "SET LOCAL idle_in_transaction_session_timeout = '60s'";
        assert_eq!(read.matches(documented).count(), 1, "{read}");
        let shortened = read.replace(
            documented,
            "SET LOCAL idle_in_transaction_session_timeout = '3s'",
        );
        let mut idle = pool.acquire().await?.detach();
        for statement in statements(&shortened) {
            sqlx::raw_sql(statement).fetch_all(&mut idle).await?;
        }
        let waiting_call = tokio::spawn({
            let (state, cfg, args) = (state.clone(), cfg.clone(), json!({"scope": scope}));
            async move { execute(&state, &cfg, "budget.policy", &args).await }
        });
        let mut waiting = 0;
        for _ in 0..40 {
            waiting = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE 'SELECT * FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3%'",
            )
            .fetch_one(&pool)
            .await?;
            if waiting == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(waiting, 1, "the organization's model call waits on the locked row");
        let policy = tokio::time::timeout(std::time::Duration::from_secs(15), waiting_call)
            .await??
            .map_err(|error| anyhow::anyhow!("{error:?}"))?;
        assert_eq!(policy["connectionId"], json!(hand), "the call proceeds");
        assert!(
            sqlx::raw_sql("SELECT 1").execute(&mut idle).await.is_err(),
            "the idle session was ended"
        );
        drop(idle);
        let still: i64 = sqlx::query_scalar("SELECT count(*) FROM model_connections WHERE id=$1")
            .bind(hand)
            .fetch_one(&pool)
            .await?;
        assert_eq!(still, 1, "nothing was deleted");
        let held: i64 = sqlx::query_scalar(permits).bind(org).fetch_one(&pool).await?;
        assert_eq!(held, 1, "nothing was deleted");

        let mut conn = pool.acquire().await?;
        let mut shown = Vec::new();
        for statement in statements(&read) {
            shown = sqlx::raw_sql(statement).fetch_all(&mut *conn).await?;
        }
        for (setting, value) in [
            ("idle_in_transaction_session_timeout", "1min"),
            ("lock_timeout", "5s"),
        ] {
            let show = format!("SHOW {setting}");
            let row = sqlx::raw_sql(&show).fetch_one(&mut *conn).await?;
            assert_eq!(
                row.get::<String, _>(0),
                value,
                "{setting} is in force inside the transaction"
            );
        }
        let shown: Vec<_> = shown
            .iter()
            .map(|row| {
                (
                    row.get::<String, _>("name"),
                    row.get::<String, _>("slug"),
                    row.get::<String, _>("tenant_id"),
                    row.get::<Uuid, _>("id"),
                    row.get::<String, _>("provider"),
                    row.get::<String, _>("ownership"),
                    row.get::<String, _>("state"),
                    row.get::<bool, _>("is_default"),
                    row.get::<i64, _>("permits"),
                )
            })
            .collect();
        assert_eq!(
            shown,
            vec![(
                name,
                slug,
                tenant.clone(),
                hand,
                PROVIDER.to_owned(),
                "platform".to_owned(),
                "active".to_owned(),
                true,
                1
            )],
            "the read shows exactly the hand-made row and its permit"
        );

        // A permit for the hand-made row, written after the read: it waits on the lock.
        let late = tokio::spawn({
            let pool = pool.clone();
            async move {
                sqlx::query(copy)
                    .bind(call)
                    .bind(org)
                    .bind(hand)
                    .execute(&pool)
                    .await
            }
        });
        let mut waiting = 0;
        for _ in 0..200 {
            waiting = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE 'INSERT INTO model_call_permits%'",
            )
            .fetch_one(&pool)
            .await?;
            if waiting == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(waiting, 1, "the late permit waits on the locked connection");

        for statement in statements(&delete) {
            sqlx::raw_sql(statement).execute(&mut *conn).await?;
        }
        drop(conn);
        match late.await? {
            Err(sqlx::Error::Database(error)) => {
                assert_eq!(error.code().as_deref(), Some("23503"), "{error}")
            }
            other => panic!("the late permit is refused: {other:?}"),
        }
        let held: i64 = sqlx::query_scalar(permits).bind(org).fetch_one(&pool).await?;
        assert_eq!(held, 0, "exactly what the read showed is gone");
        let kept: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM model_connections WHERE id = ANY($1) ORDER BY id",
        )
        .bind(vec![neighbours_row, bystander])
        .fetch_all(&pool)
        .await?;
        let mut expected = vec![neighbours_row, bystander];
        expected.sort();
        assert_eq!(kept, expected, "nothing beside the read is deleted");
        let neighbours_permits: i64 =
            sqlx::query_scalar(permits).bind(neighbour).fetch_one(&pool).await?;
        assert_eq!(neighbours_permits, 1);

        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(derived));
        assert_eq!(permit["connectionRevision"], 1);
        let confirmed = sqlx::raw_sql(confirm.trim().trim_end_matches(';'))
            .fetch_all(&pool)
            .await?;
        let confirmed: Vec<(Uuid, i64, String, String, bool, Option<Uuid>)> = confirmed
            .iter()
            .map(|row| {
                (
                    row.get("id"),
                    row.get("revision"),
                    row.get("ownership"),
                    row.get("state"),
                    row.get("is_default"),
                    row.get("authorized_by"),
                )
            })
            .collect();
        assert_eq!(
            confirmed,
            vec![(derived, 1, "platform".into(), "active".into(), true, None)]
        );
        let held: i64 = sqlx::query_scalar(permits).bind(org).fetch_one(&pool).await?;
        assert_eq!(held, 1, "only the new call's permit");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Two first calls of one organization at once. Through Studio's callbacks they serialize on
/// the organization's authorization row, which `check_in_tx` locks before the connection is
/// chosen. `ensure_platform` does not rely on that lock: when both transactions pass the
/// existence check before either inserts, one inserts the derived connection and the other's
/// insert adds nothing and finds that row. One row, two successes, no unique violation.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_concurrent_first_calls_share_the_derived_connection() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_first_call_race", 8).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        // Hold back inserts (not reads) so both transactions pass the existence check before
        // either inserts.
        let mut gate = pool.begin().await?;
        sqlx::query("LOCK TABLE model_connections IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *gate)
            .await?;
        let calls: Vec<_> = (0..2)
            .map(|_| {
                let (pool, tenant, binding) = (
                    pool.clone(),
                    cfg.admission.tenant.clone(),
                    cfg.binding.value(),
                );
                tokio::spawn(async move {
                    let mut tx = pool.begin().await?;
                    let added =
                        connections::ensure_platform(&mut tx, &tenant, PROVIDER, Some(binding?), org)
                            .await?;
                    tx.commit().await?;
                    Ok::<bool, AppError>(added)
                })
            })
            .collect();
        let mut waiting = 0;
        for _ in 0..200 {
            waiting = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE 'INSERT INTO model_connections%'",
            )
            .fetch_one(&pool)
            .await?;
            if waiting == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(waiting, 2, "both transactions reach the insert");
        gate.commit().await?;
        let mut added = Vec::new();
        for call in calls {
            added.push(call.await?.map_err(|error| anyhow::anyhow!("{error:?}"))?);
        }
        added.sort();
        assert_eq!(added, [false, true], "one adds the row, the other finds it");
        assert_eq!(
            connection_rows(&pool, org).await?,
            vec![(derived, "active".to_owned(), true, 1, None)]
        );
        // Both callers then use that connection.
        let calls: Vec<_> = (0..2)
            .map(|_| {
                let (state, cfg, args) = (state.clone(), cfg.clone(), json!({"scope": scope}));
                tokio::spawn(async move { execute(&state, &cfg, "budget.policy", &args).await })
            })
            .collect();
        for call in calls {
            let policy = call.await?.map_err(|error| anyhow::anyhow!("{error:?}"))?;
            assert_eq!(policy["connectionId"], json!(derived));
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Chief reserves through the derived connection for every packaged model. A scope that
/// names another agent or a parent session is refused: System has no child sessions.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_brokered_reserve_serves_every_model_role() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_model_roles", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let policy = studio_core::model_access_config::Policy {
            max_calls: 9,
            aggregate: studio_core::model_access_config::Aggregate {
                max_calls: 9,
                ..cfg.admission.policy.aggregate.clone()
            },
            ..cfg.admission.policy.clone()
        };
        let cfg = Config {
            admission: studio_core::model_access_config::Config::new(
                cfg.admission.tenant.clone(),
                AUTH.into(),
                policy,
            )?,
            ..cfg
        };
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let system = super::super::smoke::conversation(&state, actor, org).await?;
        let mut child = system.clone();
        child["sessionId"] = json!(Uuid::new_v4().to_string());
        child["parentSessionId"] = system["rootSessionId"].clone();
        child["parentCallId"] = json!("call-child");
        child["specialist"] = json!("another-agent");
        assert!(matches!(
            crate::intelligence::budgets::scoped(&state, &child).await,
            Err(AppError::Forbidden)
        ));
        for model in studio_core::model_access_vertex_config::MODELS {
            let cfg = Config {
                binding: Binding {
                    model_id: model.into(),
                    ..cfg.binding.clone()
                },
                ..cfg.clone()
            };
            let scope = &system;
            let (scoped, context) = crate::intelligence::budgets::scoped(&state, scope).await?;
            let choice = crate::provider_models::selected(&scoped, &context).await?;
            assert!(choice.is_none(), "no Settings choice applies to {scope}");
            let mut request = brokered_reserve(scope);
            request["modelId"] = json!(model);
            let permit = execute(&state, &cfg, "budget.reserve", &request).await?;
            assert_eq!(permit["connectionId"], json!(derived), "{scope}");
            let binding: Value =
                sqlx::query_scalar("SELECT provider_binding FROM model_connections WHERE id=$1")
                    .bind(derived)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(binding["model_id"], model);
            lapse_unclaimed_permits(&pool).await?;
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A client names a connection with a random (version 4) UUID. A derived (version 5) id,
/// this organization's or another's, is refused, so nobody can take an organization's
/// platform connection id before its first call.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_admin_route_refuses_a_derived_connection_id() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_derived_id_refused", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let app = Router::new()
            .merge(crate::auth::router())
            .merge(super::super::routes::router_with_configs(
                Some(cfg.admission.clone()),
                Some(cfg.clone()),
            ))
            .with_state(state.clone());
        let org = id(&session["organizations"][0], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let endpoint = format!("/api/v1/organizations/{org}/model-connections");
        let other = Uuid::new_v4();
        for (owner, provider) in [
            (org, PROVIDER),
            (other, PROVIDER),
            (other, "openai.responses"),
        ] {
            let derived = connections::platform_connection_id(&cfg.admission.tenant, owner, provider);
            let response = post(
                &app,
                &endpoint,
                json!({"operationId":derived,"provider":PROVIDER,"label":"Taken"}),
                None,
                &cookie,
                csrf,
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                body(response).await["error"],
                "The operation ID must be a random (version 4) UUID. Generate a new one and send the request again."
            );
        }
        // The broker-authenticated enroll route names new connections the same way.
        let mut enrollment = super::super::smoke::enrollment(
            org,
            connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER),
            "platform",
        );
        enrollment["provider"] = json!(PROVIDER);
        assert!(matches!(
            connections::enroll(&state, &cfg.admission, &enrollment).await,
            Err(AppError::Forbidden)
        ));
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM model_connections")
            .fetch_one(&pool)
            .await?;
        assert_eq!(rows, 0);
        let created = post(
            &app,
            &endpoint,
            json!({"operationId":Uuid::new_v4(),"provider":PROVIDER,"label":"Studio Vertex"}),
            None,
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(created.status(), StatusCode::OK);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// When a row Studio did not make holds the organization's derived id, the first call
/// says so instead of adding nothing and failing as if no model were configured.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_occupied_derived_id_is_a_clear_refusal() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_occupied_id", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = brokered();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        // Written outside Studio's paths: the derived id under another placement.
        sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label) VALUES($1,$2,'other-placement',$3,'platform','Foreign row')")
            .bind(derived)
            .bind(org)
            .bind(PROVIDER)
            .execute(&pool)
            .await?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let refused = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope))
            .await
            .unwrap_err();
        super::super::smoke::assert_refused(refused, "platform_connection_not_added").await;
        let ours: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM model_connections WHERE org_id=$1 AND tenant_id=$2",
        )
        .bind(org)
        .bind(&cfg.admission.tenant)
        .fetch_one(&pool)
        .await?;
        assert_eq!(ours, 0);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// The hosted binding (`platform_connection: "derived"`): the broker lists only the derived
/// platform connection.
fn hosted() -> Config {
    let mut cfg = brokered();
    cfg.derived_connection_only = true;
    cfg
}
#[derive(Clone, Default)]
struct Logs(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

/// With the hosted binding, a selected Vertex row other than the derived one gets no permit
/// (the broker would refuse it). The refusal names who can act: an administrator when the
/// derived connection is there to select again, otherwise the operator. Each refusal logs
/// the organization, the selected id and the derived id.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_binding_refuses_a_selection_the_broker_cannot_serve() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("vertex_hosted_selection", 4).await?;
    let pool = scratch.pool();
    let logs = Logs::default();
    let writer = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = hosted();
        let app = Router::new()
            .merge(crate::auth::router())
            .merge(super::super::routes::router_with_configs(
                Some(cfg.admission.clone()),
                Some(cfg.clone()),
            ))
            .with_state(state.clone());
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let tenant = cfg.admission.tenant.clone();
        let derived = connections::platform_connection_id(&tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let insert = "INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,is_default) VALUES($1,$2,$3,$4,'platform','Studio Vertex','active',$5,$6)";
        let refused = |logs: &Logs, selected: Uuid| {
            let line = logs.take();
            assert!(
                line.contains("ERROR")
                    && line.contains("selected Vertex connection is not the derived platform connection")
                    && line.contains(&format!("org={org}"))
                    && line.contains(&format!("selected={selected}"))
                    && line.contains(&format!("derived={derived}")),
                "{line}"
            );
        };
        let permits = "SELECT count(*) FROM model_call_permits WHERE org_id=$1";

        // A hand-enrolled row, and no derived row: only the operator can act.
        let hand = Uuid::new_v4();
        sqlx::query(insert)
            .bind(hand).bind(org).bind(&tenant).bind(PROVIDER).bind(cfg.binding.value()?).bind(true)
            .execute(&pool).await?;
        logs.take();
        let error = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope))
            .await
            .unwrap_err();
        super::super::smoke::assert_refused(error, "platform_connection_not_added").await;
        refused(&logs, hand);
        let held: i64 = sqlx::query_scalar(permits).bind(org).fetch_one(&pool).await?;
        assert_eq!(held, 0, "no permit for a connection the broker refuses");

        // The derived connection exists but another is selected: Studio can't use the
        // selected one, which only an operator's change to the installation or a database
        // edit leaves behind.
        sqlx::query(insert)
            .bind(derived).bind(org).bind(&tenant).bind(PROVIDER).bind(cfg.binding.value()?).bind(false)
            .execute(&pool).await?;
        let error = execute(&state, &cfg, "budget.policy", &json!({"scope": scope}))
            .await
            .unwrap_err();
        super::super::smoke::assert_refused(error, "platform_connection_not_added").await;
        refused(&logs, hand);
        let held: i64 = sqlx::query_scalar(permits).bind(org).fetch_one(&pool).await?;
        assert_eq!(held, 0);

        // An organization administrator selects it again through the admin API; calls work.
        let selected = post(
            &app,
            &format!("/api/v1/organizations/{org}/model-connections/{derived}"),
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(selected.status(), StatusCode::OK);
        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(derived));
        assert!(!logs.take().contains("not the derived platform connection"));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Every state of an organization's Vertex rows answers the one sentence that names who can
/// act. With the hosted binding only the derived connection is served, so any state other
/// than it selected needs the operator's replacement procedure, and no selection names the
/// people who run the installation.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_every_vertex_state_names_who_can_act() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_who_can_act", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let (hosted, standalone) = (hosted(), brokered());
        let tenant = hosted.admission.tenant.clone();
        let derived = connections::platform_connection_id(&tenant, org, PROVIDER);
        let hand = Uuid::new_v4();
        let (operator, turn_on) = (
            Some("platform_connection_not_added"),
            Some("hosted_model_not_turned_on"),
        );
        // Each row is (id, state, selected).
        type Rows<'a> = &'a [(Uuid, &'a str, bool)];
        let cases: [(&str, &Config, Rows, Option<&str>); 11] = [
            ("no row", &hosted, &[], None),
            ("derived active and selected", &hosted, &[(derived, "active", true)], None),
            (
                "derived active, another selected",
                &hosted,
                &[(derived, "active", false), (hand, "active", true)],
                operator,
            ),
            ("derived active, none selected", &hosted, &[(derived, "active", false)], turn_on),
            ("derived revoked, none selected", &hosted, &[(derived, "revoked", false)], operator),
            (
                "derived revoked, another selected",
                &hosted,
                &[(derived, "revoked", false), (hand, "active", true)],
                operator,
            ),
            ("hand-made only, active and selected", &hosted, &[(hand, "active", true)], operator),
            ("hand-made only, active, not selected", &hosted, &[(hand, "active", false)], operator),
            ("hand-made only, pending", &hosted, &[(hand, "pending", false)], operator),
            (
                "self-hosted: derived revoked, none selected",
                &standalone,
                &[(derived, "revoked", false)],
                turn_on,
            ),
            (
                "self-hosted: hand-made active, not selected",
                &standalone,
                &[(hand, "active", false)],
                turn_on,
            ),
        ];
        let insert = "INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,is_default) VALUES($1,$2,$3,$4,'platform','Studio Vertex',$5,$6,$7)";
        for (name, cfg, rows, code) in cases {
            sqlx::query("DELETE FROM model_connections WHERE org_id=$1")
                .bind(org)
                .execute(&pool)
                .await?;
            for &(row, row_state, selected) in rows {
                sqlx::query(insert)
                    .bind(row).bind(org).bind(&tenant).bind(PROVIDER).bind(row_state)
                    .bind(cfg.binding.value()?).bind(selected)
                    .execute(&pool).await?;
            }
            match (code, execute(&state, cfg, "budget.policy", &json!({"scope": scope})).await) {
                (None, Ok(_)) => {
                    // With no row, the call added the derived connection, selected; it never
                    // adds one beside an existing Vertex row.
                    let rows = connection_rows(&pool, org).await?;
                    assert_eq!(rows.len(), 1, "{name}");
                    assert_eq!((rows[0].0, rows[0].2), (derived, true), "{name}");
                }
                (Some(code), Err(error)) => {
                    assert!(
                        matches!(&error, AppError::ModelRefusal(refusal) if refusal.code() == code),
                        "{name}: {error:?}"
                    );
                    super::super::smoke::assert_refused(error, code).await;
                    assert_eq!(connection_rows(&pool, org).await?.len(), rows.len(), "{name}");
                }
                (code, answer) => panic!("{name}: expected {code:?}, got {answer:?}"),
            }
        }
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// With the hosted binding the platform provides the organization's Vertex connection: the
/// admin create route and the broker-authenticated enroll route add none, and the first
/// model call adds the derived one. Without the field the Vertex create succeeds, and other
/// providers get the same answer from both routes with or without it.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_binding_refuses_creating_or_enrolling_vertex() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_hosted_routes", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let app = |cfg: Config| {
            Router::new()
                .merge(crate::auth::router())
                .merge(super::super::routes::router_with_configs(
                    Some(cfg.admission.clone()),
                    Some(cfg),
                ))
                .with_state(state.clone())
        };
        let (hosted_app, standalone_app) = (app(hosted()), app(brokered()));
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let endpoint = format!("/api/v1/organizations/{org}/model-connections");
        let create = |provider: &str| {
            json!({"operationId":Uuid::new_v4(),"provider":provider,"label":"Studio Vertex"})
        };
        let enroll = |provider: &str| {
            let mut args = super::super::smoke::enrollment(org, Uuid::new_v4(), "platform");
            args["provider"] = json!(provider);
            args
        };
        let enroll_path = "/internal/models/connections/enroll";

        let response = post(&hosted_app, &endpoint, create(PROVIDER), None, &cookie, csrf).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body(response).await["error"],
            "The platform provides this organization’s AI model connection. Nothing needs to be created."
        );
        let response = post(&hosted_app, enroll_path, enroll(PROVIDER), Some(AUTH), &cookie, csrf).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            body(response).await["error"],
            "The platform provides this organization’s AI model connection. Nothing needs to be enrolled."
        );
        assert!(connection_rows(&pool, org).await?.is_empty());

        // Other providers answer the same with or without the field.
        for provider in ["openai.responses", "anthropic.messages"] {
            let with = post(&hosted_app, &endpoint, create(provider), None, &cookie, csrf).await;
            let without = post(&standalone_app, &endpoint, create(provider), None, &cookie, csrf).await;
            assert_eq!(with.status(), without.status(), "{provider} create");
            // The same enrollment twice: if the first is accepted, the second is its exact
            // replay, so both routes answer alike unless the field changed the answer.
            let args = enroll(provider);
            let with = post(&hosted_app, enroll_path, args.clone(), Some(AUTH), &cookie, csrf).await;
            let without = post(&standalone_app, enroll_path, args, Some(AUTH), &cookie, csrf).await;
            assert_eq!(with.status(), without.status(), "{provider} enroll");
        }
        let vertex: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM model_connections WHERE org_id=$1 AND provider=$2",
        )
        .bind(org)
        .bind(PROVIDER)
        .fetch_one(&pool)
        .await?;
        assert_eq!(vertex, 0);

        // The first model call adds the derived connection and gets a permit for it.
        let cfg = hosted();
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(derived));
        lapse_unclaimed_permits(&pool).await?;

        // Without the field the same Vertex create succeeds.
        let response = post(&standalone_app, &endpoint, create(PROVIDER), None, &cookie, csrf).await;
        assert_eq!(response.status(), StatusCode::OK);
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// With the hosted binding, an administrator's revoke of the derived platform connection is
/// refused before anything changes: the connection stays active and selected, and model
/// calls still get permits for it. A customer-owned connection of the same organization is
/// revoked. Without the field, a Vertex connection an administrator created is revoked. A
/// derived connection already revoked stays revoked, and its revoke answers 200.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_binding_refuses_revoking_the_platform_connection() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_hosted_revoke", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let app = |cfg: Config| {
            Router::new()
                .merge(crate::auth::router())
                .merge(super::super::routes::router_with_configs(
                    Some(cfg.admission.clone()),
                    Some(cfg),
                ))
                .with_state(state.clone())
        };
        let (hosted_app, standalone_app) = (app(hosted()), app(brokered()));
        let cfg = hosted();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
        let revoke = |app: &Router, connection: Uuid, revision: i64| {
            let (app, path) = (
                app.clone(),
                format!("/api/v1/organizations/{org}/model-connections/{connection}"),
            );
            let (cookie, csrf) = (cookie.clone(), csrf.to_owned());
            async move {
                post(
                    &app,
                    &path,
                    json!({"action":"revoke","revision":revision}),
                    None,
                    &cookie,
                    &csrf,
                )
                .await
            }
        };
        let row = |connection: Uuid| {
            sqlx::query_as::<_, (String, bool, i64)>(
                "SELECT state,is_default,revision FROM model_connections WHERE id=$1",
            )
            .bind(connection)
            .fetch_one(&pool)
        };
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        lapse_unclaimed_permits(&pool).await?;

        let response = revoke(&hosted_app, derived, 1).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            body(response).await["error"],
            "This AI model connection belongs to the platform, so an administrator can’t revoke it."
        );
        assert_eq!(row(derived).await?, ("active".to_owned(), true, 1));
        let permit = execute(&state, &cfg, "budget.reserve", &brokered_reserve(&scope)).await?;
        assert_eq!(permit["connectionId"], json!(derived));
        lapse_unclaimed_permits(&pool).await?;

        // A customer-owned connection of the same organization is the organization's own.
        let customer = Uuid::new_v4();
        sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,authorized_by,is_default,enrollment_id,google_subject,exchange_verified_at,inference_verified_at) VALUES($1,$2,$3,'openai.responses','customer','Team OpenAI','active',$4,true,'customer-enrollment','1234567890',now(),now())")
            .bind(customer).bind(org).bind(&cfg.admission.tenant).bind(actor).execute(&pool).await?;
        assert_eq!(revoke(&hosted_app, customer, 1).await.status(), StatusCode::OK);
        assert_eq!(row(customer).await?, ("revoked".to_owned(), false, 2));

        // Without the field, a Vertex connection an administrator created is theirs to revoke.
        let created = post(
            &standalone_app,
            &format!("/api/v1/organizations/{org}/model-connections"),
            json!({"operationId":Uuid::new_v4(),"provider":PROVIDER,"label":"Studio Vertex"}),
            None,
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(created.status(), StatusCode::OK);
        let created = id(&body(created).await, "id")?;
        assert_eq!(revoke(&standalone_app, created, 1).await.status(), StatusCode::OK);
        assert_eq!(row(created).await?.0, "revoked");

        // A derived connection already revoked stays revoked, and its revoke answers 200.
        sqlx::query(
            "UPDATE model_connections SET state='revoked',is_default=false,revision=2 WHERE id=$1",
        )
        .bind(derived)
        .execute(&pool)
        .await?;
        assert_eq!(revoke(&hosted_app, derived, 2).await.status(), StatusCode::OK);
        assert_eq!(row(derived).await?, ("revoked".to_owned(), false, 2));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// A Vertex row an operator enrolled by hand through the enroll route has no binding. With
/// the hosted binding it gets the operator sentence and the log line naming both ids, not
/// the generic binding refusal; without the field it gets the binding refusal.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_binding_names_the_operator_for_a_hand_enrolled_row() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("vertex_hand_enrolled", 4).await?;
    let pool = scratch.pool();
    let logs = Logs::default();
    let writer = logs.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let outcome = async {
        let (state, _, cookie, session) = super::super::smoke::seed(pool.clone()).await?;
        let standalone = brokered();
        let app = Router::new()
            .merge(crate::auth::router())
            .merge(super::super::routes::router_with_configs(
                Some(standalone.admission.clone()),
                Some(standalone.clone()),
            ))
            .with_state(state.clone());
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let csrf = text(&session, "csrfToken", 128)?;
        let derived =
            connections::platform_connection_id(&standalone.admission.tenant, org, PROVIDER);
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        // Enrolled by hand, then selected, as on an instance enrolled before its switch to the
        // derived Vertex binding.
        let hand = Uuid::new_v4();
        let mut enrollment = super::super::smoke::enrollment(org, hand, "platform");
        enrollment["provider"] = json!(PROVIDER);
        let enrolled = post(
            &app,
            "/internal/models/connections/enroll",
            enrollment,
            Some(AUTH),
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(enrolled.status(), StatusCode::OK);
        let selected = post(
            &app,
            &format!("/api/v1/organizations/{org}/model-connections/{hand}"),
            json!({"action":"select","revision":1}),
            None,
            &cookie,
            csrf,
        )
        .await;
        assert_eq!(selected.status(), StatusCode::OK);
        let binding: Option<Value> =
            sqlx::query_scalar("SELECT provider_binding FROM model_connections WHERE id=$1")
                .bind(hand)
                .fetch_one(&pool)
                .await?;
        assert_eq!(binding, None, "the enroll route records no binding");
        let permits = "SELECT count(*) FROM model_call_permits WHERE org_id=$1";

        // Without the field: the binding refusal.
        let error = execute(
            &state,
            &standalone,
            "budget.reserve",
            &brokered_reserve(&scope),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::Forbidden), "{error:?}");

        // With the field: the operator sentence and the log line naming both ids.
        logs.take();
        let error = execute(
            &state,
            &hosted(),
            "budget.reserve",
            &brokered_reserve(&scope),
        )
        .await
        .unwrap_err();
        super::super::smoke::assert_refused(error, "platform_connection_not_added").await;
        let line = logs.take();
        assert!(
            line.contains("selected Vertex connection is not the derived platform connection")
                && line.contains(&format!("org={org}"))
                && line.contains(&format!("selected={hand}"))
                && line.contains(&format!("derived={derived}")),
            "{line}"
        );
        assert!(!line.contains("connection binding differs"), "{line}");
        let held: i64 = sqlx::query_scalar(permits)
            .bind(org)
            .fetch_one(&pool)
            .await?;
        assert_eq!(held, 0, "no permit");
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// Native calls are reserved and claimed by Studio itself with the request's own size. Two
/// native calls of one request both stay (no replacement), and a native permit claimed
/// with a wire body above its reservation is refused, never topped up.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_native_reservations_are_neither_replaced_nor_topped_up() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_native_own_bytes", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = config();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        for _ in 0..2 {
            let receipt = execute(&state, &cfg, "budget.reserve", &reserve(&scope)).await?;
            let settled = json!({"scope":scope,"callId":receipt["callId"],"outputBytes":100,
                "inputTokens":40,"outputTokens":20});
            execute(&state, &cfg, "budget.settle", &settled).await?;
        }
        let rows: Vec<(i64, bool, bool)> = sqlx::query_as(
            "SELECT input_reserved,native_call,lease_id IS NOT NULL FROM model_call_permits WHERE org_id=$1",
        )
        .bind(org)
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows, [(500, true, true), (500, true, true)]);
        let deadline = chrono::Utc::now() + chrono::Duration::minutes(5);
        let permit =
            super::super::permits::reserve_native(&state, &cfg.admission, &reserve(&scope), deadline)
                .await?;
        let claim = json!({"tenant_id":cfg.admission.tenant,"permit":permit["callPermit"],
            "route":PROVIDER,"model_id":MODEL,"wire_sha256":"b".repeat(64),"input_bytes":501,
            "max_output_tokens":permit["outputTokens"]});
        let refused = super::super::permits::claim(&state, &cfg.admission, &claim).await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        let after: (i64, bool) = sqlx::query_as(
            "SELECT input_reserved,lease_id IS NOT NULL FROM model_call_permits WHERE call_id=$1",
        )
        .bind(id(&permit, "callId")?)
        .fetch_one(&pool)
        .await?;
        assert_eq!(after, (500, false));
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}

/// On the native path the agent reports its own usage. A report that breaks a limit is
/// settled `failed` whatever byte count it names, so a native `failed` receipt with zero
/// output bytes still charges the call, its input and its whole output reservation until
/// the deadline and no output after it. A native request above the current
/// policy's input limit is refused even inside a window opened under a larger policy.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_native_receipts_and_limits_charge_as_before() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("vertex_native_receipts", 4).await?;
    let pool = scratch.pool();
    let outcome = async {
        let (state, _, _, session) = super::super::smoke::seed(pool.clone()).await?;
        let cfg = config();
        let org = id(&session["organizations"][0], "id")?;
        let actor = id(&session["user"], "id")?;
        let scope = super::super::smoke::conversation(&state, actor, org).await?;
        let receipt = execute(&state, &cfg, "budget.reserve", &reserve(&scope)).await?;
        // Zero bytes, but more output tokens than the call was allowed.
        let report = json!({"scope":scope,"callId":receipt["callId"],"outputBytes":0,
            "inputTokens":40,"outputTokens":513});
        let settled = execute(&state, &cfg, "budget.settle", &report).await?;
        assert_eq!(settled["providerBudgetViolation"], true);
        let reserved: i64 =
            sqlx::query_scalar("SELECT output_reserved FROM model_call_permits WHERE call_id=$1")
                .bind(id(&receipt, "callId")?)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            super::super::smoke::window_usage(&pool, &scope).await?,
            (1, 500, reserved)
        );
        sqlx::query("UPDATE model_call_permits SET deadline=now() WHERE call_id=$1")
            .bind(id(&receipt, "callId")?)
            .execute(&pool)
            .await?;
        assert_eq!(
            super::super::smoke::window_usage(&pool, &scope).await?,
            (1, 500, 0)
        );

        let mut wider = config();
        wider.admission.policy.max_input_bytes = 16_384;
        let opened = super::super::smoke::conversation(&state, actor, org).await?;
        let first = execute(&state, &wider, "budget.reserve", &reserve(&opened)).await?;
        let done = json!({"scope":opened,"callId":first["callId"],"outputBytes":10,
            "inputTokens":4,"outputTokens":2});
        execute(&state, &wider, "budget.settle", &done).await?;
        let mut large = reserve(&opened);
        large["inputBytes"] = json!(9000);
        let refused = execute(&state, &cfg, "budget.reserve", &large).await;
        assert!(
            matches!(
                refused,
                Err(AppError::ModelRefusal(
                    crate::error::ModelRefusal::ModelRequestTooLarge
                ))
            ),
            "{refused:?}"
        );
        anyhow::Ok(())
    }
    .await;
    scratch.drop().await?;
    outcome
}
