use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::http::StatusCode;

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
    // This database test runs alone in the repository's existing test runner.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "provider-fixture");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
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
        "cursor",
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
    let saved: Value =
        sqlx::query_scalar("SELECT row_to_json(p) FROM provider_connections p WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(saved["state"], "pending");
    assert!(!saved.to_string().contains(key));
    authorize_credential(
        &pool,
        actor,
        &system_provider_library::connection_name(&id.simple().to_string()),
    )
    .await?;
    assert!(
        authorize_credential(
            &pool,
            Uuid::new_v4(),
            &system_provider_library::connection_name(&id.simple().to_string())
        )
        .await
        .is_err()
    );
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(other)
        .execute(&pool)
        .await?;
    let personal = insert(&pool, Some(actor), "personal", "mine").await?;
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
