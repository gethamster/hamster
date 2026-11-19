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
    let select = |name: &str, revision: i64| {
        serde_json::from_value::<environment::Selection>(
            json!({"name":name,"expectedRevision":revision}),
        )
        .unwrap()
    };
    let initial = list(State(state.clone()), user, Path((org, project)))
        .await?
        .0;
    assert_eq!(
        initial["deliveryEnvironment"],
        json!({"name":"","revision":1})
    );
    assert!(matches!(
        environment::select(
            State(state.clone()),
            outsider,
            Path((org, project)),
            Json(select("preview", 1))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    let selected = environment::select(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(select("preview", 1)),
    )
    .await?
    .0;
    assert_eq!(selected, json!({"name":"preview","revision":2}));
    assert_eq!(
        environment::select(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(select("preview", 2))
        )
        .await?
        .0,
        selected
    );
    assert!(matches!(
        environment::select(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(select("production", 1))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        environment::select(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(select("../preview", 2))
        )
        .await,
        Err(AppError::Invalid(_))
    ));
    assert_eq!(
        list(State(state.clone()), user, Path((org, other_project)))
            .await?
            .0["deliveryEnvironment"],
        json!({"name":"","revision":1})
    );
    let flag = |enabled: bool| preview_links::Setting::from_enabled(enabled);
    assert_eq!(
        initial["previewLinks"]["enabled"],
        json!(false),
        "previews are off by default"
    );
    assert!(matches!(
        preview_links::set(
            State(state.clone()),
            outsider,
            Path((org, project)),
            Json(flag(true))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    let on = preview_links::set(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(flag(true)),
    )
    .await?
    .0;
    assert_eq!(on["enabled"], json!(true));
    let stored = list(State(state.clone()), user, Path((org, project)))
        .await?
        .0;
    assert_eq!(stored["previewLinks"]["enabled"], json!(true));
    let other = list(State(state.clone()), user, Path((org, other_project)))
        .await?
        .0;
    assert_eq!(other["previewLinks"]["enabled"], json!(false));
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
    for (environment, name, value, consumers) in [
        ("", "VISIBLE", "project", vec!["delivery"]),
        ("production", "VISIBLE", "environment", vec!["delivery"]),
        ("", "OVERRIDDEN", "must-not-fall-back", vec!["delivery"]),
        ("production", "OVERRIDDEN", "build-only", vec!["build"]),
        ("", "BUILD_ONLY", "not-for-delivery", vec!["build"]),
    ] {
        sqlx::query("INSERT INTO project_variables(project_id,environment,name,kind,value,consumers) VALUES($1,$2,$3,'variable',$4,$5)")
            .bind(project).bind(environment).bind(name).bind(value).bind(consumers).execute(&state.pool).await?;
    }
    sqlx::query("INSERT INTO project_variables(project_id,name,kind,value,consumers) VALUES($1,'VISIBLE','variable','other-project',ARRAY['delivery'])")
        .bind(other_project).execute(&state.pool).await?;
    let mut conn = state.pool.acquire().await?;
    let defaults = delivery_snapshot(&mut conn, project, "").await?;
    assert_eq!(
        defaults["values"],
        json!({"VISIBLE":"project","OVERRIDDEN":"must-not-fall-back"})
    );
    let production = delivery_snapshot(&mut conn, project, "production").await?;
    assert_eq!(production["values"], json!({"VISIBLE":"environment"}));
    assert_eq!(
        delivery_snapshot(&mut conn, other_project, "production").await?["values"],
        json!({"VISIBLE":"other-project"})
    );
    assert!(
        !production
            .to_string()
            .contains("opaque-credential-reference")
    );
    assert_eq!(
        json!(build_snapshot(&mut conn, project, "production").await?),
        json!({"BUILD_ONLY":"not-for-delivery","OVERRIDDEN":"build-only"})
    );
    assert!(
        build_snapshot(&mut conn, other_project, "production")
            .await?
            .is_empty()
    );
    sqlx::query("INSERT INTO project_variables(project_id,environment,name,kind,value,consumers) VALUES($1,'production','BUILD_ONLY','variable','hidden',ARRAY['delivery'])")
        .bind(project).execute(&mut *conn).await?;
    assert_eq!(
        json!(build_snapshot(&mut conn, project, "production").await?),
        json!({"OVERRIDDEN":"build-only"})
    );
    assert_eq!(
        json!(build_snapshot(&mut conn, project, "another").await?),
        json!({"BUILD_ONLY":"not-for-delivery"})
    );
    sqlx::query("UPDATE project_variables SET consumers=ARRAY['build'] WHERE project_id=$1 AND kind='secret'").bind(project).execute(&mut *conn).await?;
    assert!(build_secrets_snapshot(&mut conn, project, "").await?["DEPLOY_KEY"]["id"].is_string());
    sqlx::query("UPDATE project_variables SET consumers=ARRAY['delivery'] WHERE project_id=$1 AND kind='secret'").bind(project).execute(&mut *conn).await?;
    assert!(matches!(
        delivery_snapshot(&mut conn, project, "").await,
        Err(AppError::Unavailable(_))
    ));
    let default_id = Uuid::new_v4();
    let override_id = Uuid::new_v4();
    for (id, environment, consumer) in [
        (default_id, "", "publication"),
        (override_id, "release", "deployment"),
    ] {
        sqlx::query("INSERT INTO project_variables(id,project_id,environment,name,kind,secret_reference,consumers) VALUES($1,$2,$3,'STEP_TOKEN','secret','test-reference',$4)")
            .bind(id).bind(project).bind(environment).bind(vec![consumer]).execute(&mut *conn).await?;
    }
    let publication = binding_snapshot(&mut conn, project, "release", "publication").await?;
    let deployment = binding_snapshot(&mut conn, project, "release", "deployment").await?;
    assert_eq!(publication["secrets"], json!({}));
    assert_eq!(
        deployment["secrets"]["STEP_TOKEN"]["id"],
        json!(override_id)
    );
    assert!(
        binding_snapshot(&mut conn, other_project, "release", "deployment").await?["secrets"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert!(
        binding_snapshot(&mut conn, project, "release", "build").await?["secrets"]
            .get("STEP_TOKEN")
            .is_none()
    );
    Ok(())
}
