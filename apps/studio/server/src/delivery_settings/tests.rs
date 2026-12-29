use super::*;

fn offer(sizes: &[&str]) -> Vec<String> {
    order(sizes.iter().map(|size| (*size).to_owned()).collect())
}

fn settings(docker: &str, size: &str, largest: &str) -> Settings {
    Settings {
        docker: docker.into(),
        size: size.into(),
        largest_size: largest.into(),
    }
}

#[test]
fn a_host_offers_the_base_size_and_known_sizes_smallest_first() {
    assert_eq!(offer(&[]), ["standard"]);
    assert_eq!(
        offer(&["extra-large", "huge", "small", "large"]),
        ["small", "standard", "large", "extra-large"]
    );
}

#[test]
fn the_defaults_on_a_host_without_larger_sizes_stay_standard() {
    // Hosted stays Standard: its owner offers only the base size.
    let effective = Settings::default().effective(&offer(&["standard"]));
    assert_eq!(effective, settings("automatic", "standard", "standard"));
    // Today's Foundry setup offers Large, so the default largest size is kept.
    let effective = Settings::default().effective(&offer(&["standard", "large"]));
    assert_eq!(effective, settings("automatic", "standard", "large"));
}

#[test]
fn a_size_the_host_no_longer_offers_falls_back_to_the_nearest_offered() {
    let stored = settings("off", "extra-large", "extra-large");
    assert_eq!(
        stored.effective(&offer(&["standard", "large"])),
        settings("off", "large", "large")
    );
    let small = settings("always", "small", "small");
    assert_eq!(
        small.effective(&offer(&["standard"])),
        settings("always", "standard", "standard")
    );
}

#[test]
fn a_change_takes_only_offered_sizes_and_a_largest_size_not_below_the_default() {
    let offered = offer(&["small", "standard", "large"]);
    let current = Settings::default();
    let change = |docker: Option<&str>, size: Option<&str>, largest: Option<&str>| Change {
        docker: docker.map(str::to_owned),
        size: size.map(str::to_owned),
        largest_size: largest.map(str::to_owned),
        preview_links: None,
    };
    assert_eq!(
        apply(&current, &change(Some("off"), None, None), &offered).unwrap(),
        settings("off", "standard", "large")
    );
    assert_eq!(
        apply(
            &current,
            &change(None, Some("small"), Some("standard")),
            &offered
        )
        .unwrap(),
        settings("automatic", "small", "standard")
    );
    for refused in [
        change(None, None, None),
        change(Some("kata"), None, None),
        change(None, Some("extra-large"), None),
        change(None, Some("large"), Some("standard")),
    ] {
        let error = apply(&current, &refused, &offered).unwrap_err();
        assert!(matches!(error, AppError::Invalid(_)), "{refused:?}");
    }
    let AppError::Invalid(message) =
        apply(&current, &change(None, Some("extra-large"), None), &offered).unwrap_err()
    else {
        unreachable!()
    };
    assert_eq!(
        message,
        "This installation offers these sizes: small, standard, large. Choose one of them."
    );
}

#[test]
fn people_read_a_size_and_docker_state_in_plain_words() {
    assert_eq!(
        sandbox_words(Some("large"), Some(true)).as_deref(),
        Some("Large, with Docker")
    );
    assert_eq!(
        sandbox_words(Some("standard"), Some(false)).as_deref(),
        Some("Standard, without Docker")
    );
    assert_eq!(sandbox_words(None, None), None);
    let view = view(
        Uuid::nil(),
        &Settings::default(),
        &offer(&["standard"]),
        false,
    );
    let text = view.to_string().to_lowercase();
    assert!(!text.contains("kata"), "{text}");
    assert_eq!(view["sizes"][0]["label"], "Standard");
    assert_eq!(view["dockerModes"][0]["label"], "Automatic");
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_admins_set_delivery_and_a_contributors_agent_is_refused() -> anyhow::Result<()> {
    use std::sync::Arc;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("delivery_settings", 4).await?;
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
            installation: "delivery-settings-test".into(),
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
    let (admin, contributor, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = state.pool.begin().await?;
    for user in [admin, contributor] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Delivery test')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, admin).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'first','first')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(contributor)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
        .bind(Uuid::new_v4()).bind(org).bind(org).bind(contributor).execute(&mut *tx).await?;
    tx.commit().await?;

    // Before any owner said, only the base size is offered and there is nothing to pick.
    let initial = read_in(state, admin, org, project).await?;
    assert_eq!(
        (
            &initial["docker"],
            &initial["size"],
            &initial["largestSize"]
        ),
        (&json!("automatic"), &json!("standard"), &json!("standard"))
    );
    assert_eq!(initial["chooseSize"], json!(false));
    assert_eq!(initial["previewLinks"]["enabled"], json!(false));

    record_offer(
        &state.pool,
        &json!(["small", "standard", "large", "huge"]),
        None,
    )
    .await?;
    assert_eq!(offered(&state.pool).await?, ["small", "standard", "large"]);
    let change = Change {
        docker: Some("off".into()),
        size: Some("small".into()),
        largest_size: Some("large".into()),
        preview_links: Some(true),
    };
    let saved = save_in(state, admin, org, project, &change).await?;
    assert_eq!(
        (&saved["docker"], &saved["size"], &saved["largestSize"]),
        (&json!("off"), &json!("small"), &json!("large"))
    );
    assert_eq!(saved["previewLinks"]["enabled"], json!(true));
    assert_eq!(saved["chooseSize"], json!(true));

    // A Contributor across the organization (not an admin) cannot change them over MCP.
    let grant = crate::agent_access::Grant {
        id: Uuid::new_v4(),
        actor_id: contributor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    let refused =
        crate::system_mcp::delivery_execute_for_tests(state, &grant, &json!({"docker":"always"}))
            .await;
    assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
    // The database refuses a largest size below the default, whatever writes it.
    let below = sqlx::query(
        "UPDATE projects SET delivery_largest_size='small',delivery_size='large' WHERE id=$1",
    )
    .bind(project)
    .execute(&state.pool)
    .await;
    assert!(below.is_err());
    // The owner gets the stored settings, limited to what the host offers.
    record_offer(&state.pool, &json!(["standard"]), None).await?;
    let row = sqlx::query(
        "SELECT delivery_docker,delivery_size,delivery_largest_size FROM projects WHERE id=$1",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(
        stored(&row)
            .effective(&offered(&state.pool).await?)
            .to_owner(),
        json!({"docker":"off","size":"standard","largestSize":"standard"})
    );
    Ok(())
}
