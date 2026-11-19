use super::*;

const OWNER_EMAIL: &str = "owner@example.test";
const FIRST_BROWSER: &str = PRIVATE_INVITATION_BINDING;
const OTHER_BROWSER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const FIRST_APPROVAL: &str = "/oauth/authorize?client_id=first&state=first";
const OTHER_APPROVAL: &str = "/oauth/authorize?client_id=other&state=other";
const LIVE_FOR: i32 = 600;

async fn post_recovery(
    state: &AppState,
    path: &str,
    binding: &str,
    body: Value,
) -> anyhow::Result<Response> {
    use tower::ServiceExt;

    let login_cookie = cookie_name(state, "login");
    let request = axum::http::Request::post(path)
        .header(header::ORIGIN, &state.config.public_origin)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("{login_cookie}={binding}"))
        .body(axum::body::Body::from(body.to_string()))?;

    Ok(router().with_state(state.clone()).oneshot(request).await?)
}

async fn request_mail(state: &AppState, binding: &str) -> anyhow::Result<()> {
    let response = post_recovery(
        state,
        "/auth/recovery/start",
        binding,
        json!({"loginName": OWNER_EMAIL, "loginToken": binding}),
    )
    .await?;
    assert_eq!(response.status(), StatusCode::OK);
    Ok(())
}

async fn submit_reset(state: &AppState, owner: Uuid, binding: &str) -> anyhow::Result<Response> {
    let subject: String =
        sqlx::query_scalar("SELECT subject FROM external_identities WHERE user_id=$1")
            .bind(owner)
            .fetch_one(&state.pool)
            .await?;
    let body = json!({
        "subject": subject, "code": "fixture-reset-code", "password": "fixture-current-password",
        "loginToken": binding,
    });

    post_recovery(state, "/auth/recovery/finish", binding, body).await
}

async fn reset_as_owner(state: &AppState, owner: Uuid, binding: &str) -> anyhow::Result<Value> {
    let response = submit_reset(state, owner, binding).await?;
    assert_eq!(response.status(), StatusCode::OK);
    private_invitation_cookie(state, &response);
    let result = private_invitation_json(response).await?;
    assert_eq!(result["userId"], json!(owner));
    Ok(result["redirectUrl"].clone())
}

async fn open_approval(
    state: &AppState,
    binding: &str,
    path: &str,
    seconds_left: i32,
) -> anyhow::Result<()> {
    let insert = concat!(
        "INSERT INTO browser_logins ",
        "(state_hash, binding_hash, nonce, verifier, expires_at, return_path) ",
        "VALUES ($1, $2, 'nonce', 'verifier', now() + $3 * interval '1 second', $4)",
    );

    sqlx::query(insert)
        .bind(hash(&random()?))
        .bind(hash(binding))
        .bind(seconds_left)
        .bind(path)
        .execute(&state.pool)
        .await?;
    Ok(())
}

async fn pending_in(state: &AppState, binding: &str) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM browser_logins WHERE binding_hash=$1)")
            .bind(hash(binding))
            .fetch_one(&state.pool)
            .await?,
    )
}

async fn recovery_child(test: &str, case: &str) -> anyhow::Result<bool> {
    let module = module_path!().trim_start_matches("studio_identity::");
    private_invitation_child(&format!("{module}::{test}"), case).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_reset_approval_once() -> anyhow::Result<()> {
    if recovery_child("postgres_reset_approval_once", "standalone_mail").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("recovery_browser_return", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, _, _) = instance_owner(&state, &identity).await?;

        open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;
        request_mail(&state, FIRST_BROWSER).await?;
        let destination = reset_as_owner(&state, owner.user_id, FIRST_BROWSER).await?;
        assert_eq!(
            destination, FIRST_APPROVAL,
            "same browser returns to consent"
        );
        assert!(!pending_in(&state, FIRST_BROWSER).await?);

        for (expired, reason) in [
            (false, "used binding does not resume again"),
            (true, "expired binding lands at home"),
        ] {
            if expired {
                open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, -1).await?;
            }
            request_mail(&state, FIRST_BROWSER).await?;
            let destination = reset_as_owner(&state, owner.user_id, FIRST_BROWSER).await?;
            assert_eq!(destination, Value::Null, "{reason}");
        }

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn outage_keeps_approval_for_retry() -> anyhow::Result<()> {
    if recovery_child("outage_keeps_approval_for_retry", "standalone_mail").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("reset_outage_approval", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, _, _) = instance_owner(&state, &identity).await?;
        open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;
        request_mail(&state, FIRST_BROWSER).await?;

        identity
            .request(
                HttpMethod::POST,
                "/fixture/login-policy",
                Some(json!({"status": 503})),
            )
            .await?;
        let failed = submit_reset(&state, owner.user_id, FIRST_BROWSER).await?;
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!failed.headers().contains_key(header::SET_COOKIE));
        assert!(
            pending_in(&state, FIRST_BROWSER).await?,
            "approval survives outage"
        );

        identity
            .request(
                HttpMethod::POST,
                "/fixture/login-policy",
                Some(json!({"status": 200})),
            )
            .await?;
        request_mail(&state, FIRST_BROWSER).await?;
        let destination = reset_as_owner(&state, owner.user_id, FIRST_BROWSER).await?;
        assert_eq!(destination, FIRST_APPROVAL);
        assert!(!pending_in(&state, FIRST_BROWSER).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn reset_rejects_attackers_consent() -> anyhow::Result<()> {
    if recovery_child("reset_rejects_attackers_consent", "standalone_mail").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("recovery_cross_browser", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, _, _) = instance_owner(&state, &identity).await?;
        open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;

        for (expected, reason) in [
            (None, "mail alone returns the recipient home"),
            (
                Some(OTHER_APPROVAL),
                "recipient only resumes their own approval",
            ),
        ] {
            if let Some(path) = expected {
                open_approval(&state, OTHER_BROWSER, path, LIVE_FOR).await?;
            }
            request_mail(&state, FIRST_BROWSER).await?;
            let destination = reset_as_owner(&state, owner.user_id, OTHER_BROWSER).await?;
            assert_eq!(destination, json!(expected), "{reason}");
            assert!(!pending_in(&state, OTHER_BROWSER).await?);
            assert!(pending_in(&state, FIRST_BROWSER).await?);
        }

        let connections: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_connections")
            .fetch_one(&state.pool)
            .await?;
        assert_eq!(connections, 0, "returning to consent grants nothing");
        Ok(())
    })
    .await
}

/// Finishes a recovery or invitation in the browser holding `binding`, as its own page does.
async fn complete_in(state: &AppState, binding: &str, mut body: Value) -> anyhow::Result<Value> {
    body["loginToken"] = json!(binding);
    let response = post_recovery(state, "/auth/recovery/finish", binding, body).await?;
    assert_eq!(response.status(), StatusCode::OK);
    private_invitation_cookie(state, &response);
    Ok(private_invitation_json(response).await?["redirectUrl"].clone())
}

/// A private invitation, whatever shape its `emailCode` arrives in, returns the browser that
/// opened an approval to it; finished in another browser it lands at home and leaves that
/// approval for its own browser.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn private_invite_resumes_approval() -> anyhow::Result<()> {
    if recovery_child("private_invite_resumes_approval", "lifecycle").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("private_invite_destination", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let shapes = [Some(json!("fixture-email-code")), Some(Value::Null), None];

        for email_code in shapes {
            open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;
            for (binding, expected) in
                [(OTHER_BROWSER, None), (FIRST_BROWSER, Some(FIRST_APPROVAL))]
            {
                let address = format!("invite-{}@example.test", Uuid::new_v4().simple());
                let payload = private_invitation_link(&state, org, &cookie, &address).await?;
                let mut body = json!({
                    "subject": payload["subject"], "code": payload["code"],
                    "password": "fixture-current-password",
                });
                if let (Some(code), Some(fields)) = (&email_code, body.as_object_mut()) {
                    fields.insert("emailCode".into(), code.clone());
                }

                let destination = complete_in(&state, binding, body).await?;
                assert_eq!(destination, json!(expected), "{email_code:?} in {binding}");
                assert_eq!(pending_in(&state, FIRST_BROWSER).await?, expected.is_none());
            }
        }
        Ok(())
    })
    .await
}

/// An emailed invitation's first password returns the browser that opened an approval to it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn emailed_invite_resumes_approval() -> anyhow::Result<()> {
    if recovery_child("emailed_invite_resumes_approval", "provisioned").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("emailed_invite_destination", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;

        for (binding, expected) in [(OTHER_BROWSER, None), (FIRST_BROWSER, Some(FIRST_APPROVAL))] {
            let email = format!("invite-{}@example.test", Uuid::new_v4().simple());
            tenant_invite(&state, org, &cookie, "Invited teammate", &email).await?;
            let subject = identity.find_by_email(&email).await?.unwrap();
            let body = json!({
                "subject": subject, "code": "fixture-invite-code", "invite": true,
                "password": "fixture-current-password",
            });

            let destination = complete_in(&state, binding, body).await?;
            assert_eq!(destination, json!(expected), "{binding}");
            assert_eq!(pending_in(&state, FIRST_BROWSER).await?, expected.is_none());
        }
        Ok(())
    })
    .await
}

/// A reset that carries an `emailCode` key resumes as one without it does.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn reset_shapes_resume_alike() -> anyhow::Result<()> {
    if recovery_child("reset_shapes_resume_alike", "standalone_mail").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("reset_request_shape", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, _, _) = instance_owner(&state, &identity).await?;
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM external_identities WHERE user_id=$1")
                .bind(owner.user_id)
                .fetch_one(&state.pool)
                .await?;

        for email_code in [None, Some(Value::Null)] {
            open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;
            request_mail(&state, FIRST_BROWSER).await?;
            let mut body = json!({
                "subject": subject, "code": "fixture-reset-code",
                "password": "fixture-current-password",
            });
            if let Some(code) = &email_code {
                body["emailCode"] = code.clone();
            }

            let destination = complete_in(&state, FIRST_BROWSER, body).await?;
            assert_eq!(destination, FIRST_APPROVAL, "{email_code:?}");
            assert!(!pending_in(&state, FIRST_BROWSER).await?);
        }
        Ok(())
    })
    .await
}

/// A reset that needs the second factor spends the approval when its continuation is
/// recorded, and the second factor returns to it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn second_factor_returns_to_approval() -> anyhow::Result<()> {
    if recovery_child("second_factor_returns_to_approval", "standalone_mail").await? {
        return Ok(());
    }

    studio_db::test_util::isolated("second_factor_approval", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, _, _) = instance_owner(&state, &identity).await?;
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM external_identities WHERE user_id=$1")
                .bind(owner.user_id)
                .fetch_one(&state.pool)
                .await?;
        let factor = json!({"userId": subject, "factor": "totp"});
        identity
            .request(HttpMethod::POST, "/fixture/factor", Some(factor))
            .await?;
        open_approval(&state, FIRST_BROWSER, FIRST_APPROVAL, LIVE_FOR).await?;
        request_mail(&state, FIRST_BROWSER).await?;

        let reset = submit_reset(&state, owner.user_id, FIRST_BROWSER).await?;
        assert_eq!(reset.status(), StatusCode::ACCEPTED);
        let verification = private_invitation_json(reset).await?;
        assert_eq!(verification["returnPath"], FIRST_APPROVAL);
        assert!(!pending_in(&state, FIRST_BROWSER).await?);

        let body = json!({
            "flowId": verification["flowId"], "code": "123456", "loginToken": FIRST_BROWSER,
        });
        let finished = post_recovery(&state, "/auth/mfa/finish", FIRST_BROWSER, body).await?;
        assert_eq!(finished.status(), StatusCode::OK);
        private_invitation_cookie(&state, &finished);
        let finished = private_invitation_json(finished).await?;
        assert_eq!(finished["redirectUrl"], FIRST_APPROVAL);
        Ok(())
    })
    .await
}
