use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::http::StatusCode;

#[test]
fn exhausted_provider_admission_reports_installation_recovery() {
    let error = mutations::connection_error(crate::sandbox_access::Error::Status(
        tonic::Code::ResourceExhausted,
    ));
    let AppError::Unavailable(message) = error else {
        panic!("provider exhaustion must be unavailable");
    };
    assert!(message.contains("operation limit"));
    assert!(message.contains("try again"));
    assert!(!message.contains("credentials"));
}

#[test]
fn a_provider_name_is_measured_in_characters() {
    assert!(mutations::valid_name(&"名".repeat(41)).is_ok());
    assert!(mutations::valid_name(&"名".repeat(120)).is_ok());
    let Err(AppError::Invalid(message)) = mutations::valid_name(&"名".repeat(121)) else {
        panic!("a name of 121 characters is refused");
    };
    assert_eq!(message, "Enter a provider name.");
}

#[test]
fn a_compatible_connection_saved_before_its_api_and_models_fields_takes_a_new_key() {
    let endpoint = "https://models.example/v1";
    let form = std::collections::BTreeMap::from([
        ("endpoint".to_owned(), endpoint.to_owned()),
        ("apiKey".to_owned(), "sk-new".to_owned()),
        ("transport".to_owned(), "chat".to_owned()),
        ("models".to_owned(), String::new()),
    ]);
    let prepared = credentials::prepare("openai-compatible", "api-key", &form).unwrap();
    let same =
        |saved: Value| credentials::same_public("openai-compatible", &saved, &prepared.public);
    assert!(same(json!({ "endpoint": endpoint })));
    assert!(same(
        json!({ "endpoint": endpoint, "transport": "chat", "models": "" })
    ));
    assert!(!same(json!({ "endpoint": "https://other.example/v1" })));
    assert!(!same(
        json!({ "endpoint": endpoint, "transport": "responses" })
    ));
    assert!(!same(json!({ "endpoint": endpoint, "models": "gpt-x" })));
}

#[test]
fn only_saves_that_never_reached_the_gateway_are_retried() {
    use crate::sandbox_access::Error;
    for error in [
        Error::Unavailable,
        Error::Status(tonic::Code::Unavailable),
        Error::Status(tonic::Code::DeadlineExceeded),
    ] {
        assert!(mutations::transient(&error), "{error}");
    }
    for error in [
        Error::NotConfigured,
        Error::ExecutionScopeMismatch,
        Error::Status(tonic::Code::PermissionDenied),
        Error::Status(tonic::Code::InvalidArgument),
        Error::Status(tonic::Code::ResourceExhausted),
        Error::Status(tonic::Code::FailedPrecondition),
    ] {
        assert!(!mutations::transient(&error), "{error}");
    }
}

#[test]
fn gateway_failures_after_sign_in_say_what_failed() {
    use crate::sandbox_access::Error;
    let message = |error| match mutations::connection_error(error) {
        AppError::Unavailable(message) => message,
        other => panic!("unexpected {other:?}"),
    };
    let generic = "Could not connect this provider";
    for (error, expected) in [
        (Error::Unavailable, "did not respond"),
        (Error::Status(tonic::Code::Unavailable), "did not respond"),
        // A gateway that stops answering surfaces as Cancelled when the client gives up.
        (Error::Status(tonic::Code::Cancelled), "did not respond"),
        (Error::NotConfigured, "administrator"),
        (
            Error::Status(tonic::Code::PermissionDenied),
            "administrator",
        ),
        (Error::Status(tonic::Code::InvalidArgument), "sign in again"),
        (Error::Status(tonic::Code::Internal), "Internal"),
    ] {
        let text = message(error);
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains(generic), "{text}");
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_provider_library_preserves_personal_and_instance_authority() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("provider_library", 12).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    // A saved API key is checked with its provider first. Send that check to a closed
    // local port, so the test never calls a real provider and the key is saved unchecked,
    // as on a Studio without internet access.
    let _offline = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "HTTPS_PROXY",
        "https_proxy",
        "NO_PROXY",
        "no_proxy",
    ]);
    // This database test runs alone in the repository's existing test runner.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "provider-fixture");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9");
        std::env::remove_var("https_proxy");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        std::env::remove_var("no_proxy");
    }
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let csrf = session["csrfToken"].as_str().unwrap();
    let library = body(get(&app, "/api/v1/provider-library", &cookie).await).await;
    for id in [
        "claude-code",
        "codex",
        "openrouter",
        "tuara",
        "bedrock",
        "gcp",
        "azure",
        "openai-compatible",
    ] {
        assert!(
            library["providers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["id"] == id)
        );
    }
    // Cursor is offered only while delivery uses it.
    assert_eq!(
        library.to_string().contains(r#""id":"cursor""#),
        system_identity::CURSOR_CODING
    );
    assert_eq!(
        library["canManageInstance"], false,
        "organization ownership cannot grant installation authority"
    );
    let request = json!({"operationId":Uuid::new_v4(),"libraryId":"openrouter","method":"api-key","scope":"instance","name":"Shared","values":{"apiKey":"synthetic-instance-key"}});
    assert_eq!(
        http(&app, "/api/v1/providers", request, None, &cookie, csrf)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let id = Uuid::new_v4();
    let key = "synthetic-private-key-not-for-database";
    let request = json!({"operationId":id,"libraryId":"openrouter","method":"api-key","scope":"personal","name":"My OpenRouter","values":{"apiKey":key}});
    assert_eq!(
        http(&app, "/api/v1/providers", request, None, &cookie, csrf)
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "missing gateway must not pretend success"
    );
    let saved: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE id=$1)")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert!(!saved, "a failed initial connection must not retain a row");
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(other)
        .execute(&pool)
        .await?;
    let personal = insert(&pool, Some(actor), "personal", "mine").await?;
    authorize_credential(
        &pool,
        actor,
        &system_provider_library::connection_name(&personal.simple().to_string()),
    )
    .await?;
    assert!(
        authorize_credential(
            &pool,
            Uuid::new_v4(),
            &system_provider_library::connection_name(&personal.simple().to_string())
        )
        .await
        .is_err()
    );
    let hidden = insert(&pool, Some(other), "personal", "hidden").await?;
    let shared = insert(&pool, None, "instance", "shared").await?;
    let list = body(get(&app, "/api/v1/providers", &cookie).await).await;
    assert!(
        list["connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(personal))
    );
    assert!(
        !list["connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(hidden))
    );
    assert!(
        list["connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == json!(shared))
    );
    let narrow = json!({"revision":1,"scope":"instance","values":{"apiKey":"replacement"}});
    // An active connection's audience cannot change while old placements hold it.
    assert_eq!(
        http(
            &app,
            &format!("/api/v1/providers/{personal}/credentials"),
            narrow,
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE provider_connections SET selected=false WHERE id=$1")
        .bind(personal)
        .execute(&pool)
        .await?;
    let existing_codex = insert(&pool, Some(actor), "personal", "new-codex").await?;
    sqlx::query("UPDATE provider_connections SET slot='codex' WHERE id=$1")
        .bind(existing_codex)
        .execute(&pool)
        .await?;
    let legacy_codex = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'provider-fixture','codex','subscription','codex','personal',$2,$2,'Migrated Codex',$3,$4,'active',false)")
        .bind(legacy_codex).bind(actor).bind(system_provider_library::connection_name(&legacy_codex.simple().to_string())).bind(system_provider_library::profile_name(&legacy_codex.simple().to_string())).execute(&pool).await?;
    mutations::activate_migrated(&state, legacy_codex).await?;
    let selection: Uuid =
        sqlx::query_scalar("SELECT id FROM provider_connections WHERE slot='codex' AND selected")
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        selection, existing_codex,
        "migration must preserve the user's newer selection"
    );
    sqlx::query("UPDATE provider_connections SET selected=true WHERE id=$1")
        .bind(personal)
        .execute(&pool)
        .await?;
    let private = selected(&pool, org, Some(actor)).await?;
    assert_eq!(
        private["tuara"],
        system_provider_library::connection_name(&personal.simple().to_string())
    );
    let team = selected(&pool, org, None).await?;
    assert_eq!(
        team["tuara"],
        system_provider_library::connection_name(&shared.simple().to_string())
    );
    assert!(
        !can_detach(
            &pool,
            org,
            None,
            &[system_provider_library::connection_name(
                &personal.simple().to_string()
            )]
        )
        .await?
    );
    assert!(
        can_detach(
            &pool,
            org,
            Some(actor),
            &[system_provider_library::connection_name(
                &personal.simple().to_string()
            )]
        )
        .await?
    );
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Provider drain','provider-drain')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase) VALUES($1,$2,'active')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    let route = format!("/api/v1/providers/{personal}");
    let revoke = |revision| json!({"action":"revoke","revision":revision});
    assert_eq!(
        http(&app, &route, revoke(1), None, &cookie, csrf)
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "the unavailable gateway must not undo committed revocation intent"
    );
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(personal)
        .fetch_one(&pool)
        .await?;
    assert_eq!(row.get::<String, _>("state"), "revoking");
    assert!(!row.get::<bool, _>("selected"));
    assert_eq!(row.get::<i64, _>("revision"), 2);
    let dirty: i64 =
        sqlx::query_scalar("SELECT provider_revision FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        dirty, 2,
        "owner sees the drain in the same committed transaction"
    );
    let name = system_provider_library::connection_name(&personal.simple().to_string());
    assert!(
        !selected(&pool, org, Some(actor))
            .await?
            .values()
            .any(|value| value == &name)
    );
    assert!(
        can_detach(&pool, org, Some(actor), &[name]).await?,
        "owner may detach after deselection"
    );
    assert_eq!(
        http(&app, &route, revoke(2), None, &cookie, csrf)
            .await
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM provider_connections WHERE id=$1")
        .bind(personal)
        .fetch_one(&pool)
        .await?;
    assert_eq!(revision, 2, "a retry resumes the same revocation");
    let dirty: i64 =
        sqlx::query_scalar("SELECT provider_revision FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
    assert_eq!(dirty, 2);
    assert_eq!(
        http(
            &app,
            &route,
            json!({"action":"select","revision":2}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http(
            &app,
            &format!("{route}/credentials"),
            json!({"revision":2,"values":{"apiKey":"replacement"}}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        http(&app, "/api/v1/providers", json!({"operationId":personal,"libraryId":"tuara","method":"api-key","scope":"personal","name":"mine","values":{"apiKey":"replacement"}}), None, &cookie, csrf).await.status(),
        StatusCode::CONFLICT
    );
    let legacy = insert(&pool, Some(actor), "personal", "Legacy Claude").await?;
    sqlx::query("UPDATE provider_connections SET library_id='claude-code',method='subscription',slot='claude-code',legacy_kind='claude',provider_name=$2,profile_name='claude-subscription' WHERE id=$1")
        .bind(legacy).bind(crate::coding_subscriptions::claude_provider(actor)).execute(&pool).await?;
    assert_eq!(
        http(
            &app,
            &format!("/api/v1/providers/{legacy}/credentials"),
            json!({"revision":1,"values":{"token":"sk-ant-oat01-synthetic-reconnect"}}),
            None,
            &cookie,
            csrf
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    // Subscription credentials come only from the server-owned sign-in completion.
    let user = CurrentUser {
        user_id: actor,
        session_id: sqlx::query_scalar("SELECT id FROM browser_sessions WHERE user_id=$1 LIMIT 1")
            .bind(actor)
            .fetch_one(&pool)
            .await?,
    };
    let replacement = |revision| mutations::Replace {
        revision,
        scope: None,
        values: std::collections::BTreeMap::from([(
            "token".into(),
            "sk-ant-oat01-synthetic-reconnect".into(),
        )]),
    };
    assert!(matches!(
        mutations::replace_oauth_connection(&state, &user, legacy, replacement(1)).await,
        Err(AppError::Unavailable(_))
    ));
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(legacy)
        .fetch_one(&pool)
        .await?;
    assert_eq!(row.get::<String, _>("state"), "pending");
    assert_eq!(row.get::<i64, _>("revision"), 2);
    assert!(!row.get::<bool, _>("selected"));
    assert_eq!(
        row.get::<Option<String>, _>("legacy_kind").as_deref(),
        Some("claude")
    );
    assert!(matches!(
        mutations::replace_oauth_connection(&state, &user, legacy, replacement(2)).await,
        Err(AppError::Unavailable(_))
    ));
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM provider_connections WHERE id=$1")
        .bind(legacy)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        revision, 2,
        "reconnect retry preserves the gateway replay identity"
    );
    Ok(())
}
/// A save after which no sandbox could start is refused before anything is stored: an entered
/// server at a built-in provider's own host, and a second connection to a host that another
/// one uses with a different rule, in both orders and when a saved connection is chosen again.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_connection_that_would_stop_sandboxes_is_refused() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("provider_host", 12).await?;
    let result = shared_host(scratch.pool()).await;
    scratch.drop().await?;
    result
}
async fn shared_host(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let _offline = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "HTTPS_PROXY",
        "https_proxy",
        "NO_PROXY",
        "no_proxy",
    ]);
    // This database test runs alone in the repository's existing test runner.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "provider-fixture");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:9");
        std::env::remove_var("https_proxy");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        std::env::remove_var("no_proxy");
    }
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let app = app.merge(router().with_state(state));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let csrf = session["csrfToken"].as_str().unwrap();
    let connection = async |owner: Option<Uuid>,
                            library: &str,
                            method: &str,
                            public: Value|
           -> anyhow::Result<Uuid> {
        let slot = system_provider_library::entry(library).unwrap().slot;
        let scope = if owner.is_some() {
            "personal"
        } else {
            "instance"
        };
        let id = insert(&pool, owner, scope, &format!("My {library}")).await?;
        sqlx::query("UPDATE provider_connections SET library_id=$2,method=$3,slot=$4,public_config=$5 WHERE id=$1")
            .bind(id).bind(library).bind(method).bind(slot).bind(public).execute(&pool).await?;
        Ok(id)
    };
    let choose = async |id: Uuid, selected: bool| {
        sqlx::query("UPDATE provider_connections SET selected=$2 WHERE id=$1")
            .bind(id)
            .bind(selected)
            .execute(&pool)
            .await
    };
    let create = async |library: &str, method: &str, values: Value| -> anyhow::Result<_> {
        let count = "SELECT count(*) FROM provider_connections";
        let before: i64 = sqlx::query_scalar(count).fetch_one(&pool).await?;
        let request = json!({"operationId":Uuid::new_v4(),"libraryId":library,"method":method,"scope":"personal","name":"Second","values":values});
        let response = http(&app, "/api/v1/providers", request, None, &cookie, csrf).await;
        let status = response.status();
        let after: i64 = sqlx::query_scalar(count).fetch_one(&pool).await?;
        assert_eq!(before, after, "nothing is stored");
        Ok((status, body(response).await.to_string()))
    };
    let compatible = |host: &str| json!({"endpoint":format!("https://{host}/openai/v1"),"apiKey":"synthetic-key","transport":"chat","models":"model-a"});
    let west = "bedrock-runtime.us-west-2.amazonaws.com";
    let east = "bedrock-runtime.us-east-1.amazonaws.com";

    let signed = json!({"region":"us-west-2"});
    let bedrock = connection(None, "bedrock", "aws-credentials", signed).await?;
    for (host, refused) in [
        ("openrouter.ai", Some("Choose OpenRouter")),
        (west, Some("My bedrock")),
        (east, None),
    ] {
        let (status, text) = create("openai-compatible", "api-key", compatible(host)).await?;
        if let Some(words) = refused {
            assert!(status.is_client_error(), "{host}: {status}");
            assert!(text.contains(host) && text.contains(words), "{text}");
        } else {
            // Without a gateway in this test, an accepted connection stops at the save.
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{host}: {text}");
        }
    }

    let public =
        json!({"endpoint":format!("https://{west}/openai/v1"),"transport":"chat","models":""});
    let second = connection(Some(actor), "openai-compatible", "api-key", public).await?;
    choose(second, false).await?;
    let select = json!({"action":"select","revision":1});
    let path = format!("/api/v1/providers/{second}");
    let response = http(&app, &path, select.clone(), None, &cookie, csrf).await;
    assert!(response.status().is_client_error());
    assert!(body(response).await.to_string().contains("My bedrock"));
    let selected = "SELECT selected FROM provider_connections WHERE id=$1";
    let chosen: bool = sqlx::query_scalar(selected)
        .bind(second)
        .fetch_one(&pool)
        .await?;
    assert!(!chosen);
    choose(bedrock, false).await?;
    let response = http(&app, &path, select, None, &cookie, csrf).await;
    assert_eq!(response.status(), StatusCode::OK);

    // The other order: the entered server is in use, and Bedrock comes second.
    let keys = json!({"accessKeyId":"synthetic-id","secretAccessKey":"synthetic-secret","region":"us-west-2"});
    let (status, text) = create("bedrock", "aws-credentials", keys.clone()).await?;
    assert!(
        status.is_client_error() && text.contains("My openai-compatible"),
        "{status} {text}"
    );

    // Another person's own connection never enters this person's sandboxes.
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(other)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE provider_connections SET owner_user_id=$2 WHERE id=$1")
        .bind(second)
        .bind(other)
        .execute(&pool)
        .await?;
    let (status, text) = create("bedrock", "aws-credentials", keys).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    Ok(())
}
async fn insert(
    pool: &sqlx::PgPool,
    owner: Option<Uuid>,
    scope: &str,
    label: &str,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'provider-fixture','tuara','api-key','tuara',$2,$3,$3,$4,$5,$6,'active',true)")
        .bind(id).bind(scope).bind(owner).bind(label).bind(system_provider_library::connection_name(&id.simple().to_string())).bind(system_provider_library::profile_name(&id.simple().to_string())).execute(pool).await?;
    Ok(id)
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_hosted_claude_personal_authority_reaches_the_sign_in_provider()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("provider_claude_code", 8).await?;
    let result = exercise_pasted_code(scratch.pool()).await;
    scratch.drop().await?;
    result
}
async fn exercise_pasted_code(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::body::Body;
    use tower::ServiceExt;
    studio_db::migrate(&pool).await?;
    let (token, _) = super::oauth_claude::tests::fake_claude().await;
    super::oauth_claude::tests::use_token_endpoint(Some(token));
    // This database test runs alone in the repository's existing test runner.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "provider-fixture");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
    }
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let csrf = session["csrfToken"].as_str().unwrap();
    let send = |app: axum::Router,
                origin: &'static str,
                path: String,
                data: Value,
                cookie: String| async move {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .header("origin", origin)
            .header("cookie", cookie)
            .header("x-studio-csrf", csrf)
            .body(Body::from(data.to_string()))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        (response.status(), body(response).await)
    };
    let start = |operation: Uuid| json!({"libraryId":"claude-code","method":"subscription","scope":"personal","name":"Claude","operationId":operation});

    // A local installation also sends the member to Claude's code page.
    let local_origin = "http://localhost:18782";
    let local = router().with_state(state.clone());
    let (status, attempt) = send(
        local.clone(),
        local_origin,
        "/api/v1/providers/oauth/start".into(),
        start(Uuid::new_v4()),
        cookie.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{attempt}");
    assert!(
        attempt["authorizationUrl"]
            .as_str()
            .unwrap()
            .contains("redirect_uri=https%3A%2F%2Fplatform.claude.com")
    );
    assert_eq!(attempt["codeEntry"], true);
    let (status, _) = send(
        local.clone(),
        local_origin,
        format!(
            "/api/v1/providers/oauth/{}/cancel",
            attempt["attemptId"].as_str().unwrap()
        ),
        json!({}),
        cookie.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // A hosted installation sends the member to Claude's code page and takes the code back.
    let hosted_origin = "https://studio.example";
    let mut config = (*state.config).clone();
    config.public_origin = hosted_origin.into();
    let hosted = router().with_state(crate::AppState {
        config: std::sync::Arc::new(config),
        ..state.clone()
    });
    // Sessions are the same; an HTTPS origin names its session cookie differently.
    let hosted_cookie = |cookie: &str| {
        use sha2::Digest;
        let token = cookie.split_once('=').unwrap().1;
        let digest = hex::encode(sha2::Sha256::digest(hosted_origin.as_bytes()));
        format!("__Host-studio-session-{}={token}", &digest[..12])
    };
    let cookie = hosted_cookie(&cookie);
    let operation = Uuid::new_v4();
    let (status, attempt) = send(
        hosted.clone(),
        hosted_origin,
        "/api/v1/providers/oauth/start".into(),
        start(operation),
        cookie.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{attempt}");
    assert!(
        attempt["authorizationUrl"]
            .as_str()
            .unwrap()
            .contains("redirect_uri=https%3A%2F%2Fplatform.claude.com")
    );
    assert_eq!(attempt["codeEntry"], true);
    let state_of = |url: &str| {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned()
    };
    let first = state_of(attempt["authorizationUrl"].as_str().unwrap());
    let id = attempt["attemptId"].as_str().unwrap().to_owned();
    let path = format!("/api/v1/providers/oauth/{id}/code");

    // Only the member and session that started the sign-in can hand it a code.
    let other = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header(
                    "x-studio-smoke-token",
                    "isolated-smoke-identity-token-0000000000",
                )
                .body(Body::from(
                    json!({"identity":"provider-other-member"}).to_string(),
                ))?,
        )
        .await?;
    let other_cookie = other
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|value| {
            value
                .to_str()
                .ok()?
                .split(';')
                .next()
                .filter(|pair| pair.starts_with("studio-session-"))
                .map(str::to_owned)
        })
        .unwrap();
    let other_csrf = body(get(&app, "/auth/session", &other_cookie).await).await["csrfToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(&path)
        .header("content-type", "application/json")
        .header("origin", hosted_origin)
        .header("cookie", hosted_cookie(&other_cookie))
        .header("x-studio-csrf", &other_csrf)
        .body(Body::from(
            json!({"code":format!("good#{first}")}).to_string(),
        ))?;
    assert_eq!(
        hosted.clone().oneshot(request).await?.status(),
        StatusCode::NOT_FOUND
    );

    for (code, message) in [
        (first.clone(), "Paste the whole code from Claude."),
        (
            format!("good\u{3}#{first}"),
            "Paste the whole code from Claude.",
        ),
        (
            "good#stale".to_owned(),
            "That code is from an earlier sign-in. Open sign-in again and paste the new code.",
        ),
    ] {
        let (status, reply) = send(
            hosted.clone(),
            hosted_origin,
            path.clone(),
            json!({"code":code}),
            cookie.clone(),
        )
        .await;
        assert_eq!(
            (status, reply["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some(message)),
            "{code:?}"
        );
    }
    let (status, reply) = send(
        hosted.clone(),
        hosted_origin,
        path.clone(),
        json!({"code":format!("bad#{first}")}),
        cookie.clone(),
    )
    .await;
    assert_eq!(
        (status, reply["status"].as_str()),
        (StatusCode::OK, Some("retry")),
        "{reply}"
    );
    let second = state_of(reply["authorizationUrl"].as_str().unwrap());
    assert_ne!(second, first);
    let (status, reply) = send(
        hosted.clone(),
        hosted_origin,
        path.clone(),
        json!({"code":format!("good#{second}")}),
        cookie.clone(),
    )
    .await;
    assert_eq!(
        (status, reply["status"].as_str()),
        (StatusCode::OK, Some("pending")),
        "{reply}"
    );

    // Claude's token reaches the provider save: this fixture has no gateway, so the
    // attempt reports the gateway’s refusal and leaves no new connection.
    let mut result = Value::Null;
    for _ in 0..100 {
        result = body(get(&hosted, &format!("/api/v1/providers/oauth/{id}"), &cookie).await).await;
        if !matches!(result["status"].as_str(), Some("pending" | "saving")) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(result["status"], "error", "{result}");
    let message = result["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("administrator needs to check sandbox access"),
        "{result}"
    );
    let saved: Option<String> =
        sqlx::query_scalar("SELECT state FROM provider_connections WHERE id=$1")
            .bind(operation)
            .fetch_optional(&pool)
            .await?;
    assert!(
        saved.is_none(),
        "a failed sign-in must not retain a new connection"
    );
    let (status, _) = send(
        hosted,
        hosted_origin,
        path,
        json!({"code":format!("good#{second}")}),
        cookie,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a finished sign-in takes no more codes"
    );
    let owner: Uuid =
        sqlx::query_scalar("SELECT user_id FROM browser_sessions WHERE csrf_token=$1")
            .bind(csrf)
            .fetch_one(&pool)
            .await?;
    let foreign: Uuid =
        sqlx::query_scalar("SELECT user_id FROM browser_sessions WHERE csrf_token=$1")
            .bind(&other_csrf)
            .fetch_one(&pool)
            .await?;
    sqlx::query("DELETE FROM authz_grants WHERE subject_type='user' AND subject_id IN ($1,$2)")
        .bind(owner)
        .bind(foreign)
        .execute(&pool)
        .await?;
    let mut member_config = (*state.config).clone();
    member_config.public_origin = hosted_origin.into();
    let member_state = crate::AppState {
        config: std::sync::Arc::new(member_config),
        ..state.clone()
    };
    let snapshot = "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY id),'[]'::jsonb) FROM provider_connections t";
    let before_start: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
    let mut owner_attempts = super::oauth::saving_tests::member_attempts(owner).await;
    let mut foreign_attempts = super::oauth::saving_tests::member_attempts(foreign).await;
    // Personal sign-in needs no role grant and binds new attempts to the authenticated actor.
    let refused = start_for_member(&member_state, owner, "cursor").await;
    assert!(
        matches!(&refused, Err(AppError::Invalid(why)) if why.contains(super::CURSOR_UNUSED)),
        "a sign-in that coding would not use does not start: {refused:?}"
    );
    let reached = start_for_member(&member_state, owner, "claude").await?;
    assert_eq!(reached["codeEntry"], true, "{reached}");
    let member_attempt = Uuid::parse_str(reached["attemptId"].as_str().unwrap())?;
    let member_link = state_of(reached["authorizationUrl"].as_str().unwrap());
    let mut retried = None;
    owner_attempts.insert(
        member_attempt,
        json!({"userId":owner,"sessionId":Uuid::nil(),"scope":"personal","connectionId":null}),
    );
    assert_eq!(
        super::oauth::saving_tests::member_attempts(owner).await,
        owner_attempts,
        "starting personal sign-in must bind exactly one attempt to its actor"
    );
    assert_eq!(
        super::oauth::saving_tests::member_attempts(foreign).await,
        foreign_attempts,
        "starting personal sign-in must not create another member's attempt"
    );
    let reached = start_for_member(&member_state, foreign, "claude").await?;
    assert_eq!(reached["codeEntry"], true, "{reached}");
    let foreign_attempt = Uuid::parse_str(reached["attemptId"].as_str().unwrap())?;
    foreign_attempts.insert(
        foreign_attempt,
        json!({"userId":foreign,"sessionId":Uuid::nil(),"scope":"personal","connectionId":null}),
    );
    assert_eq!(
        super::oauth::saving_tests::member_attempts(foreign).await,
        foreign_attempts
    );
    assert_eq!(
        super::oauth::saving_tests::member_attempts(owner).await,
        owner_attempts,
        "another member's start must not replace or create the owner's attempts"
    );
    assert_eq!(
        status_for_member(foreign, foreign_attempt).await?["status"],
        "pending"
    );
    let after_start: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
    assert_eq!(
        after_start, before_start,
        "starting sign-in must not queue a provider change before a code is accepted"
    );
    for operation in ["status", "code"] {
        let before: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
        let refused = match operation {
            "status" => status_for_member(foreign, member_attempt).await,
            "code" => {
                submit_for_member(
                    foreign,
                    Some(member_attempt),
                    &format!("good#{member_link}"),
                )
                .await
            }
            _ => unreachable!(),
        };
        assert!(
            matches!(refused, Err(AppError::NotFound)),
            "{operation}: {refused:?}"
        );
        assert_eq!(
            super::oauth::saving_tests::member_attempts(owner).await,
            owner_attempts,
            "{operation}: a refused foreign request changed the owner's attempts"
        );
        assert_eq!(
            super::oauth::saving_tests::member_attempts(foreign).await,
            foreign_attempts,
            "{operation}: a refused foreign request created another attempt"
        );
        let after: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
        assert_eq!(
            after, before,
            "{operation}: another member changed providers"
        );
        assert_eq!(
            status_for_member(owner, member_attempt).await?["status"],
            "pending"
        );
        let allowed = match operation {
            "status" => status_for_member(owner, member_attempt).await?,
            "code" => {
                let reply =
                    submit_for_member(owner, Some(member_attempt), &format!("bad#{member_link}"))
                        .await?;
                retried = reply["authorizationUrl"].as_str().map(state_of);
                reply
            }
            _ => unreachable!(),
        };
        assert_eq!(
            allowed["status"],
            if operation == "status" {
                "pending"
            } else {
                "retry"
            },
            "{operation}: {allowed}"
        );
    }
    let retried = retried.expect("a rejected code offers a new link");
    let reached =
        submit_for_member(owner, Some(member_attempt), &format!("good#{retried}")).await?;
    assert_eq!(reached["status"], "pending", "{reached}");
    super::oauth_claude::tests::use_token_endpoint(None);
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_subscription_start_requires_current_connection_project_read() -> anyhow::Result<()>
{
    use axum::body::Body;
    use sha2::Digest;
    use tower::ServiceExt;

    let scratch = studio_db::test_util::TestSchema::create("provider_start_read", 8).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        let (state, _, _, session) = seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Subscription','subscription','tenant-provider','project-provider')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&pool).await?;
        let connection = Uuid::new_v4();
        let token = "p".repeat(43);
        let token_hash = hex::encode(sha2::Sha256::digest(token.as_bytes()));
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Subscription',$5,now()+interval '1 hour')")
            .bind(connection).bind(actor).bind(org).bind(project).bind(&token_hash)
            .execute(&pool).await?;
        assert_eq!(
            crate::agent_access::home_grant(&state, connection).await?.actor_id,
            actor
        );
        sqlx::query("DELETE FROM authz_grants WHERE subject_type='user' AND subject_id=$1")
            .bind(actor).execute(&pool).await?;
        assert!(matches!(
            state.authz.check(actor, org, project, "read").await,
            Err(AppError::Forbidden)
        ));
        let still_valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN users u ON u.id=c.actor_id JOIN memberships m ON m.user_id=u.id AND m.org_id=c.org_id JOIN projects p ON p.id=c.project_id WHERE c.id=$1 AND c.actor_id=$2 AND c.token_hash=$3 AND u.active AND m.active AND authz_member_valid(c.org_id,c.actor_id) AND p.archived_at IS NULL AND c.revoked_at IS NULL AND c.expires_at>now() AND c.last_used_at IS NULL)",
        )
        .bind(connection).bind(actor).bind(&token_hash).fetch_one(&pool).await?;
        assert!(still_valid, "only current project read permission was removed");

        let snapshot = "SELECT jsonb_build_object(
            'providers',(SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM provider_connections t),
            'commands',(SELECT jsonb_agg(to_jsonb(t) ORDER BY org_id,actor_id,operation_id) FROM commands t),
            'backend',(SELECT jsonb_agg(to_jsonb(t) ORDER BY org_id,actor_id,operation_id) FROM backend_operations t),
            'connections',(SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM agent_connections t))";
        let before: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
        let attempts = super::oauth::saving_tests::member_attempts(actor).await;
        let app = crate::system_mcp::router(state.clone()).with_state(state);
        let response = app.oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "localhost:18782")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(json!({
                    "jsonrpc":"2.0",
                    "id":1,
                    "method":"tools/call",
                    "params":{"name":"update","arguments":{"path":"providers/subscription","body":"claude"}}
                }).to_string()))?,
        ).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            body(response).await,
            json!({"error":"You do not have access to this action."})
        );
        assert_eq!(
            super::oauth::saving_tests::member_attempts(actor).await,
            attempts,
            "a refused start must not create a sign-in attempt"
        );
        let after: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
        assert_eq!(
            after, before,
            "a refused start must not queue work, change providers, or mark its connection used"
        );
        Ok::<(), anyhow::Error>(())
    }.await;
    scratch.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_import_all_legacy_moves_every_member_once() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _ = url;
    studio_db::test_util::isolated("legacyimport", |pool| async move {
        // This test runs alone, as the attention test does, because it sets the tenant.
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "legacy-import") };
        let (claude, none) = (Uuid::new_v4(), Uuid::new_v4());
        for member in [claude, none] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')")
                .bind(member)
                .execute(&pool)
                .await?;
        }
        sqlx::query("INSERT INTO member_coding_subscriptions(user_id,claude_saved_at) VALUES($1,now())")
            .bind(claude)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO member_coding_subscriptions(user_id) VALUES($1)")
            .bind(none)
            .execute(&pool)
            .await?;
        import_all_legacy(&pool).await?;
        import_all_legacy(&pool).await?;
        let rows: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
            "SELECT owner_user_id,legacy_kind,provider_name,selected FROM provider_connections ORDER BY owner_user_id",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            rows,
            vec![(claude, "claude".into(), crate::coding_subscriptions::claude_provider(claude), true)]
        );
        let mut readiness = serde_json::json!({});
        crate::source::readiness::with_subscription(&pool, Uuid::new_v4(), claude, &mut readiness).await?;
        assert_eq!(readiness["codingSubscription"], true);
        crate::source::readiness::with_subscription(&pool, Uuid::new_v4(), none, &mut readiness).await?;
        assert_eq!(readiness["codingSubscription"], false);
        Ok(())
    })
    .await
}

/// Hosted, 1 Dec 2026: an OpenRouter connection stayed "revoking" for four days, as the
/// request that began the revoke gave up while a stopped sandbox still held the provider.
/// The background pass tries it again until the gateway deletes it, then marks it revoked;
/// a revoke still in a member's own 40 s window is left to that request.
#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_stuck_revocation_finishes_once_the_provider_is_free() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("provider_revocations", 12).await?;
    let result = stuck_revocation(scratch.pool()).await;
    scratch.drop().await?;
    result
}
async fn stuck_revocation(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use crate::sandbox_access::Error;
    use std::sync::{Arc, Mutex};
    studio_db::migrate(&pool).await?;
    // This database test runs alone in the repository's existing test runner.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "provider-fixture");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
    }
    let (state, _, _, session) = seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let stuck = insert(&pool, Some(actor), "personal", "Stuck").await?;
    sqlx::query("UPDATE provider_connections SET state='revoking',selected=false,revision=2,updated_at=now()-interval '4 days' WHERE id=$1")
        .bind(stuck).execute(&pool).await?;
    let fresh = insert(&pool, Some(actor), "personal", "Fresh").await?;
    sqlx::query(
        "UPDATE provider_connections SET state='revoking',selected=false,revision=2 WHERE id=$1",
    )
    .bind(fresh)
    .execute(&pool)
    .await?;
    let state_of = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT state FROM provider_connections WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await
        }
    };
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let answer = Arc::new(Mutex::new(Some(tonic::Code::FailedPrecondition)));
    let delete = |target: revocations::Target, member: Uuid, _org: Uuid| {
        let asked = asked.clone();
        let answer = answer.clone();
        async move {
            assert_eq!(member, actor, "acts as the member who owns it");
            asked.lock().unwrap().push(target.provider);
            match *answer.lock().unwrap() {
                Some(code) => Err(Error::Status(code)),
                None => Ok(()),
            }
        }
    };
    // Still attached: it waits, and the revocation inside its request's window is not tried.
    let mut backoff = revocations::Backoff::default();
    assert_eq!(revocations::finish(&state, delete, &mut backoff).await?, 0);
    assert_eq!(state_of(stuck).await?, "revoking");
    assert_eq!(
        *asked.lock().unwrap(),
        [system_provider_library::connection_name(
            &stuck.simple().to_string()
        )]
    );
    // A refused revocation backs off: the next pass does not ask again at once.
    let first = asked.lock().unwrap().clone();
    asked.lock().unwrap().clear();
    assert_eq!(revocations::finish(&state, delete, &mut backoff).await?, 0);
    assert!(asked.lock().unwrap().is_empty());
    *asked.lock().unwrap() = first;
    // The owner detached it: the gateway deletes it and the revoke is finished.
    *answer.lock().unwrap() = None;
    assert_eq!(
        revocations::finish(&state, delete, &mut revocations::Backoff::default()).await?,
        1
    );
    assert_eq!(state_of(stuck).await?, "revoked");
    assert_eq!(state_of(fresh).await?, "revoking");
    // Nothing is left to try.
    asked.lock().unwrap().clear();
    assert_eq!(
        revocations::finish(&state, delete, &mut revocations::Backoff::default()).await?,
        0
    );
    assert!(asked.lock().unwrap().is_empty());
    Ok(())
}
