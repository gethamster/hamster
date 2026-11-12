use super::*;
use sqlx::PgPool;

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
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin,expires_at) VALUES($1,$2,'setup.updated','{}',$3,$4,'studio',NULL)")
            .bind(format!("sub_{}", Uuid::new_v4().simple())).bind(grant).bind(url)
            .bind(format!("whsec_{}", STANDARD.encode([5u8;32]))).execute(&pool).await?;
        Ok(Self {
            state,
            org,
            member,
            events,
            server,
            release,
            deliveries: Vec::new(),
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
        Ok(
            tokio::time::timeout(std::time::Duration::from_secs(5), self.events.recv())
                .await?
                .ok_or_else(|| anyhow::anyhow!("notification receiver closed"))?,
        )
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
            CurrentUser {
                user_id: fixture.member,
                session_id: Uuid::new_v4(),
            },
            Query(Callback {
                state: Some(flow),
                code: Some("failed-code".into()),
                installation_id: None,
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
            detail.contains("browser step failed") && detail.contains("Do not start another authorization"),
            "{detail}"
        );
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let browser = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
        assert_eq!(std::str::from_utf8(&browser)?, detail);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
async fn postgres_browser_failure_without_device_row_only_notifies_current_source_guidance()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_callback_no_device", |pool| async move {
        let mut fixture = NotificationFixture::new(pool).await?;
        let detail = super::super::device::browser_failed(
            &fixture.state,
            FlowPurpose::Installation(fixture.org),
            fixture.member,
            "The GitHub browser step failed.",
        )
        .await;
        let event = fixture.event().await?;
        assert_eq!(
            event["data"]["detail"],
            "GitHub authorization state changed; the current step is in Source."
        );
        assert_no_authorization_material(&event);
        assert!(detail.contains("Call update github/installations"), "{detail}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
async fn postgres_matched_success_notifies_after_deleting_the_device_row() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_device_success", |pool| async move {
        let mut fixture = NotificationFixture::new(pool).await?;
        fixture.waiting().await?;
        super::super::device::settle_for_test(
            &fixture.state, fixture.org, fixture.member, "fixture", Ok(()),
        ).await;
        assert!(super::super::device::authorization(
            &fixture.state.pool, fixture.org, fixture.member,
        ).await?.is_none());
        let event = fixture.event().await?;
        assert_eq!(event["data"]["ok"], true);
        super::super::device::settle_for_test(
            &fixture.state, fixture.org, fixture.member, "fixture", Ok(()),
        ).await;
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
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
async fn postgres_current_expired_device_notification_restarts() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_expired_notification", |pool| {
        terminal_device_notification(pool, true)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
async fn postgres_current_failed_device_notification_restarts() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_failed_notification", |pool| {
        terminal_device_notification(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
                CurrentUser {
                    user_id: fixture.member,
                    session_id: Uuid::new_v4(),
                },
                Query(Callback {
                    state: Some(flow),
                    code: Some("failed-code".into()),
                    installation_id: None,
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
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let browser = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
            assert!(std::str::from_utf8(&browser)?.contains("Read source"));
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
                CurrentUser {
                    user_id: member,
                    session_id: Uuid::new_v4(),
                },
                Query(Callback {
                    state: Some(flow),
                    code: Some("failed-code".into()),
                    installation_id: None,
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
                assert_eq!(detail, "GitHub authorization state changed; the current step is in Source.");
            }
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
async fn postgres_stalled_github_notification_does_not_block_or_retry_after_device_replacement()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_stalled_replacement", |pool| {
        stalled_notification_after_replacement(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
        assert!(super::super::device_store::end(
            &fixture.state.pool,
            org,
            member,
            &handle,
            super::super::device_store::Ended::Connected,
        )
        .await?, "replacement settled");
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
        CurrentUser {
            user_id: fixture.member,
            session_id: Uuid::new_v4(),
        },
        Query(Callback {
            state: Some(flow),
            code: Some("failed-code".into()),
            installation_id: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let browser = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
    let detail = std::str::from_utf8(&browser)?;
    let expected = crate::source::readiness::github_pending_step(
        &json!({"provider": "github", "githubConnected": false}),
        false,
        "",
    );
    assert!(detail.ends_with(expected.advice.trim()), "{detail}");
    assert_eq!(expected.step["action"], "link_own_github_identity");
    assert!(
        detail.contains("personal GitHub settings")
            && detail.contains("no personal-link MCP operation"),
        "{detail}"
    );
    assert!(
        !detail.contains("github/installations") && !detail.contains("KEEP-CODE"),
        "{detail}"
    );
    let event = fixture.event().await?;
    assert_eq!(event["data"]["detail"], detail);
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
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
async fn postgres_personal_callback_failure_for_org_admin_never_prescribes_installation()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_personal_admin", |pool| {
        personal_callback_failure(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; STUDIO_DEV_WEBHOOKS=loopback; real PostgreSQL"]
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
        "userCode",
        "verificationUri",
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
        while chrono::Utc::now().timestamp_micros() <= received_at.timestamp_micros() {
            tokio::task::yield_now().await;
        }
        fixture.release.notify_one();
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
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and loopback GitHub"]
async fn postgres_successful_browser_link_supersedes_failed_device_recovery() -> anyhow::Result<()> {
    browser_link_supersedes_terminal_device_recovery(
        "github::flows::tests::postgres_successful_browser_link_supersedes_failed_device_recovery",
        false,
    ).await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and loopback GitHub"]
async fn postgres_successful_browser_link_supersedes_expired_device_recovery() -> anyhow::Result<()> {
    browser_link_supersedes_terminal_device_recovery(
        "github::flows::tests::postgres_successful_browser_link_supersedes_expired_device_recovery",
        true,
    ).await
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
        anyhow::ensure!(status.success(), "browser-link regression child failed: {status}");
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
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Organization administrator'")
            .bind(Uuid::new_v4()).bind(org).bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Browser terminal','browser-terminal')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(member).execute(&pool).await?;
        // Organization administration does not grant project read permission.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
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
                    let guidance = read[field].to_string();
                    for forbidden in [
                        "github/installations", "link_own_github_identity",
                        "userCode", "verificationUri", "redirectUrl",
                    ] {
                        assert!(!guidance.contains(forbidden),
                            "Successful browser link must supersede {status}: {path}.{field}: {guidance}");
                    }
                }
                let guidance = read.to_string();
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
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let body = json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    });
    let origin = url::Url::parse(state.config.origin())?;
    let request = Request::post("/mcp")
        .header("host", &origin[url::Position::BeforeHost..url::Position::AfterPort])
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .body(Body::from(body.to_string()))?;
    let response = crate::system_mcp::router(state.clone()).with_state(state.clone())
        .oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    assert_eq!(status, StatusCode::OK, "MCP {name} {arguments}: {}", String::from_utf8_lossy(&bytes));
    let result: Value = serde_json::from_slice(&bytes)?;
    assert!(result.get("error").is_none(), "{result}");
    assert_ne!(result["result"]["isError"], true, "{result}");
    Ok(result["result"]["structuredContent"].clone())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and loopback GitHub"]
async fn postgres_viewer_source_preserves_own_waiting_authorization() -> anyhow::Result<()> {
    const CHILD: &str = "STUDIO_TEST_VIEWER_GITHUB_WAITING_CHILD";
    const TEST: &str = "github::flows::tests::postgres_viewer_source_preserves_own_waiting_authorization";
    if std::env::var_os(CHILD).is_none() {
        let status = tokio::process::Command::new(std::env::current_exe()?)
            .args(["--exact", TEST, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .status().await?;
        anyhow::ensure!(status.success(), "viewer authorization regression child failed: {status}");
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
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'")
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
