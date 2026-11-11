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
}

impl Drop for NotificationFixture {
    fn drop(&mut self) {
        super::super::device::set_progress_for_test(self.org, self.member, None);
        self.server.abort();
    }
}

impl NotificationFixture {
    async fn new(pool: PgPool) -> anyhow::Result<Self> {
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
        let router = Router::new().route(
            "/hook",
            post(move |Json(body): Json<Value>| {
                let sender = sender.clone();
                async move {
                    sender.send(body).expect("notification receiver");
                    StatusCode::OK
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
        })
    }

    fn waiting(&self) {
        super::super::device::set_progress_with_authorization_for_test(
            self.org,
            self.member,
            Some(super::super::device::Progress::Waiting),
            "KEEP-CODE",
            "https://github.com/login/device",
        );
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
        fixture.waiting();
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
            detail.contains("KEEP-CODE") && detail.contains("https://github.com/login/device"),
            "{detail}"
        );
        assert!(
            detail.contains("browser step failed") && detail.contains("still valid"),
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
        fixture.waiting();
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
                super::super::device::authorization(fixture.org, fixture.member)
                    .map(|value| value.0),
                Some(super::super::device::Progress::Waiting),
            );
        }
        Ok(())
    })
    .await
}

async fn terminal_device_notification(pool: PgPool, expired: bool) -> anyhow::Result<()> {
    let mut fixture = NotificationFixture::new(pool).await?;
    fixture.waiting();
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
        fixture.waiting();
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
            assert!(detail.contains("Read source"), "{detail}");
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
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
        fixture.waiting();
        super::super::device::set_progress_for_test(
            elsewhere.org,
            fixture.member,
            Some(super::super::device::Progress::Waiting),
        );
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
        super::super::device::set_progress_for_test(elsewhere.org, fixture.member, None);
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
                fixture.waiting();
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
                    detail.contains("KEEP-CODE") && detail.contains("still valid"),
                    "{detail}"
                );
            } else {
                assert!(detail.contains("personal GitHub settings"), "{detail}");
            }
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        Ok(())
    })
    .await
}
