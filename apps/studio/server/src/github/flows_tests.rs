use super::*;
use sqlx::PgPool;

#[test]
fn a_sync_reads_again_only_installations_whose_reach_changed() {
    let reach = |pairs: &[(u64, &[u64])]| -> system_github_authority::Reach {
        pairs
            .iter()
            .map(|(id, repos)| (*id, repos.iter().copied().collect()))
            .collect()
    };
    let before = reach(&[(11, &[101]), (12, &[201, 202])]);
    // A new organization shared, and a repository added to another; the large account is as before.
    let after = reach(&[(11, &[101]), (12, &[201, 202, 203]), (13, &[301])]);
    assert_eq!(changed_reach(Some(&before), &after), vec![12, 13]);
    // An installation the member no longer reaches is read again too.
    assert_eq!(changed_reach(Some(&after), &before), vec![12, 13]);
    assert!(changed_reach(Some(&before), &before).is_empty());
    assert_eq!(changed_reach(None, &after), vec![11, 12, 13]);
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_labelled_flow_is_single_use_member_bound_and_expires() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_flows", exercise).await
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let (member, other) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(member, "Member"), (other, "Other")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await?;
    }
    let random = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
    let flow = format!("acme.{random}");
    record_flow(&pool, &flow, member, None, None)
        .await
        .map_err(|_| anyhow::anyhow!("record flow"))?;

    // Another member, or the same random part under another Studio's label, is refused.
    assert!(matches!(
        take_flow(&pool, &flow, other).await,
        Err(AppError::LoginExpired)
    ));
    assert!(matches!(
        take_flow(&pool, &format!("other.{random}"), member).await,
        Err(AppError::LoginExpired)
    ));
    assert!(matches!(
        take_flow(&pool, &random, member).await,
        Err(AppError::LoginExpired)
    ));
    // The member who started it consumes the labelled state exactly once.
    assert_eq!(
        take_flow(&pool, &flow, member).await.ok(),
        Some((None, None))
    );
    assert!(matches!(
        take_flow(&pool, &flow, member).await,
        Err(AppError::LoginExpired)
    ));

    // A stale flow is refused even for its own member.
    let stale = format!(
        "acme.{}",
        random_state().map_err(|_| anyhow::anyhow!("random state"))?
    );
    record_flow(&pool, &stale, member, None, None)
        .await
        .map_err(|_| anyhow::anyhow!("record flow"))?;
    sqlx::query("UPDATE github_flows SET expires_at=now()-interval '1 second' WHERE state_hash=$1")
        .bind(hash(&stale))
        .execute(&pool)
        .await?;
    assert!(matches!(
        take_flow(&pool, &stale, member).await,
        Err(AppError::LoginExpired)
    ));

    // A repeated callback reports a connect only when this member just finished one.
    let done = |pool: PgPool| async move {
        just_connected(&pool, member)
            .await
            .map_err(|_| anyhow::anyhow!("just_connected"))
    };
    assert!(!done(pool.clone()).await?);
    let org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Acme','acme')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,1,'octo')",
    )
    .bind(member)
    .execute(&pool)
    .await?;
    assert!(
        !done(pool.clone()).await?,
        "linked, but no installation connected"
    );
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,7,'octo','User',$2)")
        .bind(org)
        .bind(member)
        .execute(&pool)
        .await?;
    assert!(done(pool.clone()).await?);
    assert!(
        !just_connected(&pool, other)
            .await
            .map_err(|_| anyhow::anyhow!("just_connected"))?
    );
    sqlx::query(
        "UPDATE member_github_accounts SET linked_at=now()-interval '11 minutes' WHERE user_id=$1",
    )
    .bind(member)
    .execute(&pool)
    .await?;
    assert!(
        !done(pool.clone()).await?,
        "an old connect is not this callback"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_an_app_flow_and_a_link_flow_never_stand_in_for_each_other() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_app_flows", |pool| async move {
        let member = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Admin')")
            .bind(member)
            .execute(&pool)
            .await?;
        let state = || random_state().map_err(|_| anyhow::anyhow!("random state"));
        let (app, link) = (state()?, state()?);
        record_app_flow(&pool, &app, member)
            .await
            .map_err(|_| anyhow::anyhow!("record app flow"))?;
        record_flow(&pool, &link, member, None, None)
            .await
            .map_err(|_| anyhow::anyhow!("record flow"))?;
        assert!(matches!(
            take_flow(&pool, &app, member).await,
            Err(AppError::LoginExpired)
        ));
        assert!(matches!(
            take_app_flow(&pool, &link, member).await,
            Err(AppError::LoginExpired)
        ));
        assert!(take_app_flow(&pool, &app, member).await.is_ok());
        assert!(matches!(
            take_app_flow(&pool, &app, member).await,
            Err(AppError::LoginExpired)
        ));
        assert_eq!(
            take_flow(&pool, &link, member).await.ok(),
            Some((None, None))
        );
        Ok(())
    })
    .await
}

struct NotificationFixture {
    state: AppState,
    org: Uuid,
    member: Uuid,
    events: tokio::sync::mpsc::UnboundedReceiver<Value>,
    server: tokio::task::JoinHandle<()>,
    release: std::sync::Arc<tokio::sync::Notify>,
    deliveries: Vec<tokio::task::JoinHandle<()>>,
    /// Restores `STUDIO_DEV_WEBHOOKS` when the fixture ends.
    _webhooks: crate::integrations::conversations::fake_harness::Environment,
}

impl Drop for NotificationFixture {
    fn drop(&mut self) {
        for delivery in &self.deliveries {
            delivery.abort();
        }
        self.release.notify_waiters();
        self.server.abort();
    }
}

impl NotificationFixture {
    async fn new(pool: PgPool) -> anyhow::Result<Self> {
        Self::with_stalled_receiver(pool, false).await
    }

    async fn with_stalled_receiver(pool: PgPool, stalled: bool) -> anyhow::Result<Self> {
        use axum::{Router, routing::post};
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        // The receiver below is on loopback. Test builds send setup notifications through
        // `Sender::for_config` (`system_mcp/setup.rs:226-227`), which calls a loopback receiver
        // only with `STUDIO_DEV_WEBHOOKS=loopback`; a non-test build uses `Sender::default`.
        let webhooks = crate::integrations::conversations::fake_harness::Environment::keys(&[
            "STUDIO_DEV_WEBHOOKS",
        ]);
        // SAFETY: database tests run one at a time.
        unsafe { std::env::set_var("STUDIO_DEV_WEBHOOKS", "loopback") };
        let (state, ..) = crate::model_access::smoke::seed(pool.clone()).await?;
        let member = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Notification member')")
            .bind(member)
            .execute(&pool)
            .await?;
        let mut tx = pool.begin().await?;
        let org = state.authz.personal_org_in_tx(&mut tx, member).await?;
        let (project, grant) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Notifications','notifications','tenant','notifications')")
            .bind(project).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(member).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Notifications',$5,now()+interval '1 hour')")
            .bind(grant).bind(member).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        let (sender, events) = tokio::sync::mpsc::unbounded_channel();
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let released = release.clone();
        let router = Router::new().route(
            "/hook",
            post(move |Json(body): Json<Value>| {
                let sender = sender.clone();
                let released = released.clone();
                async move {
                    let _ = sender.send(body);
                    if stalled {
                        released.notified().await;
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/hook", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
            unsafe {
                std::env::set_var(
                    "STUDIO_HARNESS_SERVICE_SECRET",
                    "isolated-studio-test-secret-for-column-sealing",
                );
            }
        }
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at) VALUES($1,$2,'setup.updated','{}',$3,$4,'studio',NULL)")
            .bind(format!("sub_{}", Uuid::new_v4().simple())).bind(grant).bind(url)
            .bind(format!("whsec_{}", STANDARD.encode([5u8;32]))).execute(&pool).await?;
        studio_core::column_seal::backfill(&pool, None).await?;
        Ok(Self {
            state,
            org,
            member,
            events,
            server,
            release,
            deliveries: Vec::new(),
            _webhooks: webhooks,
        })
    }

    async fn waiting(&self) -> anyhow::Result<()> {
        super::super::device::set_progress_for_test(
            &self.state.pool,
            self.org,
            self.member,
            Some(super::super::device::Progress::Waiting),
        )
        .await?;
        Ok(())
    }

    async fn event(&mut self) -> anyhow::Result<Value> {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.events.recv())
            .await?
            .ok_or_else(|| anyhow::anyhow!("notification receiver closed"))
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_failed_browser_callback_preserves_own_waiting_device_code() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_callback_waiting", |pool| async move {
        let mut fixture = NotificationFixture::new(pool).await?;
        fixture.waiting().await?;
        let flow = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
        record_flow(
            &fixture.state.pool,
            &flow,
            fixture.member,
            Some(fixture.org),
            None,
        )
        .await
        .map_err(|_| anyhow::anyhow!("record flow"))?;
        sqlx::query(
            "UPDATE github_flows SET expires_at=now()-interval '1 second' WHERE state_hash=$1",
        )
        .bind(hash(&flow))
        .execute(&fixture.state.pool)
        .await?;
        let response = callback(
            State(fixture.state.clone()),
            Ok(CurrentUser {
                user_id: fixture.member,
                session_id: Uuid::new_v4(),
            }),
            Query(Callback {
                state: Some(flow),
                code: Some("failed-code".into()),
                installation_id: None,
                setup_action: None,
            }),
        )
        .await;
        let event = fixture.event().await?;
        assert_eq!(event["name"], "setup.updated");
        assert_eq!(event["data"]["ok"], false);
        let detail = event["data"]["detail"].as_str().expect("failure detail");
        assert!(
            !detail.contains("Call update github/installations"),
            "{detail}"
        );
        assert!(
            detail.contains("original code and verification link were not retained"),
            "{detail}"
        );
        assert!(
            detail.contains("browser step failed")
                && detail.contains("Do not start another authorization"),
            "{detail}"
        );
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let location = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .expect("redirect location");
        assert!(
            location.starts_with("/?githubConnectionError=")
                && location.contains("&githubScope=organization"),
            "{location}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_stale_device_settlement_sends_no_notification() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_stale_notification", |pool| async move {
        let mut fixture = NotificationFixture::new(pool).await?;
        fixture.waiting().await?;
        for result in [
            Err(AppError::LoginExpired),
            Err(AppError::Forbidden),
            Ok(()),
        ] {
            super::super::device::settle_for_test(
                &fixture.state,
                fixture.org,
                fixture.member,
                "replaced-handle",
                result,
            )
            .await;
            assert!(
                fixture.events.try_recv().is_err(),
                "stale device attempt sent a notification"
            );
            assert_eq!(
                super::super::device::authorization(
                    &fixture.state.pool,
                    fixture.org,
                    fixture.member
                )
                .await?
                .map(|value| value.0),
                Some(super::super::device::Progress::Waiting),
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_browser_failure_without_device_row_only_notifies_current_source_guidance()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_callback_no_device", |pool| async move {
        let mut fixture = NotificationFixture::new(pool).await?;
        let detail = super::super::device::browser_failed(
            &fixture.state,
            FlowPurpose::Installation(fixture.org),
            fixture.member,
            "The GitHub browser step failed.",
            "GitHub did not finish connecting.",
        )
        .await;
        let event = fixture.event().await?;
        assert_eq!(
            event["data"]["detail"],
            "GitHub authorization state changed; the current step is in Source."
        );
        assert_no_authorization_material(&event);
        assert!(
            detail.contains("Call update github/installations"),
            "{detail}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_matched_success_notifies_after_deleting_the_device_row() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_device_success", |pool| async move {
        let mut fixture = NotificationFixture::new(pool).await?;
        fixture.waiting().await?;
        super::super::device::settle_for_test(
            &fixture.state,
            fixture.org,
            fixture.member,
            "fixture",
            Ok(()),
        )
        .await;
        assert!(
            super::super::device::authorization(&fixture.state.pool, fixture.org, fixture.member,)
                .await?
                .is_none()
        );
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], true);
        super::super::device::settle_for_test(
            &fixture.state,
            fixture.org,
            fixture.member,
            "fixture",
            Ok(()),
        )
        .await;
        assert!(fixture.events.try_recv().is_err());
        Ok(())
    })
    .await
}

async fn terminal_device_notification(pool: PgPool, expired: bool) -> anyhow::Result<()> {
    let mut fixture = NotificationFixture::new(pool).await?;
    fixture.waiting().await?;
    super::super::device::settle_for_test(
        &fixture.state,
        fixture.org,
        fixture.member,
        "fixture",
        Err(if expired {
            AppError::LoginExpired
        } else {
            AppError::Conflict("connection conflict".into())
        }),
    )
    .await;
    let event = fixture.event().await?;
    assert_eq!(event["name"], "setup.updated");
    assert_eq!(event["data"]["ok"], false);
    let detail = event["data"]["detail"].as_str().expect("failure detail");
    assert!(
        detail.contains("Call update github/installations"),
        "{detail}"
    );
    assert!(
        !detail.contains("Wait for the existing") && !detail.contains("KEEP-CODE"),
        "{detail}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_current_expired_device_notification_restarts() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_expired_notification", |pool| {
        terminal_device_notification(pool, true)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_current_failed_device_notification_restarts() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_failed_notification", |pool| {
        terminal_device_notification(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_unknown_or_foreign_callback_never_replaces_waiting_authorization()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_unknown_callback", |pool| async move {
        let mut fixture = NotificationFixture::new(pool.clone()).await?;
        fixture.waiting().await?;
        let mut elsewhere = NotificationFixture::new(pool.clone()).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(elsewhere.org)
            .bind(fixture.member)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE agent_connections SET actor_id=$1 WHERE actor_id=$2")
            .bind(fixture.member)
            .bind(elsewhere.member)
            .execute(&pool)
            .await?;
        elsewhere.member = fixture.member;
        super::super::device::set_progress_for_test(
            &pool,
            elsewhere.org,
            fixture.member,
            Some(super::super::device::Progress::Waiting),
        )
        .await?;
        for org in [fixture.org, elsewhere.org] {
            let open = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
            record_flow(&pool, &open, fixture.member, Some(org), None)
                .await
                .map_err(|_| anyhow::anyhow!("record open organization flow"))?;
        }
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
            .bind(other)
            .execute(&pool)
            .await?;
        let foreign = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
        record_flow(&pool, &foreign, other, Some(fixture.org), None)
            .await
            .map_err(|_| anyhow::anyhow!("record foreign flow"))?;
        for flow in [foreign, "unknown-flow".to_owned()] {
            let response = callback(
                State(fixture.state.clone()),
                Ok(CurrentUser {
                    user_id: fixture.member,
                    session_id: Uuid::new_v4(),
                }),
                Query(Callback {
                    state: Some(flow),
                    code: Some("failed-code".into()),
                    installation_id: None,
                    setup_action: None,
                }),
            )
            .await;
            let event = fixture.event().await?;
            let detail = event["data"]["detail"].as_str().expect("failure detail");
            assert!(
                !detail.contains("Call update github/installations")
                    && !detail.contains("KEEP-CODE"),
                "{detail}"
            );
            assert_eq!(
                detail,
                "GitHub authorization state changed; the current step is in Source."
            );
            assert!(
                !event["data"]["summary"]
                    .as_str()
                    .unwrap()
                    .contains("Read source")
            );
            assert_no_authorization_material(&event);
            let other_event = elsewhere.event().await?;
            assert_no_authorization_material(&other_event);
            assert_eq!(other_event["data"]["detail"], detail);
            for org in [fixture.org, elsewhere.org] {
                assert_eq!(
                    super::super::device::authorization(&pool, org, fixture.member)
                        .await?
                        .map(|value| value.0),
                    Some(super::super::device::Progress::Waiting),
                );
            }
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .expect("redirect location");
            assert!(
                location.starts_with("/?githubConnectionError="),
                "{location}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_github_restart_notification_stays_in_its_organization() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_notification_org", |pool| async move {
        let mut fixture = NotificationFixture::new(pool.clone()).await?;
        let mut elsewhere = NotificationFixture::new(pool.clone()).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(elsewhere.org)
            .bind(fixture.member)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE agent_connections SET actor_id=$1 WHERE actor_id=$2")
            .bind(fixture.member)
            .bind(elsewhere.member)
            .execute(&pool)
            .await?;
        fixture.waiting().await?;
        super::super::device::set_progress_for_test(
            &pool,
            elsewhere.org,
            fixture.member,
            Some(super::super::device::Progress::Waiting),
        )
        .await?;
        super::super::device::settle_for_test(
            &fixture.state,
            fixture.org,
            fixture.member,
            "fixture",
            Err(AppError::LoginExpired),
        )
        .await;
        let event = fixture.event().await?;
        let detail = event["data"]["detail"].as_str().expect("failure detail");
        assert!(
            detail.contains("Call update github/installations"),
            "{detail}"
        );
        assert!(
            elsewhere.events.try_recv().is_err(),
            "restart leaked to another organization's waiting authorization"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_nonadmin_callback_never_prescribes_admin_authorization() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_callback_nonadmin", |pool| async move {
        let mut fixture = NotificationFixture::new(pool.clone()).await?;
        let member = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Nonadmin')")
            .bind(member)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(fixture.org)
            .bind(member)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE agent_connections SET actor_id=$1 WHERE actor_id=$2")
            .bind(member)
            .bind(fixture.member)
            .execute(&pool)
            .await?;
        fixture.member = member;
        for waiting in [false, true] {
            if waiting {
                fixture.waiting().await?;
            }
            let flow = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
            record_flow(&pool, &flow, member, Some(fixture.org), None)
                .await
                .map_err(|_| anyhow::anyhow!("record flow"))?;
            sqlx::query(
                "UPDATE github_flows SET expires_at=now()-interval '1 second' WHERE state_hash=$1",
            )
            .bind(hash(&flow))
            .execute(&pool)
            .await?;
            let response = callback(
                State(fixture.state.clone()),
                Ok(CurrentUser {
                    user_id: member,
                    session_id: Uuid::new_v4(),
                }),
                Query(Callback {
                    state: Some(flow),
                    code: Some("failed-code".into()),
                    installation_id: None,
                    setup_action: None,
                }),
            )
            .await;
            let event = fixture.event().await?;
            let detail = event["data"]["detail"].as_str().expect("failure detail");
            assert!(
                !detail.contains("Call update github/installations"),
                "{detail}"
            );
            if waiting {
                assert!(
                    detail.contains("original code and verification link were not retained")
                        && detail.contains("Do not start another authorization"),
                    "{detail}"
                );
            } else {
                assert_eq!(
                    detail,
                    "GitHub authorization state changed; the current step is in Source."
                );
            }
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .expect("redirect location");
            assert!(
                location.starts_with("/?githubConnectionError="),
                "{location}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_stalled_github_notification_does_not_block_or_retry_after_device_replacement()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_stalled_replacement", |pool| {
        stalled_notification_after_replacement(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_stalled_github_notification_never_retries_after_replacement_completes()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_stalled_completed", |pool| {
        stalled_notification_after_replacement(pool, true)
    })
    .await
}

async fn stalled_notification_after_replacement(
    pool: PgPool,
    complete: bool,
) -> anyhow::Result<()> {
    let mut fixture = NotificationFixture::with_stalled_receiver(pool, true).await?;
    fixture.waiting().await?;
    let state = fixture.state.clone();
    let (org, member) = (fixture.org, fixture.member);
    fixture.deliveries.push(tokio::spawn(async move {
        super::super::device::settle_for_test(
            &state,
            org,
            member,
            "fixture",
            Err(AppError::LoginExpired),
        )
        .await;
    }));
    let old = fixture.event().await?;
    assert!(
        old["data"]["detail"]
            .as_str()
            .unwrap()
            .contains("Call update github/installations"),
        "{old}"
    );
    let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
    let app = GitHubApp::fixture(&api);
    let code = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        super::super::device::start(&fixture.state, &app, member, org),
    )
    .await
    .map_err(|_| anyhow::anyhow!("replacement blocked behind a non-acknowledging receiver"))?
    .ok_or_else(|| anyhow::anyhow!("replacement device code unavailable"))?;
    assert_eq!(code["userCode"], "WDJB-MJHT");
    assert_eq!(
        super::super::device::authorization(&fixture.state.pool, org, member)
            .await?
            .map(|value| value.0),
        Some(super::super::device::Progress::Waiting),
    );
    if complete {
        let handle: String = sqlx::query_scalar(
            "SELECT handle FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(member)
        .fetch_one(&fixture.state.pool)
        .await?;
        assert!(
            super::super::device_store::end(
                &fixture.state.pool,
                org,
                member,
                &handle,
                super::super::device_store::Ended::Connected,
            )
            .await?,
            "replacement settled"
        );
        assert!(
            super::super::device::authorization(&fixture.state.pool, org, member)
                .await?
                .is_none(),
            "completed replacement is no longer waiting"
        );
        let remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(member)
        .fetch_one(&fixture.state.pool)
        .await?;
        assert_eq!(remaining, 0, "completion deletes the polling row");
        super::super::device::settle_for_test(
            &fixture.state,
            org,
            member,
            "fixture",
            Err(AppError::LoginExpired),
        )
        .await;
        assert!(
            fixture.events.try_recv().is_err(),
            "old attempt sent a new notification after replacement completed"
        );
    }
    fixture.release.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(4),
        fixture.deliveries.last_mut().unwrap(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("obsolete notification kept retrying"))??;
    assert!(
        fixture.events.try_recv().is_err(),
        "obsolete notification retried"
    );
    Ok(())
}

async fn personal_callback_failure(pool: PgPool, two_memberships: bool) -> anyhow::Result<()> {
    let mut fixture = NotificationFixture::new(pool.clone()).await?;
    fixture.waiting().await?;
    let mut elsewhere = if two_memberships {
        let mut elsewhere = NotificationFixture::new(pool.clone()).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(elsewhere.org)
            .bind(fixture.member)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE agent_connections SET actor_id=$1 WHERE actor_id=$2")
            .bind(fixture.member)
            .bind(elsewhere.member)
            .execute(&pool)
            .await?;
        elsewhere.member = fixture.member;
        super::super::device::set_progress_for_test(
            &pool,
            elsewhere.org,
            fixture.member,
            Some(super::super::device::Progress::Waiting),
        )
        .await?;
        for org in [fixture.org, elsewhere.org] {
            let open = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
            record_flow(&pool, &open, fixture.member, Some(org), None)
                .await
                .map_err(|_| anyhow::anyhow!("record open organization flow"))?;
        }
        Some(elsewhere)
    } else {
        None
    };
    fixture
        .state
        .authz
        .check(fixture.member, fixture.org, fixture.org, "manage_org")
        .await
        .map_err(|_| anyhow::anyhow!("fixture must be an organization admin"))?;
    let flow = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
    record_flow(&pool, &flow, fixture.member, None, None)
        .await
        .map_err(|_| anyhow::anyhow!("record personal flow"))?;
    sqlx::query("UPDATE github_flows SET expires_at=now()-interval '1 second' WHERE state_hash=$1")
        .bind(hash(&flow))
        .execute(&pool)
        .await?;
    let response = callback(
        State(fixture.state.clone()),
        Ok(CurrentUser {
            user_id: fixture.member,
            session_id: Uuid::new_v4(),
        }),
        Query(Callback {
            state: Some(flow),
            code: Some("failed-code".into()),
            installation_id: None,
            setup_action: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("redirect location");
    assert!(
        location.starts_with("/?githubConnectionError=")
            && !location.contains("githubScope=organization"),
        "{location}"
    );
    let event = fixture.event().await?;
    let detail = event["data"]["detail"].as_str().expect("failure detail");
    let expected = crate::source::readiness::github_pending_step(
        &json!({"provider": "github", "githubConnected": false}),
        false,
        "",
    );
    assert!(detail.ends_with(expected.advice.trim()), "{detail}");
    assert_eq!(expected.step["action"], "link_own_github_identity");
    assert!(detail.contains("update github/account"), "{detail}");
    assert!(
        !detail.contains("github/installations") && !detail.contains("KEEP-CODE"),
        "{detail}"
    );
    assert_no_authorization_material(&event);
    if let Some(elsewhere) = elsewhere.as_mut() {
        let event = elsewhere.event().await?;
        assert_eq!(
            event["data"]["detail"], detail,
            "personal failures notify all member connections"
        );
        assert_no_authorization_material(&event);
        assert_eq!(
            super::super::device::authorization(&pool, elsewhere.org, fixture.member)
                .await?
                .map(|value| value.0),
            Some(super::super::device::Progress::Waiting),
        );
    }
    assert_eq!(
        super::super::device::authorization(&pool, fixture.org, fixture.member)
            .await?
            .map(|value| value.0),
        Some(super::super::device::Progress::Waiting),
    );
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_personal_callback_failure_for_org_admin_never_prescribes_installation()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_personal_admin", |pool| {
        personal_callback_failure(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_personal_callback_failure_notifies_both_memberships_without_choosing_org()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_personal_memberships", |pool| {
        personal_callback_failure(pool, true)
    })
    .await
}

fn assert_no_authorization_material(event: &Value) {
    let raw = event.to_string();
    for forbidden in [
        "KEEP-CODE",
        "SECOND-CODE",
        "https://github.com/login/device",
        "https://github.example/second-verification",
        // Fields carrying a code, not the member step's instructions that name them.
        "\"userCode\":",
        "\"verificationUri\":",
        "github/installations",
    ] {
        assert!(
            !raw.contains(forbidden),
            "unscoped event leaked {forbidden}: {raw}"
        );
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_personal_account_lists_all_owned_waiting_authorizations() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_personal_waiting", |pool| async move {
        let fixture = NotificationFixture::new(pool.clone()).await?;
        let mut elsewhere = NotificationFixture::new(pool.clone()).await?;
        let foreign = NotificationFixture::new(pool).await?;
        fixture.waiting().await?;
        elsewhere.member = fixture.member;
        super::super::device::set_progress_for_test(
            &fixture.state.pool,
            elsewhere.org,
            fixture.member,
            Some(super::super::device::Progress::Waiting),
        )
        .await?;
        foreign.waiting().await?;
        let response = account(
            State(fixture.state.clone()),
            CurrentUser {
                user_id: fixture.member,
                session_id: Uuid::new_v4(),
            },
        )
        .await
        .map_err(|_| anyhow::anyhow!("account response"))?;
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
        let body: Value = serde_json::from_slice(&body)?;
        let waiting = body["githubWaitingAuthorizations"]
            .as_array()
            .expect("waiting authorizations");
        assert_eq!(waiting.len(), 2, "{body}");
        for org in [fixture.org, elsewhere.org] {
            let attempt = waiting
                .iter()
                .find(|attempt| attempt["organizationId"] == org.to_string())
                .expect("explicit stored organization");
            assert_eq!(
                attempt["githubNextStep"]["action"],
                "wait_for_device_approval"
            );
            assert!(attempt["githubNextStep"]["userCode"].is_null());
            assert!(attempt["githubNextStep"]["verificationUri"].is_null());
            assert!(attempt["githubNextStep"]["codeExpiresAt"].is_string());
            let advice = attempt["githubNextStepAdvice"].as_str().unwrap();
            assert!(
                advice.contains("original code and verification link were not retained")
                    && advice.contains("Do not start another authorization"),
                "{advice}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_device_expiry_is_anchored_before_delayed_authority_response() -> anyhow::Result<()>
{
    use axum::{Router, routing::post};

    studio_db::test_util::isolated("github_device_start_expiry", |pool| async move {
        let mut fixture = NotificationFixture::new(pool.clone()).await?;
        let (received, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let release = fixture.release.clone();
        let router = Router::new().route(
            "/login/device/code",
            post(move || {
                let received = received.clone();
                let release = release.clone();
                async move {
                    received.send(chrono::Utc::now()).unwrap();
                    release.notified().await;
                    Json(json!({
                        "device_code": "delayed-handle",
                        "user_code": "DELAY-CODE",
                        "verification_uri": "https://github.com/login/device",
                        "expires_in": 900,
                        "interval": 5,
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let app = GitHubApp::fixture(&format!("http://{}", listener.local_addr()?));
        fixture.server.abort();
        fixture.server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        // Occupy every connection: the deadline must not restart after SQL waits.
        let mut connections = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            connections.push(pool.acquire().await?);
        }
        let started_at = chrono::Utc::now();
        let start = super::super::device::start(&fixture.state, &app, fixture.member, fixture.org);
        tokio::pin!(start);
        let received_at = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                received = requests.recv() => received.expect("authority received device start"),
                _ = &mut start => panic!("device start returned before authority release"),
            }
        })
        .await?;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        fixture.release.notify_one();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut start)
                .await
                .is_err(),
            "device start must still be waiting for a database connection"
        );
        drop(connections);
        let code = tokio::time::timeout(std::time::Duration::from_secs(5), start)
            .await?
            .ok_or_else(|| anyhow::anyhow!("device code unavailable"))?;
        let returned: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(code["codeExpiresAt"].clone())?;
        let lifetime = chrono::Duration::seconds(900);
        assert!(
            returned.timestamp_micros() >= (started_at + lifetime).timestamp_micros(),
            "expiry predates the authorization request"
        );
        assert!(
            returned.timestamp_micros() <= (received_at + lifetime).timestamp_micros(),
            "authority response latency extended the authorization lifetime"
        );
        let stored: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT expires_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            stored.timestamp_micros(),
            returned.timestamp_micros(),
            "SQL and the returned code must have exactly the same request-anchored expiry"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and loopback GitHub"]
async fn postgres_successful_browser_link_supersedes_failed_device_recovery() -> anyhow::Result<()>
{
    browser_link_supersedes_terminal_device_recovery(
        "github::flows::tests::postgres_successful_browser_link_supersedes_failed_device_recovery",
        false,
    )
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and loopback GitHub"]
async fn postgres_successful_browser_link_supersedes_expired_device_recovery() -> anyhow::Result<()>
{
    browser_link_supersedes_terminal_device_recovery(
        "github::flows::tests::postgres_successful_browser_link_supersedes_expired_device_recovery",
        true,
    )
    .await
}

async fn browser_link_supersedes_terminal_device_recovery(
    test: &str,
    expired: bool,
) -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_TEST_BROWSER_LINK_TERMINAL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = tokio::process::Command::new(std::env::current_exe()?)
            .args(["--exact", test, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .status()
            .await?;
        anyhow::ensure!(
            status.success(),
            "browser-link regression child failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("github_browser_terminal", |pool| async move {
        use super::super::device::{Progress, set_progress_for_test};
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let (other, project) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Unlinked administrator')")
            .bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Admin'")
            .bind(Uuid::new_v4()).bind(org).bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Browser terminal','browser-terminal')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(member).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(other).execute(&pool).await?;
        let member_token = "m".repeat(43);
        let other_token = "o".repeat(43);
        for (actor, token) in [(member, &member_token), (other, &other_token)] {
            state.authz.check(actor, org, project, "read").await?;
            state.authz.check(actor, org, org, "manage_org").await?;
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Browser terminal',$5,now()+interval '1 hour')")
                .bind(Uuid::new_v4()).bind(actor).bind(org).bind(project).bind(hash(token))
                .execute(&pool).await?;
        }
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        super::super::app::GitHub::new(
            super::super::app::Source::Key(GitHubApp::fixture(&api)),
            "http://localhost",
        ).install()?;
        let starts_before = github.calls("POST", "login/device/code").len();
        let (progress, status) = if expired {
            (Progress::Expired, "expired")
        } else {
            (Progress::Failed("A previous authorization failed.".into()), "failed")
        };
        {
            for actor in [member, other] {
                set_progress_for_test(&pool, org, actor, Some(progress.clone())).await?;
            }
            let flow = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
            record_flow(&pool, &flow, member, Some(org), None).await?;
            assert_eq!(take_flow(&pool, &flow, member).await?, (Some(org), None));
            // The HTTP callback additionally needs a configured credential gateway;
            // use its real GitHub exchange and browser-link settlement here.
            let (_, linked) = system_github_authority::App::fixture(1, &api).link(
                &wire::LinkRequest {
                    member, code: "writer".into(),
                    redirect_uri: "http://localhost/api/v1/github/callback".into(),
                    installation: None,
                },
            ).await?;
            finish_link(&state, member, Some(org), &linked).await?;
            for path in ["source", "source/repositories"] {
                let missing = browser_terminal_tool(&state, &other_token, "read", json!({"path": path})).await?;
                assert_eq!(missing["githubMemberAuthorized"], false, "{missing}");
                assert_eq!(missing["githubDeviceCode"], status, "{missing}");
                assert!(missing.to_string().contains("github/installations"), "{missing}");
            }
            let selected = browser_terminal_tool(
                &state, &member_token, "update",
                json!({"path": "source/repositories", "body": "acme/two"}),
            ).await?;
            assert_eq!(selected["repositories"][0]["fullName"], "acme/two", "{selected}");
            for path in ["source", "source/repositories"] {
                let read = browser_terminal_tool(&state, &member_token, "read", json!({"path": path})).await?;
                assert_eq!(read["githubMemberAuthorized"], true, "{read}");
                for field in [
                    "nextStep", "githubNextStep", "githubNextStepAdvice",
                    "availableNote", "refreshStep", "connectStep",
                ] {
                    let guidance = crate::source::readiness::without_subscription_sign_in(&read[field].to_string());
                    for forbidden in [
                        "github/installations", "link_own_github_identity",
                        "userCode", "verificationUri", "redirectUrl",
                    ] {
                        assert!(!guidance.contains(forbidden),
                            "Successful browser link must supersede {status}: {path}.{field}: {guidance}");
                    }
                }
                // newRepositoryRefresh is the deliberate fallback for a repository created after
                // this link (18d9bce3b); everything else must not restart authorization.
                let mut rest = read.clone();
                rest.as_object_mut().map(|o| o.remove("newRepositoryRefresh"));
                let guidance = rest.to_string();
                assert!(
                    !guidance.contains("update github/installations")
                        && !guidance.contains("\"path\":\"github/installations\"")
                        && !guidance.contains("link_own_github_identity"),
                    "Successful browser link must not restart authorization anywhere: {guidance}"
                );
            }
            let retained = super::super::device::authorization(&pool, org, member).await?;
            assert_eq!(retained.map(|value| value.0), Some(progress),
                "Read-side recovery must not reconcile terminal device rows");
        }
        set_progress_for_test(&pool, org, member, Some(Progress::Waiting)).await?;
        for path in ["source", "source/repositories"] {
            let read = browser_terminal_tool(&state, &member_token, "read", json!({"path": path})).await?;
            assert_eq!(read["githubMemberAuthorized"], true, "{read}");
            assert_eq!(read["githubDeviceCode"], "waiting", "{read}");
            assert_eq!(read["githubNextStep"]["action"], "wait_for_device_approval", "{read}");
            assert!(!read.to_string().contains("\"path\":\"github/installations\""), "{read}");
            if path == "source/repositories" {
                assert_eq!(read["refreshStep"], read["githubNextStep"], "{read}");
            }
        }
        assert_eq!(github.calls("POST", "login/device/code").len(), starts_before);
        Ok(())
    }).await
}

async fn browser_terminal_tool(
    state: &AppState,
    token: &str,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    let result = browser_terminal_call(state, token, name, arguments).await?;
    assert_ne!(result["isError"], true, "{result}");
    Ok(result["structuredContent"].clone())
}

/// The MCP tool result, refused or not.
async fn browser_terminal_call(
    state: &AppState,
    token: &str,
    name: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let body = json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    });
    let origin = url::Url::parse(state.config.origin())?;
    let request = Request::post("/mcp")
        .header(
            "host",
            &origin[url::Position::BeforeHost..url::Position::AfterPort],
        )
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .body(Body::from(body.to_string()))?;
    let response = crate::system_mcp::router(state.clone())
        .with_state(state.clone())
        .oneshot(request)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "MCP {name} {arguments}: {}",
        String::from_utf8_lossy(&bytes)
    );
    let result: Value = serde_json::from_slice(&bytes)?;
    assert!(result.get("error").is_none(), "{result}");
    Ok(result["result"].clone())
}

/// One approved device code is enough to choose a repository it reaches, even when GitHub
/// does not answer for that account at the moment of the save.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_one_device_approval_is_enough_to_choose_a_repository() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_TEST_ONE_APPROVAL_CHILD";
    const TEST: &str =
        "github::flows::tests::postgres_one_device_approval_is_enough_to_choose_a_repository";
    if std::env::var_os(CHILD).is_none() {
        // The installed App is process-wide, so the test runs in its own process.
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        command
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD, "1");
        gateway.configure(&mut command);
        let status = command.status().await?;
        anyhow::ensure!(status.success(), "one-approval child failed: {status}");
        return Ok(());
    }
    studio_db::test_util::isolated("github_one_approval", |pool| async move {
        use axum::{Router, response::IntoResponse, routing::any};
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'One approval','one-approval')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(member).execute(&pool).await?;
        state.authz.check(member, org, org, "manage_org").await?;
        let token = "a".repeat(43);
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','One approval',$5,now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(member).bind(org).bind(project).bind(hash(&token))
            .execute(&pool).await?;
        // The App is already installed on GitHub on the acme account (installation 7), where
        // `writer`, who approves the fake's device code, pushes to acme/two. The member has no
        // link and the organization no connected installation yet. GitHub answers through a
        // relay that names installation 7's account `acme`, as GitHub names the owner of its
        // repositories, and that can stop answering for installation 7 alone.
        let (github, upstream) = system_github_authority::fake::GitHub::serve().await?;
        let outage = Arc::new(AtomicBool::new(false));
        let down = outage.clone();
        let client = reqwest::Client::new();
        let relay = Router::new().route("/{*path}", any(move |
            method: axum::http::Method,
            axum::extract::Path(path): axum::extract::Path<String>,
            axum::extract::RawQuery(query): axum::extract::RawQuery,
            headers: axum::http::HeaderMap,
            body: axum::body::Bytes,
        | {
            let (upstream, client, down) = (upstream.clone(), client.clone(), down.clone());
            async move {
                if down.load(Ordering::SeqCst) && path == "app/installations/7/access_tokens" {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                let url = match query {
                    Some(query) => format!("{upstream}/{path}?{query}"),
                    None => format!("{upstream}/{path}"),
                };
                let mut request = client.request(method, url).body(body);
                for name in ["authorization", "content-type", "accept"] {
                    if let Some(value) = headers.get(name) { request = request.header(name, value); }
                }
                match request.send().await {
                    Ok(response) => {
                        let status = response.status();
                        match response.bytes().await {
                            Ok(bytes) if path == "app/installations/7" => {
                                let named = String::from_utf8_lossy(&bytes).replace("owner-7", "acme");
                                (status, [("content-type", "application/json")], named).into_response()
                            }
                            Ok(bytes) => (status, bytes).into_response(),
                            Err(_) => StatusCode::BAD_GATEWAY.into_response(),
                        }
                    }
                    Err(_) => StatusCode::BAD_GATEWAY.into_response(),
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let api = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, relay).await });
        super::super::app::GitHub::new(
            super::super::app::Source::Key(GitHubApp::fixture(&api)),
            "http://localhost",
        ).install()?;

        let started = browser_terminal_tool(&state, &token, "update", json!({"path": "github/installations"})).await?;
        assert!(started["userCode"].is_string(), "{started}");
        // The person approves at once; the poller redeems the code on its next tick.
        sqlx::query("UPDATE github_device_codes SET poll_seconds=1,next_poll_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
            .bind(org).bind(member).execute(&pool).await?;
        let _poller = PollingRun(tokio::spawn(super::super::device::run_for_test(state.clone())));
        let read = browser_terminal_tool(&state, &token, "read", json!({"path": "source?wait=github"})).await?;
        assert_eq!(read["githubConnected"], true, "{read}");
        assert_eq!(read["githubMemberAuthorized"], true, "{read}");
        let listed = browser_terminal_tool(&state, &token, "read", json!({"path": "source/repositories"})).await?;
        assert!(
            listed["available"].as_array().unwrap().iter()
                .any(|repository| repository["fullName"] == "acme/two" && repository["selected"] == false),
            "{listed}"
        );
        assert!(listed["refreshStep"].is_null(), "{listed}");

        // Seconds later GitHub does not answer for installation 7 while the save lists it.
        outage.store(true, Ordering::SeqCst);
        let refused = browser_terminal_call(
            &state, &token, "update", json!({"path": "source/repositories", "body": "acme/two@main"}),
        ).await?;
        assert_eq!(refused["isError"], true, "{refused}");
        let error = &refused["structuredContent"]["error"];
        assert!(
            !error.to_string().contains("github/installations"),
            "An unanswered account is not a stale authorization: {error}"
        );
        assert!(error["refreshStep"].is_null(), "{error}");
        assert_eq!(error["retryable"], true, "{error}");

        // Calling again once GitHub answers saves it, with the one approval.
        outage.store(false, Ordering::SeqCst);
        let saved = browser_terminal_tool(
            &state, &token, "update", json!({"path": "source/repositories", "body": "acme/two@main"}),
        ).await?;
        assert!(
            saved["available"].as_array().unwrap().iter()
                .any(|repository| repository["fullName"] == "acme/two" && repository["selected"] == true),
            "{saved}"
        );
        assert_eq!(github.calls("POST", "login/device/code").len(), 1, "One approval only");
        Ok(())
    }).await
}

/// An agent connection for `person` on `project`, whose `setup.updated` events reach
/// `{hooks}/{name}`. Answers its bearer token.
async fn connect_agent(
    pool: &PgPool,
    (org, project, person): (Uuid, Uuid, Uuid),
    hooks: &str,
    name: &str,
) -> anyhow::Result<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let (grant, token) = (Uuid::new_v4(), format!("{name:x<43}"));
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '1 hour')")
        .bind(grant).bind(person).bind(org).bind(project).bind(name).bind(hash(&token))
        .execute(pool).await?;
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-studio-test-secret-for-column-sealing",
            );
        }
    }
    sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at) VALUES($1,$2,'setup.updated','{}',$3,$4,'studio',NULL)")
        .bind(format!("sub_{}", Uuid::new_v4().simple())).bind(grant)
        .bind(format!("{hooks}/{name}")).bind(format!("whsec_{}", STANDARD.encode([5u8; 32])))
        .execute(pool).await?;
    studio_core::column_seal::backfill(pool, None).await?;
    Ok(token)
}

/// The person approves at once: the poller redeems `person`'s code on its next tick.
async fn approve_now(pool: &PgPool, org: Uuid, person: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE github_device_codes SET poll_seconds=1,next_poll_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
        .bind(org).bind(person).execute(pool).await?;
    Ok(())
}

/// What the relay in front of the fake GitHub answers differently from it.
#[derive(Default)]
struct GitHubSwitches {
    /// GitHub answers as it does for an App whose device flow is off.
    device_off: std::sync::atomic::AtomicBool,
    /// GitHub refuses (403) to say whose a fresh user token is.
    user_refused: std::sync::atomic::AtomicBool,
}

/// The fake GitHub at `upstream` behind a relay that `switches` steer. Answers its address.
async fn serve_device_switch(
    upstream: String,
    switches: std::sync::Arc<GitHubSwitches>,
) -> anyhow::Result<String> {
    use axum::{
        Router,
        extract::{Path, RawQuery},
        response::IntoResponse,
        routing::any,
    };
    use std::sync::atomic::Ordering;
    let client = reqwest::Client::new();
    let handler = move |method: axum::http::Method,
                        Path(path): Path<String>,
                        RawQuery(query): RawQuery,
                        headers: axum::http::HeaderMap,
                        body: axum::body::Bytes| {
        let (upstream, client, switches) = (upstream.clone(), client.clone(), switches.clone());
        async move {
            if switches.device_off.load(Ordering::SeqCst) && path == "login/device/code" {
                return Json(json!({"error": "device_flow_disabled"})).into_response();
            }
            if switches.user_refused.load(Ordering::SeqCst) && path == "user" {
                return StatusCode::FORBIDDEN.into_response();
            }
            let url = match query {
                Some(query) => format!("{upstream}/{path}?{query}"),
                None => format!("{upstream}/{path}"),
            };
            forward(client.request(method, url).body(body), &headers).await
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = format!("http://{}", listener.local_addr()?);
    let relay = Router::new().route("/{*path}", any(handler));
    tokio::spawn(async move { axum::serve(listener, relay).await });
    Ok(api)
}

/// Sends `request` with the caller's GitHub headers and answers GitHub's reply as it came.
async fn forward(
    mut request: reqwest::RequestBuilder,
    headers: &axum::http::HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    for name in ["authorization", "content-type", "accept"] {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    let Ok(response) = request.send().await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let status = response.status();
    match response.bytes().await {
        Ok(bytes) => (status, bytes).into_response(),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

/// Sandbox access for one tenant, as hosted instances use it: it holds the App's key and the
/// device codes against the fake GitHub at `api`, redeems an approved code with the real
/// holder and stores the member's credential through the gateway, as `record_link` does.
async fn serve_device_holder(api: &str, organization: Uuid) -> anyhow::Result<String> {
    use axum::{
        Router,
        response::IntoResponse,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};
    use system_github_authority::{App, DeviceFlows, DeviceLink};
    let key = Arc::new(App::fixture(1, api));
    let identity = key.identity();
    let devices = Arc::new(DeviceFlows::default());
    let credentials = Arc::new(super::super::tokens::access()?);
    // The members it saw linked, as its store records them.
    let members = Arc::new(Mutex::new(Vec::new()));
    let links = {
        let members = members.clone();
        move || async move {
            let members = members.lock().expect("members").clone();
            Json(wire::Links {
                members,
                installations: Vec::new(),
            })
        }
    };
    let start = {
        let (key, devices) = (key.clone(), devices.clone());
        move |Json(request): Json<wire::DeviceRequest>| async move {
            let code = key.device_start().await.expect("device start");
            Json(wire::DeviceStarted {
                handle: devices.hold("tenant", request.member, key.identity().app_id, &code),
                user_code: code.user_code,
                verification_uri: code.verification_uri,
                expires_in: code.expires_in,
                interval: code.interval,
            })
        }
    };
    let redeem = move |Json(request): Json<wire::DeviceLinkRequest>| async move {
        let reply = devices
            .link(&key, &request.handle, "tenant", request.member)
            .await;
        // Answered as `sandbox-access/src/github.rs` `device_link` answers each outcome.
        let (token, linked) = match reply {
            Ok(DeviceLink::Linked(token, linked)) => (token, linked),
            Ok(_) => {
                let pending =
                    json!({"error": {"code": "github_device_pending", "deviceState": "pending"}});
                return (StatusCode::CONFLICT, Json(pending)).into_response();
            }
            Err(error) => {
                devices.forget(&request.handle);
                let refusal = wire::Refusal::of(&error);
                let mut body =
                    json!({"error": {"code": refusal.code(), "message": refusal.code()}});
                if refusal == wire::Refusal::CodeRefused {
                    body["error"]["deviceState"] = json!("refused");
                }
                return (refusal.status(), Json(body)).into_response();
            }
        };
        devices.forget(&request.handle);
        members.lock().expect("members").push(request.member);
        credentials
            .save(
                &system_github_authority::user_provider(request.member),
                system_github_authority::USER_PROVIDER_TYPE,
                system_github_authority::USER_CREDENTIAL,
                &token.access_token,
                request.member,
                organization,
            )
            .await
            .expect("the member's credential is stored through the gateway");
        Json(linked).into_response()
    };
    let router = Router::new()
        .route(wire::route::APP, get(move || async move { Json(identity) }))
        .route(wire::route::LINKS, get(links))
        .route(wire::route::DEVICE, post(start))
        .route(wire::route::DEVICE_LINK, post(redeem));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(endpoint)
}

/// A member who is not an admin of this instance links their own GitHub account from their
/// agent with the browser link: the account is linked and named, and no installation is
/// connected. An admin's own link, which may use a device code, connects none either, a link
/// over another account names the one it replaced, and with the App's device flow off the
/// admin gets the browser link alone.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_member_links_their_own_github_from_chat() -> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_a_member_links_their_own_github_from_chat";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link", |pool| async move {
        use std::sync::atomic::Ordering;
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let (state, org, member) = (fixture.state.clone(), fixture.org, fixture.member);
        let member_token = fixture.member_token.clone();

        // The member's step is a tool they can call, and its browser link.
        let source =
            browser_terminal_tool(&state, &member_token, "read", json!({"path": "source"})).await?;
        assert_eq!(
            source["githubNextStep"],
            json!({
                "actor": "member", "action": "link_own_github_identity",
                "tool": "update", "path": "github/account", "toolAvailable": true,
                "browserAction": "redirectUrl",
                "page": "#settings/personal-source", "readAfter": "source",
            }),
            "{source}"
        );
        assert_eq!(source["githubLogin"], Value::Null, "{source}");

        // Started and finished in the member's own browser: linked and named, nothing else connected.
        let started = browser_terminal_tool(
            &state,
            &member_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        assert!(
            started["redirectUrl"].is_string() && started.get("installUrl").is_none(),
            "{started}"
        );
        fixture.browser_link(member, &started, "writer").await?;
        let linked =
            browser_terminal_tool(&state, &member_token, "read", json!({"path": "source"})).await?;
        assert_eq!(linked["githubMemberAuthorized"], true, "{linked}");
        assert_eq!(linked["githubLogin"], "writer", "{linked}");
        // Linked, while no admin has connected the App: an admin acts, and no call is offered.
        assert_eq!(
            linked["githubNextStep"],
            json!({
                "actor": "organization_admin", "action": "connect_github_app",
                "toolAvailable": false, "readAfter": "source",
            }),
            "{linked}"
        );
        assert!(
            !linked["nextStep"]
                .to_string()
                .contains("update github/account"),
            "{linked}"
        );
        let event = fixture.event("member").await?;
        assert_eq!(event["step"], "github", "{event}");
        assert_eq!(event["ok"], true, "{event}");
        assert_eq!(
            event["summary"], "GitHub account writer is linked.",
            "{event}"
        );
        assert_eq!(
            fixture.installations().await?,
            0,
            "A personal link connects no installation"
        );

        // A link over another account names the account it replaced.
        sqlx::query(
            "UPDATE member_github_accounts SET github_user_id=$2,login='reader' WHERE user_id=$1",
        )
        .bind(member)
        .bind(system_github_authority::fake::user_id("reader") as i64)
        .execute(&pool)
        .await?;
        let again = browser_terminal_tool(
            &state,
            &member_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        fixture.browser_link(member, &again, "writer").await?;
        let event = fixture.event("member").await?;
        assert_eq!(
            event["summary"], "GitHub account writer is linked, in place of reader.",
            "{event}"
        );

        // An admin's own link is only a link too, and may use a device code. A Studio that
        // predates personal links claims only the handles its holder issued and redeems the
        // stored handle as it is: neither reaches this code, so it links nothing.
        let (admin, admin_token) = (fixture.admin, fixture.admin_token.clone());
        let started = browser_terminal_tool(
            &state,
            &admin_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        assert_eq!(started["userCode"], "WDJB-MJHT", "{started}");
        assert_eq!(
            started["verificationUri"], "https://github.com/login/device",
            "{started}"
        );
        assert!(
            started["redirectUrl"].is_string() && started.get("installUrl").is_none(),
            "{started}"
        );
        let stored: String = sqlx::query_scalar(
            "SELECT handle FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(admin)
        .fetch_one(&pool)
        .await?;
        let app = GitHubApp::current().await?;
        let held = app
            .authority
            .device_handles()
            .expect("a key-mode App holds its codes");
        assert!(!held.contains(&stored), "{stored} {held:?}");
        assert!(
            held.iter().any(|handle| stored == format!("link:{handle}")),
            "{stored} {held:?}"
        );
        assert!(matches!(
            app.authority.device_link(&stored, admin, org).await?,
            super::super::authority::DeviceAnswer::NotHeldByThisProcess
        ));
        let own = fixture.approve_and_wait(admin, &admin_token).await?;
        assert_eq!(own["githubLogin"], "writer", "{own}");
        assert!(own.get("githubPreviousLogin").is_none(), "{own}");
        assert_eq!(
            fixture.event("admin").await?["summary"],
            "GitHub account writer is linked."
        );
        // The member linked `writer` first, so their agent hears who else linked it.
        let told = fixture.event("member").await?;
        assert!(
            told["detail"].as_str().unwrap().starts_with(
                "GitHub account writer, which this member linked, is now also linked by "
            ),
            "{told}"
        );
        assert_eq!(
            fixture.installations().await?,
            0,
            "An admin's personal link connects no installation"
        );

        // With the App's device flow off, the admin gets the browser link alone.
        fixture.switches.device_off.store(true, Ordering::SeqCst);
        let browser = browser_terminal_tool(
            &state,
            &admin_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        assert!(
            browser["redirectUrl"].is_string() && browser.get("userCode").is_none(),
            "{browser}"
        );
        assert_eq!(browser["expiresInMinutes"], 10, "{browser}");
        Ok(())
    })
    .await
}

/// A member who is not an admin of this instance gets only the browser link from
/// `update github/account`: no `userCode`, and no device code is stored for them.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_member_who_is_not_an_admin_gets_only_the_browser_link() -> anyhow::Result<()> {
    const TEST: &str =
        "github::flows::tests::postgres_a_member_who_is_not_an_admin_gets_only_the_browser_link";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_browser_only", |pool| async move {
        let fixture = MemberLink::new(pool.clone()).await?;
        let (state, org, member) = (fixture.state.clone(), fixture.org, fixture.member);
        let started = browser_terminal_tool(
            &state,
            &fixture.member_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        assert!(started["redirectUrl"].is_string(), "{started}");
        assert!(started.get("userCode").is_none(), "{started}");
        let codes: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(member)
        .fetch_one(&pool)
        .await?;
        assert_eq!(codes, 0, "no device code is stored for the member");
        Ok(())
    })
    .await
}

/// A login renamed on GitHub is the same account: an admin's device link again names no
/// replaced account, in the event or in `read source?wait=github`.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_renamed_login_is_not_another_account() -> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_a_renamed_login_is_not_another_account";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_rename", |pool| async move {
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let (state, admin, token) = (fixture.state.clone(), fixture.admin, fixture.admin_token.clone());
        // Linked before as `writer`'s account under the login it had then.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer-before-rename')")
            .bind(admin).bind(system_github_authority::fake::user_id("writer") as i64)
            .execute(&pool).await?;
        browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        let linked = fixture.approve_and_wait(admin, &token).await?;
        assert_eq!(linked["githubLogin"], "writer", "{linked}");
        assert!(linked.get("githubPreviousLogin").is_none(), "{linked}");
        let event = fixture.event("admin").await?;
        assert_eq!(event["summary"], "GitHub account writer is linked.", "{event}");
        Ok(())
    }).await
}

/// A member's own link from Supabuild Settings tells their agent which account it linked.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_settings_link_names_the_account_to_the_agent() -> anyhow::Result<()> {
    const TEST: &str =
        "github::flows::tests::postgres_a_settings_link_names_the_account_to_the_agent";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_settings_link", |pool| async move {
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let member = fixture.member;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')")
            .bind(member).bind(system_github_authority::fake::user_id("writer") as i64)
            .execute(&pool).await?;
        let user = || CurrentUser { user_id: member, session_id: Uuid::new_v4() };
        let started = link(State(fixture.state.clone()), user()).await?;
        let bytes = axum::body::to_bytes(started.into_body(), 64 * 1024).await?;
        let redirect: Value = serde_json::from_slice(&bytes)?;
        let redirect = url::Url::parse(redirect["redirectUrl"].as_str().unwrap())?;
        let flow = redirect.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned();
        // GitHub returns the person to Studio with a code for the account they approved with.
        let response = callback(
            State(fixture.state.clone()),
            Ok(user()),
            Query(Callback { state: Some(flow), code: Some("reader".into()), installation_id: None, setup_action: None }),
        ).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "the browser returns to Settings");
        let event = fixture.event("member").await?;
        assert_eq!(event["ok"], true, "{event}");
        assert_eq!(event["summary"], "GitHub account reader is linked, in place of writer.", "{event}");
        assert_eq!(fixture.installations().await?, 0);
        Ok(())
    }).await
}

/// An admin's personal device link that fails or expires says so in words about their own
/// link, and nothing about installations or an admin connect; their guidance still offers the
/// install, which a personal code does not stand for.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_failed_or_expired_personal_link_speaks_of_the_members_own_link()
-> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_a_failed_or_expired_personal_link_speaks_of_the_members_own_link";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_failure", |pool| async move {
        use std::sync::atomic::Ordering;
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let (state, org, admin) = (fixture.state.clone(), fixture.org, fixture.admin);
        let token = fixture.admin_token.clone();
        let personal = |what: &str, text: &str| {
            let lower = text.to_lowercase();
            assert!(!lower.contains("installation") && !lower.contains("admin"), "{what}: {text}");
        };

        // GitHub approves, then will not say whose the token is: the link fails.
        fixture.switches.user_refused.store(true, Ordering::SeqCst);
        browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        approve_now(&pool, org, admin).await?;
        let event = fixture.event("admin").await?;
        assert_eq!(event["ok"], false, "{event}");
        assert!(event["summary"].as_str().unwrap().starts_with("The GitHub account was not linked: "), "{event}");
        personal("event", &event.to_string());
        let failed = browser_terminal_tool(&state, &token, "read", json!({"path": "source"})).await?;
        assert_eq!(failed["githubDeviceCode"], "none", "{failed}");
        assert_eq!(failed["githubNextStep"]["path"], "github/installations", "{failed}");
        fixture.switches.user_refused.store(false, Ordering::SeqCst);

        // A code nobody approves in time: the attempt expires.
        browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '1 second',next_poll_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
            .bind(org).bind(admin).execute(&pool).await?;
        let event = fixture.event("admin").await?;
        let expired = browser_terminal_tool(&state, &token, "read", json!({"path": "source"})).await?;
        assert_eq!(event["ok"], false, "{event}");
        assert!(event["summary"].as_str().unwrap().starts_with("The GitHub account was not linked: "), "{event}");
        assert_eq!(expired["githubDeviceCode"], "none", "{expired}");
        assert_eq!(expired["githubNextStep"]["path"], "github/installations", "{expired}");
        personal("event", &event.to_string());
        Ok(())
    }).await
}

/// Whoever approves a link becomes its member's account. When a member links an account
/// another member already linked, that other member's agent is told who linked it; nobody
/// else hears, and linking the same account again tells nobody else again.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_the_owner_of_a_linked_account_is_told_who_else_linked_it() -> anyhow::Result<()> {
    const TEST: &str =
        "github::flows::tests::postgres_the_owner_of_a_linked_account_is_told_who_else_linked_it";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_owner", |pool| async move {
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let (state, member, admin) = (fixture.state.clone(), fixture.member, fixture.admin);
        let token = fixture.member_token.clone();
        // The admin (B) linked `writer`; Kim linked `reader`, with an agent of her own.
        let (kim, kim_token) = fixture.add_member("kim").await?;
        for (person, login) in [(admin, "writer"), (kim, "reader")] {
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,$3)")
                .bind(person).bind(system_github_authority::fake::user_id(login) as i64).bind(login)
                .execute(&pool).await?;
        }

        // Jay (A) gets B's account approved for his browser link.
        let started = browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        fixture.browser_link(member, &started, "writer").await?;
        let own = fixture.event("member").await?;
        assert_eq!(own["summary"], "GitHub account writer is linked.", "{own}");
        let owner = fixture.event("admin").await?;
        assert_eq!(owner["step"], "github", "{owner}");
        assert_eq!(owner["ok"], true, "{owner}");
        assert_eq!(owner["detail"], "GitHub account writer, which this member linked, is now also linked by Jay.", "{owner}");
        assert_eq!(owner["summary"], "Your GitHub account writer is now also linked by Jay. If you did not approve this, contact an admin of this instance.", "{owner}");
        fixture.quiet().await;

        // Jay links `writer` again: it is already his, so B is not told a second time.
        let again = browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        fixture.browser_link(member, &again, "writer").await?;
        assert_eq!(fixture.event("member").await?["summary"], "GitHub account writer is linked.");
        fixture.quiet().await;

        // Kim links her own `reader` again from Settings: nobody else holds it, nobody else hears.
        let user = || CurrentUser { user_id: kim, session_id: Uuid::new_v4() };
        let started = link(State(state.clone()), user()).await?;
        let bytes = axum::body::to_bytes(started.into_body(), 64 * 1024).await?;
        let redirect: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(redirect.as_object().map(|fields| fields.len()), Some(1), "{redirect}");
        let redirect = url::Url::parse(redirect["redirectUrl"].as_str().unwrap())?;
        let flow = redirect.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned();
        callback(State(state.clone()), Ok(user()), Query(Callback { state: Some(flow), code: Some("reader".into()), installation_id: None, setup_action: None })).await;
        assert_eq!(fixture.event("kim").await?["summary"], "GitHub account reader is linked.");
        fixture.quiet().await;
        let kim_source = browser_terminal_tool(&state, &kim_token, "read", json!({"path": "source"})).await?;
        assert_eq!(kim_source["githubLogin"], "reader", "{kim_source}");
        Ok(())
    }).await
}

/// The owner is told wherever the two share an instance, whichever organization the code
/// was started in: Jay starts his code in a second organization the admin is not in.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_the_owner_is_told_when_the_code_starts_in_another_organization()
-> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_the_owner_is_told_when_the_code_starts_in_another_organization";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_other_org", |pool| async move {
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let (state, member, admin) = (fixture.state.clone(), fixture.member, fixture.admin);
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')")
            .bind(admin).bind(system_github_authority::fake::user_id("writer") as i64)
            .execute(&pool).await?;
        // Jay's own second organization, with a project and an agent there.
        let mut tx = pool.begin().await?;
        let other = state.authz.personal_org_in_tx(&mut tx, member).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Elsewhere','elsewhere')")
            .bind(project).bind(other).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(other).bind(member).execute(&mut *tx).await?;
        tx.commit().await?;
        let token = connect_agent(&pool, (other, project, member), &fixture.hooks, "member-elsewhere").await?;

        browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        fixture.approve_in(other, member, &token).await?;
        let owner = fixture.event("admin").await?;
        assert_eq!(owner["detail"], "GitHub account writer, which this member linked, is now also linked by Jay.", "{owner}");
        for agent in ["member", "member-elsewhere"] {
            assert_eq!(fixture.event(agent).await?["detail"], "GitHub account writer is linked.");
        }
        fixture.quiet().await;
        Ok(())
    }).await
}

/// An admin's install links their account too, so its owner is told the same way; the
/// install itself still connects as before.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_an_install_tells_the_owner_of_the_account_it_links() -> anyhow::Result<()> {
    const TEST: &str =
        "github::flows::tests::postgres_an_install_tells_the_owner_of_the_account_it_links";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_install_owner", |pool| async move {
        let mut fixture = MemberLink::new(pool.clone()).await?;
        let (state, member, admin) = (fixture.state.clone(), fixture.member, fixture.admin);
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')")
            .bind(member).bind(system_github_authority::fake::user_id("writer") as i64)
            .execute(&pool).await?;
        let admin_name: String = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
            .bind(admin).fetch_one(&pool).await?;
        let token = fixture.admin_token.clone();
        let started = browser_terminal_tool(&state, &token, "update", json!({"path": "github/installations"})).await?;
        assert_eq!(started["userCode"], "WDJB-MJHT", "{started}");
        fixture.approve_and_wait(admin, &token).await?;
        assert_eq!(fixture.event("admin").await?["summary"], "GitHub is connected.");
        let owner = fixture.event("member").await?;
        assert_eq!(owner["detail"], format!("GitHub account writer, which this member linked, is now also linked by {admin_name}."), "{owner}");
        assert!(fixture.installations().await? > 0, "the install connects as before");
        fixture.quiet().await;
        Ok(())
    }).await
}

/// Chat, docs and the installations page agree: while only an admin's personal code waits,
/// the admin's guidance offers the install, and starting it replaces that personal code.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_an_admin_with_a_waiting_personal_code_is_offered_the_install()
-> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_an_admin_with_a_waiting_personal_code_is_offered_the_install";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_admin_guidance", |pool| async move {
        let fixture = MemberLink::new(pool.clone()).await?;
        let (state, org, admin) = (fixture.state.clone(), fixture.org, fixture.admin);
        let token = fixture.admin_token.clone();
        browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        let source =
            browser_terminal_tool(&state, &token, "read", json!({"path": "source"})).await?;
        assert_eq!(
            source["githubNextStep"]["path"], "github/installations",
            "{source}"
        );
        assert_eq!(source["githubDeviceCode"], "none", "{source}");
        assert_eq!(waiting_installs(&state, org, admin).await?, 0);
        // A repository whose installation GitHub no longer has: its row on the installations
        // page offers the install too, not a wait for the personal code.
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,404,'gone','Organization',$2)")
            .bind(org).bind(admin).execute(&pool).await?;
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,404,4040,'gone/repo','main',$3)")
            .bind(fixture.project).bind(org).bind(admin).execute(&pool).await?;
        let user = CurrentUser {
            user_id: admin,
            session_id: Uuid::new_v4(),
        };
        let app = GitHubApp::current().await?;
        let overview = super::super::repositories::overview_with(&state, &user, org, Some(&app), None)
            .await?
            .0;
        let row = &overview["projectRepositories"][0];
        assert_eq!(row["waiting"], "installation_gone", "{overview}");
        assert_eq!(row["nextStep"]["path"], "github/installations", "{overview}");
        let started = browser_terminal_tool(
            &state,
            &token,
            "update",
            json!({"path": "github/installations"}),
        )
        .await?;
        assert_eq!(started["userCode"], "WDJB-MJHT", "{started}");
        let handle: String = sqlx::query_scalar(
            "SELECT handle FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(admin)
        .fetch_one(&pool)
        .await?;
        assert!(
            !handle.starts_with("link:"),
            "the install replaced the personal code: {handle}"
        );
        assert_eq!(waiting_installs(&state, org, admin).await?, 1);
        Ok(())
    })
    .await
}

/// How many install codes the instance's installations page shows `person` waiting.
async fn waiting_installs(state: &AppState, org: Uuid, person: Uuid) -> anyhow::Result<usize> {
    let app = GitHubApp::current().await?;
    let user = CurrentUser {
        user_id: person,
        session_id: Uuid::new_v4(),
    };
    let overview = super::super::repositories::overview_with(state, &user, org, Some(&app), None)
        .await?
        .0;
    let waiting = overview["githubWaitingAuthorizations"].as_array();
    Ok(waiting.map_or(0, Vec::len))
}

/// A personal link starts nothing while the member's install code waits, and the instance's
/// installations page counts only install codes as waiting.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_personal_link_never_replaces_or_stands_for_an_install_code()
-> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_a_personal_link_never_replaces_or_stands_for_an_install_code";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_install", |pool| async move {
        let fixture = MemberLink::new(pool.clone()).await?;
        let (state, org, admin) = (fixture.state.clone(), fixture.org, fixture.admin);

        // The admin's install code waits: a personal link is refused and the code kept.
        super::super::device::set_progress_for_test(
            &pool,
            org,
            admin,
            Some(super::super::device::Progress::Waiting),
        )
        .await?;
        let refused = browser_terminal_call(
            &state,
            &fixture.admin_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        assert_eq!(refused["isError"], true, "{refused}");
        let message = refused["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap();
        assert!(
            message.starts_with("GitHub device approval is still pending"),
            "{refused}"
        );
        assert!(
            message.contains("Do not start another authorization while it is waiting."),
            "{refused}"
        );
        let handle: String = sqlx::query_scalar(
            "SELECT handle FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(org)
        .bind(admin)
        .fetch_one(&pool)
        .await?;
        assert_eq!(handle, "fixture", "the install code is kept");
        assert_eq!(waiting_installs(&state, org, admin).await?, 1);

        // With a personal code waiting instead, the installations page shows no install waiting.
        sqlx::query("DELETE FROM github_device_codes")
            .execute(&pool)
            .await?;
        browser_terminal_tool(
            &state,
            &fixture.admin_token,
            "update",
            json!({"path": "github/account"}),
        )
        .await?;
        assert_eq!(
            waiting_installs(&state, org, admin).await?,
            0,
            "a personal code hides no install control"
        );
        let account = account(
            State(state.clone()),
            CurrentUser {
                user_id: admin,
                session_id: Uuid::new_v4(),
            },
        )
        .await?;
        let bytes = axum::body::to_bytes(account.into_body(), 64 * 1024).await?;
        let account: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            account["githubWaitingAuthorizations"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "{account}"
        );
        Ok(())
    })
    .await
}

/// Hosted instances hold the App's key and the device codes in sandbox access: an admin's
/// own device link works there too, connects no installation, and names the account linked.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_an_admin_links_their_own_github_where_sandbox_access_holds_the_app()
-> anyhow::Result<()> {
    const TEST: &str = "github::flows::tests::postgres_an_admin_links_their_own_github_where_sandbox_access_holds_the_app";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_access", |pool| async move {
        let mut fixture = MemberLink::held_by(pool.clone(), HeldBy::SandboxAccess).await?;
        let (state, admin) = (fixture.state.clone(), fixture.admin);
        let token = fixture.admin_token.clone();
        assert!(
            GitHubApp::current()
                .await?
                .authority
                .device_handles()
                .is_none(),
            "sandbox access holds the codes"
        );
        let started =
            browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"}))
                .await?;
        assert_eq!(started["userCode"], "WDJB-MJHT", "{started}");
        let linked = fixture.approve_and_wait(admin, &token).await?;
        assert_eq!(linked["githubLogin"], "writer", "{linked}");
        let event = fixture.event("admin").await?;
        assert_eq!(
            event["summary"], "GitHub account writer is linked.",
            "{event}"
        );
        assert_eq!(
            fixture.installations().await?,
            0,
            "A personal link connects no installation"
        );
        Ok(())
    })
    .await
}

/// Where sandbox access holds the App, an admin's personal link that GitHub refuses tells
/// their agent with the personal wording, as in key mode: from the holder's answer on,
/// Studio's code is the same for both modes.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_a_failed_personal_link_where_sandbox_access_holds_the_app() -> anyhow::Result<()>
{
    const TEST: &str =
        "github::flows::tests::postgres_a_failed_personal_link_where_sandbox_access_holds_the_app";
    if !in_member_link_child(TEST).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("github_member_link_access_failure", |pool| async move {
        use std::sync::atomic::Ordering;
        let mut fixture = MemberLink::held_by(pool.clone(), HeldBy::SandboxAccess).await?;
        let (state, org, admin) = (fixture.state.clone(), fixture.org, fixture.admin);
        let token = fixture.admin_token.clone();
        // GitHub approves, then will not say whose the token is: sandbox access refuses.
        fixture.switches.user_refused.store(true, Ordering::SeqCst);
        browser_terminal_tool(&state, &token, "update", json!({"path": "github/account"})).await?;
        approve_now(&pool, org, admin).await?;
        let event = fixture.event("admin").await?;
        assert_eq!(event["ok"], false, "{event}");
        assert!(
            event["summary"]
                .as_str()
                .unwrap()
                .starts_with("The GitHub account was not linked: "),
            "{event}"
        );
        let lower = event.to_string().to_lowercase();
        assert!(
            !lower.contains("installation") && !lower.contains("admin"),
            "{event}"
        );
        // A personal code does not stand for the install the admin is offered.
        let failed =
            browser_terminal_tool(&state, &token, "read", json!({"path": "source"})).await?;
        assert_eq!(failed["githubDeviceCode"], "none", "{failed}");
        assert_eq!(
            failed["githubNextStep"]["path"], "github/installations",
            "{failed}"
        );
        assert_eq!(fixture.installations().await?, 0);
        Ok(())
    })
    .await
}

/// Runs `test` alone in a child process beside a credential gateway: the installed App is
/// process-wide. Answers true in the child, where the test body runs.
async fn in_member_link_child(test: &str) -> anyhow::Result<bool> {
    const CHILD: &str = "STUDIO_TEST_MEMBER_LINK_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return Ok(true);
    }
    let gateway = super::super::tokens::tests::Gateway::serve().await?;
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(CHILD, "1");
    gateway.configure(&mut command);
    let status = command.status().await?;
    anyhow::ensure!(status.success(), "{test} child failed: {status}");
    Ok(false)
}

/// Where the GitHub App's key is held in a [`MemberLink`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeldBy {
    /// Key mode: this Studio holds the key and the device codes (self-hosted).
    Studio,
    /// Access mode: sandbox access holds them, as for hosted instances.
    SandboxAccess,
}

/// A member who is not an admin of this instance and an admin, each with an agent that hears
/// `setup.updated`, on an App in front of the fake GitHub, with the poller running.
struct MemberLink {
    state: AppState,
    pool: PgPool,
    org: Uuid,
    project: Uuid,
    hooks: String,
    member: Uuid,
    admin: Uuid,
    member_token: String,
    admin_token: String,
    events: tokio::sync::mpsc::UnboundedReceiver<(String, Value)>,
    /// Events heard before a test asked for them: other members' notices arrive on their own.
    heard: Vec<(String, Value)>,
    switches: std::sync::Arc<GitHubSwitches>,
    _poller: PollingRun,
    /// Restores `STUDIO_DEV_WEBHOOKS` when the fixture ends.
    _webhooks: crate::integrations::conversations::fake_harness::Environment,
}

impl MemberLink {
    async fn new(pool: PgPool) -> anyhow::Result<Self> {
        Self::held_by(pool, HeldBy::Studio).await
    }

    async fn held_by(pool: PgPool, held_by: HeldBy) -> anyhow::Result<Self> {
        use axum::{Router, extract::Path, routing::post};
        let webhooks = crate::integrations::conversations::fake_harness::Environment::keys(&[
            "STUDIO_DEV_WEBHOOKS",
        ]);
        // SAFETY: this child process runs this one test.
        unsafe { std::env::set_var("STUDIO_DEV_WEBHOOKS", "loopback") };
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let admin: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let (member, project) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Jay')")
            .bind(member)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(member)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Ship','ship')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(member).execute(&pool).await?;
        assert!(matches!(
            state.authz.check(member, org, org, "manage_org").await,
            Err(AppError::Forbidden)
        ));

        // Each person's agent hears setup events at its own path of one receiver.
        let (heard, events) = tokio::sync::mpsc::unbounded_channel::<(String, Value)>();
        let receiver = Router::new().route(
            "/{who}",
            post(move |Path(who): Path<String>, Json(body): Json<Value>| {
                let heard = heard.clone();
                async move {
                    let _ = heard.send((who, body));
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let hooks = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, receiver).await });
        let member_token = connect_agent(&pool, (org, project, member), &hooks, "member").await?;
        let admin_token = connect_agent(&pool, (org, project, admin), &hooks, "admin").await?;

        let (_, upstream) = system_github_authority::fake::GitHub::serve().await?;
        let switches = std::sync::Arc::new(GitHubSwitches::default());
        let api = serve_device_switch(upstream, switches.clone()).await?;
        let source = match held_by {
            HeldBy::Studio => super::super::app::Source::Key(GitHubApp::fixture(&api)),
            HeldBy::SandboxAccess => super::super::app::Source::Access {
                access: crate::sandbox_access::SandboxAccess::new(
                    serve_device_holder(&api, org).await?,
                    "tenant".into(),
                    None,
                    std::env::var("SYSTEM_SERVICE_IDENTITY_FILE")?.into(),
                ),
                api: api.clone(),
                web: api.clone(),
            },
        };
        super::super::app::GitHub::new(source, "http://localhost").install()?;
        let poller = PollingRun(tokio::spawn(super::super::device::run_for_test(
            state.clone(),
        )));
        Ok(Self {
            state,
            pool,
            org,
            project,
            hooks,
            member,
            admin,
            member_token,
            admin_token,
            events,
            heard: Vec::new(),
            switches,
            _poller: poller,
            _webhooks: webhooks,
        })
    }

    /// Another member who is not an admin, with an agent at `{hooks}/{name}`.
    async fn add_member(&self, name: &str) -> anyhow::Result<(Uuid, String)> {
        let person = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(person)
            .bind(name)
            .execute(&self.pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(self.org)
            .bind(person)
            .execute(&self.pool)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(self.org).bind(self.project).bind(person)
            .execute(&self.pool).await?;
        let token = connect_agent(
            &self.pool,
            (self.org, self.project, person),
            &self.hooks,
            name,
        )
        .await?;
        Ok((person, token))
    }

    /// No agent hears anything more.
    async fn quiet(&mut self) {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            self.heard.is_empty() && self.events.try_recv().is_err(),
            "an agent heard an event it should not: {:?}",
            self.heard
        );
    }

    /// `person` approves their code at once; answers `read source?wait=github`.
    async fn approve_and_wait(&self, person: Uuid, token: &str) -> anyhow::Result<Value> {
        self.approve_in(self.org, person, token).await
    }

    /// `person` approves their code in `org` at once; answers `read source?wait=github`.
    async fn approve_in(&self, org: Uuid, person: Uuid, token: &str) -> anyhow::Result<Value> {
        approve_now(&self.pool, org, person).await?;
        browser_terminal_tool(
            &self.state,
            token,
            "read",
            json!({"path": "source?wait=github"}),
        )
        .await
    }

    /// The next `setup.updated` data that went to `who`'s agent, whatever reached others first.
    async fn event(&mut self, who: &str) -> anyhow::Result<Value> {
        if let Some(at) = self.heard.iter().position(|(heard_by, _)| heard_by == who) {
            return Ok(self.heard.remove(at).1["data"].clone());
        }
        loop {
            let (heard_by, event) =
                tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("receiver closed"))?;
            if heard_by == who {
                return Ok(event["data"].clone());
            }
            self.heard.push((heard_by, event));
        }
    }

    async fn installations(&self) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM github_installations WHERE org_id=$1")
                .bind(self.org)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// `member`'s browser returns from GitHub with a code for `login`, finishing the browser
    /// link `started` gave them (`redirectUrl` from `update github/account` or Settings).
    async fn browser_link(&self, member: Uuid, started: &Value, login: &str) -> anyhow::Result<()> {
        let redirect = url::Url::parse(started["redirectUrl"].as_str().expect("redirectUrl"))?;
        let flow = redirect
            .query_pairs()
            .find(|(name, _)| name == "state")
            .expect("state")
            .1
            .into_owned();
        let user = CurrentUser {
            user_id: member,
            session_id: Uuid::new_v4(),
        };
        let response = callback(
            State(self.state.clone()),
            Ok(user),
            Query(Callback {
                state: Some(flow),
                code: Some(login.into()),
                installation_id: None,
                setup_action: None,
            }),
        )
        .await;
        anyhow::ensure!(
            response.status() == StatusCode::SEE_OTHER,
            "{}",
            response.status()
        );
        Ok(())
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and loopback GitHub"]
async fn postgres_viewer_source_preserves_own_waiting_authorization() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_TEST_VIEWER_GITHUB_WAITING_CHILD";
    const TEST: &str =
        "github::flows::tests::postgres_viewer_source_preserves_own_waiting_authorization";
    if std::env::var_os(CHILD).is_none() {
        let status = tokio::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .status()
            .await?;
        anyhow::ensure!(
            status.success(),
            "viewer authorization regression child failed: {status}"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("github_viewer_waiting", |pool| async move {
        use super::super::device::{Progress, set_progress_for_test};
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let admin: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let (viewer, project) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Waiting Viewer')")
            .bind(viewer).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(viewer).execute(&pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Viewer waiting','viewer-waiting')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(viewer).execute(&pool).await?;
        state.authz.check(viewer, org, project, "read").await?;
        assert!(matches!(
            state.authz.check(viewer, org, org, "manage_org").await,
            Err(AppError::Forbidden)
        ));
        let token = "v".repeat(43);
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Viewer waiting',$5,now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(viewer).bind(org).bind(project).bind(hash(&token))
            .execute(&pool).await?;
        let (_, api) = system_github_authority::fake::GitHub::serve().await?;
        super::super::app::GitHub::new(
            super::super::app::Source::Key(GitHubApp::fixture(&api)),
            "http://localhost",
        ).install()?;
        let foreign_detail = "FOREIGN-ADMIN-FAILED-AUTHORIZATION";
        set_progress_for_test(&pool, org, admin, Some(Progress::Failed(foreign_detail.into()))).await?;
        set_progress_for_test(&pool, org, viewer, Some(Progress::Waiting)).await?;
        let expiry: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT expires_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(viewer).fetch_one(&pool).await?;
        let response = account(
            State(state.clone()),
            CurrentUser { user_id: viewer, session_id: Uuid::new_v4() },
        ).await?;
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
        let settings: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(settings["githubWaitingAuthorizations"].as_array().unwrap().len(), 1, "{settings}");
        let attempt = &settings["githubWaitingAuthorizations"][0];
        assert_eq!(attempt["organizationId"], org.to_string());
        assert_eq!(attempt["githubNextStep"]["action"], "wait_for_device_approval");
        assert_eq!(attempt["githubNextStep"]["codeExpiresAt"], json!(expiry));
        assert!(!settings.to_string().contains(foreign_detail), "{settings}");
        assert!(!settings.to_string().contains("link_own_github_identity"), "{settings}");

        let source = browser_terminal_tool(&state, &token, "read", json!({"path": "source"})).await?;
        assert_eq!(source["canConfigure"], false, "{source}");
        assert_eq!(source["githubMemberAuthorized"], false, "{source}");
        assert_eq!(source["githubDeviceCode"], "waiting", "{source}");
        assert_eq!(source["codeExpiresAt"], json!(expiry), "{source}");
        assert_eq!(source["githubNextStep"]["action"], "wait_for_device_approval", "{source}");
        assert!(!source.to_string().contains("link_own_github_identity"), "{source}");
        assert!(!source.to_string().contains(foreign_detail), "{source}");

        let expired_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "UPDATE github_device_codes SET expires_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2 RETURNING expires_at",
        ).bind(org).bind(viewer).fetch_one(&pool).await?;
        let source = browser_terminal_tool(&state, &token, "read", json!({"path": "source"})).await?;
        assert_eq!(source["githubDeviceCode"], "expired", "{source}");
        assert_eq!(source["githubNextStep"]["action"], "link_own_github_identity", "{source}");
        assert!(!source.to_string().contains(foreign_detail), "{source}");
        let response = account(
            State(state.clone()),
            CurrentUser { user_id: viewer, session_id: Uuid::new_v4() },
        ).await?;
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
        let settings: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(settings["githubWaitingAuthorizations"], json!([]), "{settings}");
        assert!(!settings.to_string().contains(foreign_detail), "{settings}");
        let retained: (String, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("SELECT status,expires_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(viewer).fetch_one(&pool).await?;
        assert_eq!(retained, ("waiting".into(), expired_at),
            "Read and account handlers must not reconcile the expired device row");
        Ok(())
    }).await
}

struct PollingChild {
    process: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
}

impl PollingChild {
    async fn spawn(
        schema: &studio_db::test_util::TestSchema,
        fixture: &NotificationFixture,
        gateway: &super::super::tokens::tests::Gateway,
        api: &str,
        access: Option<&str>,
    ) -> anyhow::Result<Self> {
        use tokio::io::AsyncBufReadExt;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "github::flows::tests::postgres_device_polling_process",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("STUDIO_TEST_POLLING_SCHEMA", schema.name())
            .env("STUDIO_TEST_POLLING_ORG", fixture.org.to_string())
            .env("STUDIO_TEST_POLLING_MEMBER", fixture.member.to_string())
            .env("STUDIO_TEST_POLLING_API", api)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true);
        if let Some(access) = access {
            command.env("STUDIO_TEST_POLLING_ACCESS", access);
        } else {
            command.env_remove("STUDIO_TEST_POLLING_ACCESS");
        }
        gateway.configure(&mut command);
        let mut process = command.spawn()?;
        let input = process.stdin.take().expect("piped stdin");
        let output =
            tokio::io::BufReader::new(process.stdout.take().expect("piped stdout")).lines();
        let mut child = Self {
            process,
            input,
            output,
        };
        child.command("ready").await?;
        Ok(child)
    }

    async fn command(&mut self, action: &str) -> anyhow::Result<Value> {
        use tokio::io::AsyncWriteExt;
        self.input
            .write_all(format!("{action}\n").as_bytes())
            .await?;
        self.input.flush().await?;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(line) = self.output.next_line().await? {
                if let Some(reply) = line.strip_prefix("POLLING_REPLY ") {
                    return Ok(serde_json::from_str(reply)?);
                }
            }
            anyhow::bail!("polling child exited before replying to {action}")
        })
        .await?
    }

    async fn close(mut self) -> anyhow::Result<()> {
        self.command("stop").await?;
        self.process.kill().await?;
        Ok(())
    }
}

struct PollingRun(tokio::task::JoinHandle<()>);

impl Drop for PollingRun {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[tokio::test]
#[ignore = "subprocess helper for real PostgreSQL polling regressions"]
async fn postgres_device_polling_process() -> anyhow::Result<()> {
    use std::str::FromStr;
    use tokio::io::AsyncBufReadExt;
    let Ok(schema) = std::env::var("STUDIO_TEST_POLLING_SCHEMA") else {
        return Ok(());
    };
    super::super::authority::reset_key_device_clock();
    let options = sqlx::postgres::PgConnectOptions::from_str(&std::env::var("TEST_DATABASE_URL")?)?
        .options([("search_path", schema.as_str())]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .connect_with(options)
        .await?;
    let (state, ..) = crate::model_access::smoke::seed(pool.clone()).await?;
    let api = std::env::var("STUDIO_TEST_POLLING_API")?;
    let source = if let Ok(endpoint) = std::env::var("STUDIO_TEST_POLLING_ACCESS") {
        super::super::app::Source::Access {
            access: crate::sandbox_access::SandboxAccess::new(
                endpoint,
                "tenant".into(),
                None,
                std::env::var("SYSTEM_SERVICE_IDENTITY_FILE")?.into(),
            ),
            api: api.clone(),
            web: api.clone(),
        }
    } else {
        super::super::app::Source::Key(GitHubApp::fixture(&api))
    };
    super::super::app::GitHub::new(source, "http://localhost").install()?;
    let org = Uuid::parse_str(&std::env::var("STUDIO_TEST_POLLING_ORG")?)?;
    let member = Uuid::parse_str(&std::env::var("STUDIO_TEST_POLLING_MEMBER")?)?;
    let mut input = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut running: Option<PollingRun> = None;
    while let Some(action) = input.next_line().await? {
        let reply = match action.as_str() {
            "ready" => json!(true),
            "start" => {
                let app = GitHubApp::current().await?;
                super::super::device::start(&state, &app, member, org)
                    .await
                    .ok_or_else(|| anyhow::anyhow!("device start failed"))?
            }
            "run" => {
                anyhow::ensure!(running.is_none(), "poller already running");
                running = Some(PollingRun(tokio::spawn(
                    super::super::device::run_for_test(state.clone()),
                )));
                json!(true)
            }
            "stop" => {
                drop(running.take());
                json!(true)
            }
            "claim" => json!(super::super::device_store::claim_due(&pool).await?.len()),
            "views" => {
                let response = account(
                    State(state.clone()),
                    CurrentUser {
                        user_id: member,
                        session_id: Uuid::new_v4(),
                    },
                )
                .await?;
                let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
                let settings: Value = serde_json::from_slice(&bytes)?;
                let source = browser_terminal_tool(
                    &state,
                    &"l".repeat(43),
                    "read",
                    json!({"path": "source"}),
                )
                .await?;
                json!({"settings": settings, "source": source})
            }
            _ => anyhow::bail!("unknown polling action {action}"),
        };
        println!("\nPOLLING_REPLY {reply}");
    }
    Ok(())
}

async fn polling_due(fixture: &NotificationFixture) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE github_device_codes SET poll_seconds=1,next_poll_at=now()-interval '1 second'
         WHERE org_id=$1 AND user_id=$2",
    )
    .bind(fixture.org)
    .bind(fixture.member)
    .execute(&fixture.state.pool)
    .await?;
    Ok(())
}

async fn polling_wait(
    mut condition: impl AsyncFnMut() -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if condition().await? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await?
}

async fn polling_no_event(fixture: &mut NotificationFixture) {
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(1200),
            fixture.events.recv()
        )
        .await
        .is_err(),
        "a waiting or already settled authorization must not emit another notice"
    );
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real subprocesses, GitHub and credential gateway"]
async fn postgres_nonholder_tick_preserves_waiting_until_holder_connects() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_holder", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        let mut stranger = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        polling_due(&fixture).await?;
        stranger.command("run").await?;
        polling_no_event(&mut fixture).await;
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            Some(super::super::device::Progress::Waiting),
            "a different keyholder cannot expire an authorization it does not hold"
        );
        assert!(github.calls("POST", "login/oauth/access_token").is_empty());
        stranger.close().await?;
        holder.command("run").await?;
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], true, "{event}");
        assert_eq!(event["data"]["detail"], "connected", "{event}");
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            None
        );
        assert_eq!(
            gateway
                .calls()
                .iter()
                .filter(|(method, _)| method == "UpdateProvider")
                .count(),
            2,
            "redemption must save the real credential and mirror it to the standard runtime"
        );
        let linked: i64 =
            sqlx::query_scalar("SELECT count(*) FROM member_github_accounts WHERE user_id=$1")
                .bind(fixture.member)
                .fetch_one(&fixture.state.pool)
                .await?;
        assert_eq!(linked, 1);
        polling_no_event(&mut fixture).await;
        holder.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real subprocesses, GitHub and credential gateway"]
async fn postgres_finalization_outlasts_poll_pace_without_duplicate_redemption()
-> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_finalize", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        let mut stranger = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        sqlx::query(
            "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,99,'before')",
        ).bind(fixture.member).execute(&fixture.state.pool).await?;
        let mut blocker = fixture.state.pool.begin().await?;
        sqlx::query("SELECT user_id FROM member_github_accounts WHERE user_id=$1 FOR UPDATE")
            .bind(fixture.member).execute(&mut *blocker).await?;
        let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *blocker).await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        stranger.command("run").await?;
        polling_wait(async || Ok(gateway.calls().len() >= 2)).await?;
        polling_wait(async || {
            Ok(sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                 WHERE $1=ANY(pg_blocking_pids(pid))
                 AND query LIKE 'INSERT INTO member_github_accounts%')",
            ).bind(blocker_pid).fetch_one(&fixture.state.pool).await?)
        }).await?;
        // Longer than the one-second pace and several scaled renewal periods.
        let first_lease: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member).await?,
            Some(super::super::device::Progress::Waiting),
            "the active finalizer retains its claim even after forgetting the redeemed key handle"
        );
        assert_eq!(github.calls("POST", "login/oauth/access_token").len(), 1);
        assert_eq!(
            gateway.calls().iter().filter(|(method, _)| method == "UpdateProvider").count(), 2
        );
        let renewed_lease: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert!(renewed_lease > first_lease,
            "the blocked finalizer must actually renew, not merely avoid another redemption");
        assert!(fixture.events.try_recv().is_err());
        blocker.rollback().await?;
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], true, "{event}");
        assert_eq!(event["data"]["detail"], "connected", "{event}");
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member).await?,
            None
        );
        polling_no_event(&mut fixture).await;
        holder.close().await?;
        stranger.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real subprocesses and GitHub"]
async fn postgres_claim_without_reschedule_recovers_only_after_lease() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_crash", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, ..) = polling_access(&mut fixture, &api).await?;
        let mut holder =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        let mut survivor =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        polling_due(&fixture).await?;
        assert_eq!(holder.command("claim").await?, json!(1));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            holder.command("claim").await?,
            json!(0),
            "an unexpired lease is exclusive"
        );
        holder.close().await?;
        assert_eq!(
            survivor.command("claim").await?,
            json!(0),
            "a process crash cannot release an unexpired lease"
        );
        let remaining: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM next_poll_at-clock_timestamp())::float8
             FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        anyhow::ensure!(
            remaining > 0.0 && remaining <= 65.0,
            "claim lease outside test bound"
        );
        tokio::time::sleep(std::time::Duration::from_secs_f64(remaining + 0.1)).await;
        assert_eq!(
            survivor.command("claim").await?,
            json!(1),
            "a crashed process leaves its unrescheduled claim recoverable after the lease"
        );
        survivor.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real subprocesses and GitHub"]
async fn postgres_holder_gone_waits_until_expiry_and_notifies_once() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_gone", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        holder.close().await?;
        let mut stranger = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        polling_due(&fixture).await?;
        stranger.command("run").await?;
        polling_no_event(&mut fixture).await;
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            Some(super::super::device::Progress::Waiting)
        );
        sqlx::query(
            "UPDATE github_device_codes SET expires_at=now()-interval '1 second',
             next_poll_at=now()+interval '5 minutes' WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .execute(&fixture.state.pool)
        .await?;
        polling_no_event(&mut fixture).await;
        let status: String = sqlx::query_scalar(
            "SELECT status FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        assert_eq!(
            status, "waiting",
            "elapsed approval deadline cannot sweep a still-valid lease"
        );
        sqlx::query(
            "UPDATE github_device_codes SET next_poll_at=clock_timestamp()-interval '1 second'
             WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .execute(&fixture.state.pool)
        .await?;
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], false, "{event}");
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            Some(super::super::device::Progress::Expired)
        );
        polling_no_event(&mut fixture).await;
        stranger.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; two real access-mode subprocesses"]
async fn postgres_access_workers_keep_at_most_one_redemption_in_flight() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_poll_access", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls, in_flight, peak) = polling_access(&mut fixture, &api).await?;
        let mut first =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        let mut second =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        first.command("start").await?;
        polling_due(&fixture).await?;
        first.command("run").await?;
        second.command("run").await?;
        polling_wait(async || Ok(calls.load(Ordering::SeqCst) > 0)).await?;
        tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
        assert_eq!(
            peak.load(Ordering::SeqCst),
            1,
            "two access-mode processes must renew the same exclusive claim through slow HTTP"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            Some(super::super::device::Progress::Waiting)
        );
        assert!(fixture.events.try_recv().is_err());
        sqlx::query(
            "UPDATE github_device_codes SET poll_seconds=30 WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .execute(&fixture.state.pool)
        .await?;
        fixture.release.notify_waiters();
        polling_wait(async || {
            Ok(in_flight.load(Ordering::SeqCst) == 0
                && sqlx::query_scalar::<_, bool>(
                    "SELECT next_poll_at>now()+interval '20 seconds'
                     FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
                )
                .bind(fixture.org)
                .bind(fixture.member)
                .fetch_one(&fixture.state.pool)
                .await?)
        })
        .await?;
        let rescheduled: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let stopped: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        assert_eq!(
            stopped, rescheduled,
            "late renewal must not override the normal pending reschedule"
        );
        first.close().await?;
        second.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real subprocess, SQL finalizer and replacement"]
async fn postgres_old_claim_renewal_cannot_move_replacement() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_replace", 10).await?;
    let result = polling_bounded(async {
        let fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        sqlx::query(
            "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,99,'before')",
        ).bind(fixture.member).execute(&fixture.state.pool).await?;
        let mut blocker = fixture.state.pool.begin().await?;
        sqlx::query("SELECT user_id FROM member_github_accounts WHERE user_id=$1 FOR UPDATE")
            .bind(fixture.member).execute(&mut *blocker).await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(gateway.calls().len() >= 2)).await?;
        // A fresh handle replaces the blocked worker's row; its future schedule
        // is intentionally distinct from both the pace and the claim lease.
        holder.command("start").await?;
        let scheduled: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "UPDATE github_device_codes SET next_poll_at=now()+interval '5 minutes'
             WHERE org_id=$1 AND user_id=$2 RETURNING next_poll_at",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let current: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(current, scheduled, "old renewal cannot extend a replacement handle");
        blocker.rollback().await?;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let after_completion: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(after_completion, scheduled, "completed old work cannot keep renewing its replacement");
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member).await?,
            Some(super::super::device::Progress::Waiting)
        );
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

async fn polling_access(
    fixture: &mut NotificationFixture,
    api: &str,
) -> anyhow::Result<(
    String,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
)> {
    use axum::{
        Router,
        routing::{get, post},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let key = Arc::new(system_github_authority::App::fixture(1, api));
    let identity = key.identity();
    let devices = Arc::new(system_github_authority::DeviceFlows::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let released = fixture.release.clone();
    let router = Router::new()
        .route(
            wire::route::APP,
            get(move || {
                let identity = identity.clone();
                async move { Json(identity) }
            }),
        )
        .route(
            wire::route::DEVICE,
            post(move |Json(request): Json<wire::DeviceRequest>| {
                let (key, devices) = (key.clone(), devices.clone());
                async move {
                    let code = key.device_start().await.expect("real device start");
                    Json(wire::DeviceStarted {
                        handle: devices.hold("", request.member, key.identity().app_id, &code),
                        user_code: code.user_code,
                        verification_uri: code.verification_uri,
                        expires_in: code.expires_in,
                        interval: code.interval,
                    })
                }
            }),
        )
        .route(
            wire::route::DEVICE_LINK,
            post({
                let (calls, in_flight, peak) = (calls.clone(), in_flight.clone(), peak.clone());
                move |Json(_request): Json<wire::DeviceLinkRequest>| {
                    let (calls, in_flight, peak, released) = (
                        calls.clone(),
                        in_flight.clone(),
                        peak.clone(),
                        released.clone(),
                    );
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(active, Ordering::SeqCst);
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            released.notified(),
                        )
                        .await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        (
                            StatusCode::CONFLICT,
                            Json(json!({
                                "error": {"code": "github_device_pending"}
                            })),
                        )
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    // Track the access server separately from the fixture's webhook receiver.
    fixture.deliveries.push(tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("access stand-in");
    }));
    Ok((endpoint, calls, in_flight, peak))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; active access worker process crash"]
async fn postgres_active_worker_crash_stops_renewal_then_allows_reclaim() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_poll_active_crash", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls, ..) = polling_access(&mut fixture, &api).await?;
        let mut holder =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        let mut survivor =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(calls.load(Ordering::SeqCst) == 1)).await?;
        let first: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        polling_wait(async || {
            Ok(sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
                "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
            )
            .bind(fixture.org)
            .bind(fixture.member)
            .fetch_one(&fixture.state.pool)
            .await?
                > first)
        })
        .await?;
        holder.close().await?;
        assert_eq!(
            survivor.command("claim").await?,
            json!(0),
            "the last renewed lease remains exclusive after process death"
        );
        let last: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        let remaining = (last - chrono::Utc::now()).to_std().unwrap_or_default();
        tokio::time::sleep(remaining + std::time::Duration::from_millis(100)).await;
        let stopped: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .fetch_one(&fixture.state.pool)
        .await?;
        assert_eq!(stopped, last, "a dead active process cannot keep renewing");
        assert_eq!(survivor.command("claim").await?, json!(1));
        assert!(fixture.events.try_recv().is_err());
        survivor.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; accepted redemption finalizes after its approval deadline"]
async fn postgres_accepted_redemption_connects_after_deadline_with_healthy_lease()
-> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_late_finish", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        let mut observer = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        sqlx::query("UPDATE agent_connections SET token_hash=$1 WHERE actor_id=$2")
            .bind(hash(&"l".repeat(43))).bind(fixture.member).execute(&fixture.state.pool).await?;
        let mut blocker = polling_block_finalization(&fixture).await?;
        let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *blocker).await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_finalization_blocked(&fixture, blocker_pid).await?;
        assert_eq!(github.calls("POST", "login/oauth/access_token").len(), 1);
        assert_eq!(gateway.calls().iter().filter(|(method, _)| method == "UpdateProvider").count(), 2);
        let initial: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "UPDATE github_device_codes SET expires_at=clock_timestamp()+interval '2 seconds'
             WHERE org_id=$1 AND user_id=$2 RETURNING next_poll_at",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        observer.command("run").await?;
        polling_wait(async || Ok(sqlx::query_scalar::<_, bool>(
            "SELECT clock_timestamp()>expires_at+interval '1 second' AND next_poll_at>$3
             AND next_poll_at>clock_timestamp() FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).bind(initial).fetch_one(&fixture.state.pool).await?)).await?;
        let raw: String = sqlx::query_scalar(
            "SELECT status FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(raw, "waiting", "a healthy finalization lease must prevent the time-only expiry sweep");
        let views = holder.command("views").await?;
        assert_eq!(views["source"]["githubDeviceCode"], "expired", "{views}");
        assert_eq!(views["settings"]["githubWaitingAuthorizations"], json!([]), "{views}");
        assert!(fixture.events.try_recv().is_err(), "effective Expired reads must not emit expiry");
        blocker.rollback().await?;
        polling_connected_once(&mut fixture).await?;
        let connected = holder.command("views").await?;
        assert_eq!(connected["source"]["githubConnected"], true, "{connected}");
        assert_eq!(connected["source"]["githubMemberAuthorized"], true, "{connected}");
        assert_eq!(connected["source"]["githubDeviceCode"], "none", "{connected}");
        assert_eq!(connected["settings"]["githubWaitingAuthorizations"], json!([]), "{connected}");
        assert_eq!(github.calls("POST", "login/oauth/access_token").len(), 1);
        holder.close().await?;
        observer.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; failed finalization after approval deadline remains Failed"]
async fn postgres_finalization_failure_after_deadline_remains_failed() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_late_failure", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        let mut blocker = polling_block_finalization(&fixture).await?;
        let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *blocker).await?;
        sqlx::query(
            "ALTER TABLE github_installations ADD CONSTRAINT test_reject_finalization CHECK (false) NOT VALID",
        ).execute(&fixture.state.pool).await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_finalization_blocked(&fixture, blocker_pid).await?;
        sqlx::query(
            "UPDATE github_device_codes SET expires_at=clock_timestamp()+interval '1 second'
             WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).execute(&fixture.state.pool).await?;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(fixture.events.try_recv().is_err(), "healthy finalization must not emit expiry");
        blocker.rollback().await?;
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], false, "{event}");
        assert!(matches!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member).await?,
            Some(super::super::device::Progress::Failed(_))
        ), "the real installation write failure must remain Failed, not become Expired");
        let retained: String = sqlx::query_scalar(
            "SELECT status FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(retained, "failed");
        assert_eq!(github.calls("POST", "login/oauth/access_token").len(), 1);
        polling_no_event(&mut fixture).await;
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

async fn polling_block_finalization(
    fixture: &NotificationFixture,
) -> anyhow::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,99,'before')",
    )
    .bind(fixture.member)
    .execute(&fixture.state.pool)
    .await?;
    let mut blocker = fixture.state.pool.begin().await?;
    sqlx::query("SELECT user_id FROM member_github_accounts WHERE user_id=$1 FOR UPDATE")
        .bind(fixture.member)
        .execute(&mut *blocker)
        .await?;
    Ok(blocker)
}

async fn polling_finalization_blocked(
    fixture: &NotificationFixture,
    blocker_pid: i32,
) -> anyhow::Result<()> {
    polling_wait(async || {
        Ok(sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))
         AND query LIKE 'INSERT INTO member_github_accounts%')",
        )
        .bind(blocker_pid)
        .fetch_one(&fixture.state.pool)
        .await?)
    })
    .await
}

async fn polling_connected_once(fixture: &mut NotificationFixture) -> anyhow::Result<()> {
    let event = fixture.event().await?;
    assert_eq!(event["data"]["ok"], true, "{event}");
    assert_eq!(event["data"]["detail"], "connected", "{event}");
    let login: String =
        sqlx::query_scalar("SELECT login FROM member_github_accounts WHERE user_id=$1")
            .bind(fixture.member)
            .fetch_one(&fixture.state.pool)
            .await?;
    assert_eq!(login, "writer");
    let installations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM github_installations WHERE org_id=$1 AND connected_by=$2",
    )
    .bind(fixture.org)
    .bind(fixture.member)
    .fetch_one(&fixture.state.pool)
    .await?;
    assert!(
        installations > 0,
        "accepted grant must finish recording its installations"
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
    )
    .bind(fixture.org)
    .bind(fixture.member)
    .fetch_one(&fixture.state.pool)
    .await?;
    assert_eq!(rows, 0, "Connected removes the same-handle waiting row");
    polling_no_event(fixture).await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; pending HTTP answer crosses approval deadline"]
async fn postgres_pending_poll_returning_after_deadline_expires_once() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_poll_late_pending", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls, active, _) = polling_access(&mut fixture, &api).await?;
        let mut holder =
            PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_wait(async || {
            Ok(calls.load(Ordering::SeqCst) == 1 && active.load(Ordering::SeqCst) == 1)
        })
        .await?;
        sqlx::query(
            "UPDATE github_device_codes SET expires_at=clock_timestamp()+interval '1 second',
             poll_seconds=30 WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .execute(&fixture.state.pool)
        .await?;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(
            fixture.events.try_recv().is_err(),
            "an active renewed poll must not be expired by the sweep"
        );
        fixture.release.notify_waiters();
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], false, "{event}");
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            Some(super::super::device::Progress::Expired)
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "late Pending must expire rather than poll again"
        );
        polling_no_event(&mut fixture).await;
        holder.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; foreign process sweeps an unleased expired authorization"]
async fn postgres_unleased_expired_row_notifies_once_from_any_process() -> anyhow::Result<()> {
    let schema =
        studio_db::test_util::TestSchema::create("github_poll_unleased_expiry", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        holder.close().await?;
        sqlx::query(
            "UPDATE github_device_codes SET expires_at=clock_timestamp()-interval '1 second',
             next_poll_at=clock_timestamp()-interval '1 second' WHERE org_id=$1 AND user_id=$2",
        )
        .bind(fixture.org)
        .bind(fixture.member)
        .execute(&fixture.state.pool)
        .await?;
        let mut stranger = PollingChild::spawn(&schema, &fixture, &gateway, &api, None).await?;
        stranger.command("run").await?;
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], false, "{event}");
        assert_eq!(
            super::super::device::progress(&fixture.state.pool, fixture.org, fixture.member)
                .await?,
            Some(super::super::device::Progress::Expired)
        );
        assert!(github.calls("POST", "login/oauth/access_token").is_empty());
        polling_no_event(&mut fixture).await;
        stranger.close().await?;
        Ok(())
    })
    .await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

async fn polling_redeeming_access(
    fixture: &mut NotificationFixture,
    api: &str,
    gateway: &super::super::tokens::tests::Gateway,
) -> anyhow::Result<(
    String,
    std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
)> {
    use axum::{
        Router,
        response::IntoResponse,
        routing::{get, post},
    };
    use std::sync::{Arc, Mutex};
    let key = Arc::new(system_github_authority::App::fixture(1, api));
    let identity = key.identity();
    let devices = Arc::new(system_github_authority::DeviceFlows::default());
    let replies = Arc::new(Mutex::new(Vec::new()));
    let credentials = Arc::new(gateway.access());
    let organization = fixture.org;
    let router = Router::new()
        .route(wire::route::APP, get(move || {
            let identity = identity.clone();
            async move { Json(identity) }
        }))
        .route(wire::route::DEVICE, post({
            let (key, devices) = (key.clone(), devices.clone());
            move |Json(request): Json<wire::DeviceRequest>| {
                let (key, devices) = (key.clone(), devices.clone());
                async move {
                    let code = key.device_start().await.expect("real device start");
                    Json(wire::DeviceStarted {
                        handle: devices.hold("tenant", request.member, key.identity().app_id, &code),
                        user_code: code.user_code, verification_uri: code.verification_uri,
                        expires_in: code.expires_in, interval: code.interval,
                    })
                }
            }
        }))
        .route(wire::route::DEVICE_LINK, post({
            let replies = replies.clone();
            move |Json(request): Json<wire::DeviceLinkRequest>| {
                let (key, devices, replies, credentials) =
                    (key.clone(), devices.clone(), replies.clone(), credentials.clone());
                async move {
                    match devices.link(&key, &request.handle, "tenant", request.member).await.expect("real redemption") {
                        system_github_authority::DeviceLink::Linked(token, approved_linked) => {
                            devices.forget(&request.handle);
                            credentials.save(
                                &system_github_authority::user_provider(request.member),
                                system_github_authority::USER_PROVIDER_TYPE,
                                system_github_authority::USER_CREDENTIAL,
                                &token.access_token, request.member, organization,
                            ).await.expect("store the actual redeemed credential through Gateway");
                            replies.lock().unwrap().push((request.handle, "linked".into()));
                            // The host boundary returns the actual accepted grant. Studio still
                            // mirrors credentials through Gateway before its blocked finish_link.
                            Json(approved_linked).into_response()
                        }
                        system_github_authority::DeviceLink::NotHeld => {
                            replies.lock().unwrap().push((request.handle, "not_held".into()));
                            (StatusCode::CONFLICT, Json(json!({"error": {
                                "code": "github_device_pending", "deviceState": "not_held"
                            }}))).into_response()
                        }
                        system_github_authority::DeviceLink::Pending { state, interval } => {
                            replies.lock().unwrap().push((request.handle, "pending".into()));
                            (StatusCode::CONFLICT, Json(json!({"error": {
                                "code": "github_device_pending", "deviceState": state, "interval": interval
                            }}))).into_response()
                        }
                    }
                }
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    fixture.deliveries.push(tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("redeeming access stand-in");
    }));
    Ok((endpoint, replies))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; owned process stall loses lease without fencing accepted work"]
async fn postgres_access_lease_loss_does_not_fence_accepted_redemption() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_poll_lease_loss", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, replies) = polling_redeeming_access(&mut fixture, &api, &gateway).await?;
        let mut first = PollingChild::spawn(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        let mut second = slowdown_child(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        first.command("start").await?;
        let mut blocker = polling_block_finalization(&fixture).await?;
        let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *blocker).await?;
        polling_due(&fixture).await?;
        first.command("run").await?;
        polling_finalization_blocked(&fixture, blocker_pid).await?;
        assert_eq!(github.calls("POST", "login/oauth/access_token").len(), 1);
        assert!(!gateway.calls().is_empty(), "accepted access redemption must use the credential gateway");
        let original_handle = replies.lock().unwrap()[0].0.clone();
        let initial: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "UPDATE github_device_codes SET expires_at=clock_timestamp()+interval '6 seconds'
             WHERE org_id=$1 AND user_id=$2 RETURNING next_poll_at",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        polling_wait(async || Ok(sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT next_poll_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await? > initial)).await?;
        let pid = first.process.id().ok_or_else(|| anyhow::anyhow!("owned polling child exited"))?;
        anyhow::ensure!(tokio::process::Command::new("/bin/kill")
            .args(["-STOP", &pid.to_string()]).status().await?.success(), "could not stop owned child");
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let claimable: bool = sqlx::query_scalar(
            "SELECT next_poll_at<clock_timestamp() AND expires_at>clock_timestamp()
             FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert!(claimable, "A's runtime stall must lapse its real one-second lease before approval expiry");
        second.command("run").await?;
        polling_wait(async || Ok(replies.lock().unwrap().len() >= 2)).await?;
        {
            let observed = replies.lock().unwrap();
            assert_eq!(observed.as_slice(), &[
                (original_handle.clone(), "linked".into()),
                (original_handle, "not_held".into()),
            ], "B must observe the real holder forgetting A's accepted handle, never a terminal rejection");
        }
        let retained: (String, bool, bool) = sqlx::query_as(
            "SELECT status,expires_at>clock_timestamp(),next_poll_at>clock_timestamp()+interval '30 seconds'
             FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(retained, ("waiting".into(), true, true),
            "interleaving A accepted/blocked, A stopped, lease elapsed, B NotHeld must retain waiting under B's production lease");
        assert!(fixture.events.try_recv().is_err(), "B NotHeld must never terminally settle A's accepted redemption");
        polling_wait(async || Ok(sqlx::query_scalar::<_, bool>(
            "SELECT expires_at<clock_timestamp() FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?)).await?;
        anyhow::ensure!(tokio::process::Command::new("/bin/kill")
            .args(["-CONT", &pid.to_string()]).status().await?.success(), "could not resume owned child");
        first.command("ready").await?;
        let protected: bool = sqlx::query_scalar(
            "SELECT next_poll_at>clock_timestamp()+interval '20 seconds'
             FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert!(protected, "A must resume after approval expiry but before B's lease horizon");
        blocker.rollback().await?;
        polling_connected_once(&mut fixture).await?;
        assert_eq!(github.calls("POST", "login/oauth/access_token").len(), 1);
        first.close().await?;
        second.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

async fn polling_bounded(exercise: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    use futures::FutureExt;
    match tokio::time::timeout(
        std::time::Duration::from_secs(90),
        std::panic::AssertUnwindSafe(exercise).catch_unwind(),
    )
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => anyhow::bail!("polling regression panicked; cleaning up its shared schema"),
        Err(_) => anyhow::bail!("polling regression exceeded its 90-second bound"),
    }
}

include!("device_poll_regressions.rs");

#[test]
fn callback_error_redirects_with_code_and_scope() {
    for (error, expected_code) in [
        (AppError::NotFound, "not-installed"),
        (AppError::LoginExpired, "expired"),
        (AppError::Forbidden, "forbidden"),
        (AppError::Conflict("dup".into()), "conflict"),
        (AppError::Unavailable("down".into()), "failed"),
    ] {
        let code = failure_code(&error);
        assert_eq!(code, expected_code);
        let org_resp = error_redirect(code, "&githubScope=organization");
        assert_eq!(org_resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            org_resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some(
                format!("/?githubConnectionError={expected_code}&githubScope=organization")
                    .as_str()
            ),
        );
        let personal_resp = error_redirect(code, "");
        assert_eq!(personal_resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            personal_resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some(format!("/?githubConnectionError={expected_code}").as_str()),
        );
    }
    assert!(failure_cause("finish-in-studio").contains("The GitHub App is installed."));
    assert!(failure_cause("requested").contains("organization owner must approve"));
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, loopback GitHub and credential gateway"]
async fn postgres_github_1click_connect_callback_matrix() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_TEST_GITHUB_1CLICK_MATRIX_CHILD";
    const TEST: &str = "github::flows::tests::postgres_github_1click_connect_callback_matrix";
    if std::env::var(CHILD).is_err() {
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut command = tokio::process::Command::new(std::env::current_exe()?);
        command
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD, "1");
        gateway.configure(&mut command);
        let status = command.status().await?;
        anyhow::ensure!(status.success(), "child test failed: {status}");
        return Ok(());
    }
    studio_db::test_util::isolated("github_1click_matrix", |pool| async move {
        let mut fixture = NotificationFixture::new(pool.clone()).await?;
        let (github, api) = system_github_authority::fake::GitHub::serve().await?;
        let state = fixture.state.clone();
        let app = GitHubApp::fixture(&api);
        super::super::app::GitHub::new(super::super::app::Source::Key(app), "http://localhost")
            .install()?;

        let admin = CurrentUser {
            user_id: fixture.member,
            session_id: Uuid::new_v4(),
        };
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other')")
            .bind(other)
            .execute(&pool)
            .await?;

        // 1. HTTP install returns connectUrl with the same state as redirectUrl; MCP begin_install omits connectUrl.
        let mcp_started = begin_install(&state, fixture.member, fixture.org, false)
            .await
            .map_err(|e| anyhow::anyhow!("begin_install: {e}"))?;
        assert!(mcp_started.get("connectUrl").is_none(), "MCP result must not expose connectUrl: {mcp_started}");
        let http_resp = install(State(state.clone()), admin, Path(fixture.org))
            .await
            .map_err(|e| anyhow::anyhow!("install: {e}"))?;
        let http_body: Value = serde_json::from_slice(
            &axum::body::to_bytes(http_resp.into_body(), 64 * 1024).await?,
        )?;
        let connect_url = url::Url::parse(http_body["connectUrl"].as_str().expect("connectUrl"))?;
        let redirect_url = url::Url::parse(http_body["redirectUrl"].as_str().expect("redirectUrl"))?;
        let connect_state = connect_url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .expect("connectUrl state")
            .1
            .into_owned();
        let redirect_state = redirect_url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .expect("redirectUrl state")
            .1
            .into_owned();
        assert_eq!(connect_state, redirect_state);

        // 2. Stateless callback (no state, installation_id present) — signed out AND signed in:
        //    redirects to finish-in-studio, exchanges NO code, sends NO failure notice.
        for user_arg in [Err(AppError::Unauthorized), Ok(admin)] {
            let resp = callback(
                State(state.clone()),
                user_arg,
                Query(Callback {
                    state: None,
                    code: Some("writer".into()),
                    installation_id: Some(7),
                    setup_action: Some("install".into()),
                }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::SEE_OTHER);
            assert_eq!(
                resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
                Some("/?githubConnectionError=finish-in-studio&githubScope=organization"),
            );
        }
        assert!(
            github.calls("POST", "login/oauth/access_token").is_empty(),
            "stateless callback must never exchange code"
        );
        assert!(fixture.events.try_recv().is_err(), "stateless callback must not emit a failure event");

        // 3. Another member's state with code + installation_id -> expired, no exchange.
        let foreign_state = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &foreign_state, other, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(foreign_state),
                code: Some("writer".into()),
                installation_id: Some(7),
                setup_action: Some("install".into()),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnectionError=expired"),
        );
        assert!(
            github.calls("POST", "login/oauth/access_token").is_empty(),
            "foreign state must never exchange code"
        );

        // 4. Unreachable installation_id (8 has read-only access) with valid state -> forbidden, 0 rows.
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(connect_state),
                code: Some("writer".into()),
                installation_id: Some(8),
                setup_action: Some("install".into()),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnectionError=forbidden&githubScope=organization"),
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM github_installations WHERE org_id=$1")
            .bind(fixture.org)
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 0, "unreachable installation_id must record no installation");

        // 5. setup_action=request with code + valid state (user has no reachable installations) -> requested.
        let req_state = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &req_state, fixture.member, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(req_state),
                code: Some("reader".into()),
                installation_id: None,
                setup_action: Some("request".into()),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnectionError=requested&githubScope=organization"),
        );

        // 6. installation_id + state, no code -> redirects to authorize; second callback connects stored installation.
        let no_code_state = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &no_code_state, fixture.member, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(no_code_state),
                code: None,
                installation_id: Some(7),
                setup_action: Some("install".into()),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let auth_loc = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .expect("authorize redirect");
        let auth_url = url::Url::parse(auth_loc)?;
        assert!(auth_url.path().ends_with("/login/oauth/authorize"), "{auth_loc}");
        let second_state = auth_url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .expect("second state")
            .1
            .into_owned();
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(second_state),
                code: Some("writer".into()),
                installation_id: None,
                setup_action: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnected=1&githubScope=organization"),
        );
        let installed: Vec<i64> = sqlx::query_scalar(
            "SELECT installation_id FROM github_installations WHERE org_id=$1 ORDER BY installation_id",
        )
        .bind(fixture.org)
        .fetch_all(&pool)
        .await?;
        assert_eq!(installed, vec![7]);

        // 7. Code + reachable installation_id + valid state -> connects ONLY that installation in one round trip.
        sqlx::query("DELETE FROM github_installations WHERE org_id=$1")
            .bind(fixture.org)
            .execute(&pool)
            .await?;
        let one_click_state = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &one_click_state, fixture.member, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(one_click_state),
                code: Some("writer".into()),
                installation_id: Some(7),
                setup_action: Some("install".into()),
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnected=1&githubScope=organization"),
        );
        let installed: Vec<i64> = sqlx::query_scalar(
            "SELECT installation_id FROM github_installations WHERE org_id=$1 ORDER BY installation_id",
        )
        .bind(fixture.org)
        .fetch_all(&pool)
        .await?;
        assert_eq!(installed, vec![7]);

        // 8. Connect starts with authorization. Reaching no installation, it continues to the
        //    install page in the same popup, and the install's callback connects it.
        sqlx::query("DELETE FROM github_installations WHERE org_id=$1")
            .bind(fixture.org)
            .execute(&pool)
            .await?;
        let authorize_first = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &authorize_first, fixture.member, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(authorize_first),
                code: Some("reader".into()),
                installation_id: None,
                setup_action: None,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let install_loc = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .expect("install redirect");
        let install_url = url::Url::parse(install_loc)?;
        assert!(install_url.path().ends_with("/installations/new"), "{install_loc}");
        let install_state = install_url
            .query_pairs()
            .find(|(k, _)| k == "state")
            .expect("install state")
            .1
            .into_owned();
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(install_state),
                code: Some("writer".into()),
                installation_id: Some(7),
                setup_action: Some("install".into()),
            }),
        )
        .await;
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnected=1&githubScope=organization"),
        );
        let installed: Vec<i64> = sqlx::query_scalar(
            "SELECT installation_id FROM github_installations WHERE org_id=$1 ORDER BY installation_id",
        )
        .bind(fixture.org)
        .fetch_all(&pool)
        .await?;
        assert_eq!(installed, vec![7]);

        // 9. An app already installed connects on authorization alone: no install page.
        sqlx::query("DELETE FROM github_installations WHERE org_id=$1")
            .bind(fixture.org)
            .execute(&pool)
            .await?;
        let installed_already = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &installed_already, fixture.member, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(installed_already),
                code: Some("writer".into()),
                installation_id: None,
                setup_action: None,
            }),
        )
        .await;
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnected=1&githubScope=organization"),
        );

        // 10. A member with installation 7 (account A) connected adds a source or shares more repositories:
        //     Connect opens GitHub's install and configure page (connectUrl), whose return names the
        //     installation. It connects in one round trip and never detours to the install page again.
        for (setup_action, code) in [("install", Some("writer")), ("update", Some("writer")), ("update", None)] {
            let existing: Vec<i64> = sqlx::query_scalar(
                "SELECT installation_id FROM github_installations WHERE org_id=$1",
            )
            .bind(fixture.org)
            .fetch_all(&pool)
            .await?;
            assert_eq!(existing, vec![7], "account A stays connected before {setup_action}");
            let configure = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
            record_flow(&pool, &configure, fixture.member, Some(fixture.org), None)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let resp = callback(
                State(state.clone()),
                Ok(admin),
                Query(Callback {
                    state: Some(configure),
                    code: code.map(str::to_owned),
                    installation_id: Some(7),
                    setup_action: Some(setup_action.into()),
                }),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::SEE_OTHER);
            let location = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .expect("location")
                .to_owned();
            assert!(!location.contains("/installations/new"), "{setup_action}: {location}");
            if code.is_none() {
                // No user code on the return: authorize once, naming the installation, then connected.
                let authorize = url::Url::parse(&location)?;
                assert!(authorize.path().ends_with("/login/oauth/authorize"), "{location}");
                let next = authorize
                    .query_pairs()
                    .find(|(k, _)| k == "state")
                    .expect("authorize state")
                    .1
                    .into_owned();
                let resp = callback(
                    State(state.clone()),
                    Ok(admin),
                    Query(Callback {
                        state: Some(next),
                        code: Some("writer".into()),
                        installation_id: None,
                        setup_action: None,
                    }),
                )
                .await;
                assert_eq!(
                    resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
                    Some("/?githubConnected=1&githubScope=organization"),
                );
            } else {
                assert_eq!(location, "/?githubConnected=1&githubScope=organization", "{setup_action}");
            }
            let installed: Vec<i64> = sqlx::query_scalar(
                "SELECT installation_id FROM github_installations WHERE org_id=$1 ORDER BY installation_id",
            )
            .bind(fixture.org)
            .fetch_all(&pool)
            .await?;
            assert_eq!(installed, vec![7], "{setup_action}: installation 7 stays connected once");
        }

        // 11. With account A connected, authorization alone finds it and ends: it never reaches the install
        //     page. That is why Connect sends a member with an installation to connectUrl instead.
        let authorize_only = random_state().map_err(|e| anyhow::anyhow!("{e}"))?;
        record_flow(&pool, &authorize_only, fixture.member, Some(fixture.org), None)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let resp = callback(
            State(state.clone()),
            Ok(admin),
            Query(Callback {
                state: Some(authorize_only),
                code: Some("writer".into()),
                installation_id: None,
                setup_action: None,
            }),
        )
        .await;
        assert_eq!(
            resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some("/?githubConnected=1&githubScope=organization"),
        );

        Ok(())
    })
    .await
}
