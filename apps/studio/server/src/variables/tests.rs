use super::*;
use std::sync::Arc;

#[test]
fn validates_variable_names_environments_and_consumer_bindings() {
    let mut value =
        json!({"name":"API_ORIGIN","value":"https://example.test","consumers":["build","build"]});
    let input: Input = serde_json::from_value(value.clone()).unwrap();
    assert!(input.validate().is_ok());
    assert_eq!(input.consumers.len(), 1);
    value["name"] = json!("API-ORIGIN");
    assert!(
        serde_json::from_value::<Input>(value.clone())
            .unwrap()
            .validate()
            .is_err()
    );
    value["name"] = json!("API_ORIGIN");
    value["environment"] = json!("../production");
    assert!(
        serde_json::from_value::<Input>(value.clone())
            .unwrap()
            .validate()
            .is_err()
    );
    value["environment"] = json!("production");
    value["consumers"] = json!(["all"]);
    assert!(serde_json::from_value::<Input>(value).is_err());
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_project_variables_are_scoped_versioned_and_hide_secret_references()
-> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("project_variables", 4).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "project-variable-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let outcome = exercise(&state).await;
    scratch.drop().await?;
    outcome
}

async fn exercise(state: &AppState) -> anyhow::Result<()> {
    let actor = Uuid::new_v4();
    let stranger = Uuid::new_v4();
    let project = Uuid::new_v4();
    let other_project = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    for user in [actor, stranger] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Variable test')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    for (id, slug) in [(project, "first"), (other_project, "second")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(org)
            .bind(slug)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let outsider = CurrentUser {
        user_id: stranger,
        session_id: Uuid::new_v4(),
    };
    let input = |value: &str, revision: Option<i64>| {
        serde_json::from_value::<Input>(json!({
        "name":"API_ORIGIN","environment":"production","value":value,"consumers":["build"],"expectedRevision":revision,
    })).unwrap()
    };
    let first = save(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(input("first", None)),
    )
    .await?
    .0;
    assert_eq!(first["revision"], 1);
    let id: Uuid = serde_json::from_value(first["id"].clone())?;
    assert!(matches!(
        save(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input("stale", None))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let updated = save(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(input("second", Some(1))),
    )
    .await?
    .0;
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["consumers"], json!(["build"]));
    assert!(matches!(
        list(State(state.clone()), outsider, Path((org, project))).await,
        Err(AppError::Forbidden)
    ));
    assert_eq!(
        list(State(state.clone()), user, Path((org, other_project)))
            .await?
            .0["variables"],
        json!([])
    );
    sqlx::query("INSERT INTO project_variables(project_id,name,kind,secret_reference) VALUES($1,'DEPLOY_KEY','secret','opaque-credential-reference')").bind(project).execute(&state.pool).await?;
    let rows = list(State(state.clone()), user, Path((org, project)))
        .await?
        .0;
    let secret = rows["variables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == "secret")
        .unwrap();
    assert!(secret.get("value").is_none());
    assert!(secret.get("secretReference").is_none());
    assert!(!rows.to_string().contains("opaque-credential-reference"));
    assert!(matches!(
        remove(
            State(state.clone()),
            user,
            Path((org, project, id)),
            Query(Revision { revision: 1 })
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(
        remove(
            State(state.clone()),
            user,
            Path((org, project, id)),
            Query(Revision { revision: 2 })
        )
        .await?,
        StatusCode::NO_CONTENT
    );
    Ok(())
}
