use super::*;

/// Our Git is under `/git/` on the installation's public origin once it holds a credential;
/// a named address replaces that, and without either there is no Our Git.
#[test]
fn our_git_is_under_the_public_origin_unless_named() {
    let origin = || Some("https://studio.example".to_owned());
    assert_eq!(
        default_base(None, origin(), None, true).as_deref(),
        Some("https://studio.example/git/")
    );
    assert_eq!(
        default_base(None, Some("https://studio.example/".into()), None, true).as_deref(),
        Some("https://studio.example/git/")
    );
    assert_eq!(
        default_base(Some("http://10.0.0.4:17420/".into()), origin(), None, true).as_deref(),
        Some("http://10.0.0.4:17420/")
    );
    assert_eq!(default_base(None, origin(), None, false), None);
    assert_eq!(default_base(None, None, None, true), None);
}

/// A loopback origin, which thread sandboxes cannot reach, uses the Git listener on the
/// sandbox bridge, and a credential may go only to that listener's address. A public origin
/// keeps its own address.
#[test]
fn a_loopback_origin_uses_the_sandbox_git_listener() {
    let listen = Some("192.168.139.3:17411".parse().unwrap());
    let local = || Some("http://127.0.0.1:17410".to_owned());
    let base = default_base(None, local(), listen, true);
    assert_eq!(base.as_deref(), Some("http://192.168.139.3:17411/git/"));
    assert_eq!(
        default_base(None, Some("https://studio.example".into()), listen, true).as_deref(),
        Some("https://studio.example/git/")
    );
    assert_eq!(
        default_base(Some("http://10.0.0.4:17420/".into()), local(), listen, true).as_deref(),
        Some("http://10.0.0.4:17420/")
    );
    assert_eq!(default_base(None, local(), listen, false), None);
    let base = url::Url::parse(&base.unwrap()).unwrap();
    assert_eq!(
        listener_ips(&base, listen).as_deref(),
        Some(r#"["192.168.139.3"]"#)
    );
    let public = url::Url::parse("https://studio.example/git/").unwrap();
    assert_eq!(listener_ips(&public, listen), None);
    assert_eq!(listener_ips(&base, None), None);
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_source_enrollment_is_scoped_replayable_and_keeps_credentials_out_of_postgres()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("source_enrollment", 6).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use crate::model_access::smoke::{body, get, http, seed};
    use axum::http::StatusCode;
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_SANDBOX_ACCESS_TENANT",
        "STUDIO_OUR_GIT_URL",
        "STUDIO_OUR_GIT_ALLOWED_IPS",
        "STUDIO_SANDBOX_ACCESS_URL",
    ]);
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "source-enrollment-test");
        std::env::set_var("STUDIO_OUR_GIT_URL", "https://source.example.test/");
        std::env::remove_var("STUDIO_OUR_GIT_ALLOWED_IPS");
        std::env::remove_var("STUDIO_SANDBOX_ACCESS_URL");
    }
    let (state, app, cookie, session) = seed(pool.clone()).await?;
    let app = app.merge(crate::providers::router().with_state(state.clone()));
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    let other = Uuid::new_v4();
    for (id, slug) in [(project, "source-one"), (other, "source-two")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(org)
            .bind(slug)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(id).bind(org).execute(&pool).await?;
    }
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let id = Uuid::new_v4();
    let token = "synthetic-source-credential-must-not-be-stored";
    let input = |branch: &str| Enrollment {
        operation_id: id,
        full_name: "team/project".into(),
        base_branch: branch.into(),
        token: token.into(),
    };
    assert!(matches!(
        enroll(
            State(state.clone()),
            user,
            Path((org, Uuid::new_v4())),
            Json(input("main"))
        )
        .await,
        // A project that does not exist has no Git permission to check.
        Err(AppError::NotFound | AppError::Forbidden)
    ));
    assert!(matches!(
        enroll(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input("main"))
        )
        .await,
        Err(AppError::Unavailable(_))
    ));
    let stored: Value =
        sqlx::query_scalar("SELECT row_to_json(p) FROM provider_connections p WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored["state"], "pending");
    assert!(!stored.to_string().contains(token));
    let selected: bool =
        sqlx::query_scalar("SELECT selected FROM our_git_repositories WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert!(!selected);
    assert!(matches!(
        enroll(
            State(state.clone()),
            user,
            Path((org, other)),
            Json(input("main"))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        enroll(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input("other"))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    crate::providers::authorize_credential(
        &pool,
        actor,
        &system_provider_library::connection_name(&id.simple().to_string()),
    )
    .await?;
    assert!(
        crate::providers::authorize_credential(
            &pool,
            Uuid::new_v4(),
            &system_provider_library::connection_name(&id.simple().to_string())
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE provider_connections SET state='active',selected=true WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    let replay = enroll(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(input("main")),
    )
    .await?
    .0;
    assert_eq!(replay["repositoryId"], json!(id));
    assert_eq!(replay["selected"], false);
    assert!(!replay.to_string().contains(token));
    assert!(!crate::providers::selected(&pool,org,Some(actor)).await?.values().any(|name|name==&system_provider_library::connection_name(&id.simple().to_string())));
    let listed = body(get(&app, "/api/v1/providers", &cookie).await).await;
    assert!(!listed.to_string().contains(&id.to_string()));
    let response = http(
        &app,
        &format!("/api/v1/providers/{id}"),
        json!({"action":"select","revision":1}),
        None,
        &cookie,
        session["csrfToken"].as_str().unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    Ok(())
}

/// A repository held by several projects names each one the member lacks Merge Git in.
#[test]
fn a_claim_refusal_names_every_project_missing_merge_git() {
    let refusal = claim_refusal(
        "gethamster/oss-sre",
        &[("Platform".into(), false), ("oss-sre".into(), true)],
    );
    assert_eq!(
        refusal.answer().1["error"],
        "gethamster/oss-sre is also in the project Platform and the archived project oss-sre. \
         To add it here, you need Merge Git there too. An admin of this instance can give it in \
         Settings > Access."
    );
}
