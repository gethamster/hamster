use super::*;
use std::sync::Arc;
use studio_identity::settings::{
    Authority, Availability, Caller, Form, InputValue, SafeValue, Target, ValueKind,
};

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

fn row_form(value: &str, consumers: &[&str]) -> Form {
    let mut form = Form::new();
    form.insert("value", InputValue::Text(value.into()));
    form.insert(
        "consumers",
        InputValue::Many(consumers.iter().map(|name| (*name).to_owned()).collect()),
    );
    form
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_variable_rows_answer_one_owner_per_row() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("variable_rows", 4).await?;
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
            installation: "variable-rows-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let outcome = exercise_rows(&state).await;
    scratch.drop().await?;
    outcome
}

async fn exercise_rows(state: &AppState) -> anyhow::Result<()> {
    use crate::variables::rows;

    let manager = Uuid::new_v4();
    let outsider = Uuid::new_v4();
    let project = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    for user in [manager, outsider] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Variable rows')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, manager).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'rows','rows')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let caller = |user: Uuid| Caller {
        authority: Authority::Browser(CurrentUser {
            user_id: user,
            session_id: Uuid::new_v4(),
        }),
        target: Target::Project(project),
    };
    let (as_manager, as_outsider) = (caller(manager), caller(outsider));

    let variable = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO project_variables(id,project_id,environment,name,kind,value,consumers) \
         VALUES($1,$2,'production','API_ORIGIN','variable','https://example.test',ARRAY['build'])",
    )
    .bind(variable)
    .bind(project)
    .execute(&state.pool)
    .await?;
    sqlx::query(
        "INSERT INTO project_variables(project_id,name,kind,secret_reference) \
         VALUES($1,'DEPLOY_KEY','secret',$2)",
    )
    .bind(project)
    .bind(sealed::reference(Uuid::new_v4()))
    .execute(&state.pool)
    .await?;

    let listed = rows::list_rows(state, as_manager).await?;
    assert_eq!(listed.len(), 2);
    let variable_row = listed
        .iter()
        .find(|row| row.label == "API_ORIGIN (production)")
        .expect("the variable row");
    assert_eq!(variable_row.id, variable.to_string());
    assert_eq!(variable_row.revision, 1);
    assert!(matches!(variable_row.kind, ValueKind::Fields { .. }));
    match &variable_row.availability {
        Availability::Changeable {
            value: SafeValue::Fields(fields),
        } => {
            assert!(matches!(
                fields.get("value"),
                Some(SafeValue::Text(value)) if value == "https://example.test"
            ));
            assert!(
                matches!(fields.get("consumers"), Some(SafeValue::Many(names)) if names == &vec!["build".to_owned()])
            );
        }
        _ => panic!("a plain variable's row is changeable"),
    }
    let secret_row = listed
        .iter()
        .find(|row| row.label == "DEPLOY_KEY")
        .expect("the secret row");
    assert!(matches!(secret_row.kind, ValueKind::Secret));
    assert!(matches!(
        &secret_row.availability,
        Availability::NeedsPerson {
            value: SafeValue::SecretPresence { present: true },
            ..
        }
    ));

    // The row path and the page's own route answer the same caller the same way.
    assert!(
        rows::list_rows(state, as_outsider).await?.is_empty(),
        "the row path shows nothing to someone the page refuses"
    );
    assert!(matches!(
        list(
            State(state.clone()),
            CurrentUser {
                user_id: outsider,
                session_id: Uuid::new_v4(),
            },
            Path((org, project))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        rows::change_row(
            state,
            as_outsider,
            &variable.to_string(),
            1,
            row_form("stolen", &["build"])
        )
        .await,
        Err(AppError::Forbidden)
    ));

    // A stale revision is the page's own conflict, and it changes nothing.
    assert!(matches!(
        rows::change_row(
            state,
            as_manager,
            &variable.to_string(),
            2,
            row_form("stale", &["build"])
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let stored: String = sqlx::query_scalar("SELECT value FROM project_variables WHERE id=$1")
        .bind(variable)
        .fetch_one(&state.pool)
        .await?;
    assert_eq!(stored, "https://example.test");

    // An unknown consumer is refused before the write, as the page's validation refuses it.
    assert!(matches!(
        rows::change_row(
            state,
            as_manager,
            &variable.to_string(),
            1,
            row_form("nonsense", &["nonsense"])
        )
        .await,
        Err(AppError::Invalid(_))
    ));

    let saved = rows::change_row(
        state,
        as_manager,
        &variable.to_string(),
        1,
        row_form("https://next.test", &["delivery", "build"]),
    )
    .await?;
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.label, "API_ORIGIN (production)");
    match &saved.availability {
        Availability::Changeable {
            value: SafeValue::Fields(fields),
        } => {
            assert!(matches!(
                fields.get("value"),
                Some(SafeValue::Text(value)) if value == "https://next.test"
            ));
            assert!(matches!(
                fields.get("consumers"),
                Some(SafeValue::Many(names))
                    if names == &vec!["delivery".to_owned(), "build".to_owned()]
            ));
        }
        _ => panic!("the committed row is changeable"),
    }
    let saves: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE org_id=$1 AND resource_id=$2 \
         AND action='project.variable.save'",
    )
    .bind(org)
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(saves, 1, "the row write leaves the page's own audit trail");

    rows::end_row(state, as_manager, &variable.to_string(), 2).await?;
    let left: Option<String> = sqlx::query_scalar("SELECT name FROM project_variables WHERE id=$1")
        .bind(variable)
        .fetch_optional(&state.pool)
        .await?;
    assert!(left.is_none());
    assert!(matches!(
        rows::end_row(state, as_manager, &variable.to_string(), 2).await,
        Err(AppError::Conflict(_))
    ));

    // A secret ends through its own revoke and delete, at its revision.
    let secret = Uuid::parse_str(&secret_row.id)?;
    assert!(matches!(
        rows::end_row(state, as_manager, &secret_row.id, secret_row.revision + 1).await,
        Err(AppError::Conflict(_))
    ));
    assert!(
        rows::row_on(state, project, secret).await?.is_some(),
        "a stale end leaves the secret in place"
    );
    if secret_store::available() {
        rows::end_row(state, as_manager, &secret_row.id, secret_row.revision).await?;
        assert!(rows::row_on(state, project, secret).await?.is_none());
    } else {
        assert!(
            matches!(
                rows::end_row(state, as_manager, &secret_row.id, secret_row.revision).await,
                Err(AppError::Unavailable(_))
            ),
            "without a credential store the secret cannot be revoked, so the row stays"
        );
        assert!(rows::row_on(state, project, secret).await?.is_some());
    }
    Ok(())
}
