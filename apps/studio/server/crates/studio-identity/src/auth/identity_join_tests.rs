//! An emailed invitation to an address whose account can already sign in: only a sign-in as
//! that account, carrying the code mailed to the address, admits it.
use super::*;

/// Assert that the identity service was asked to mail `subject` a join code linked on this
/// instance, and that no call asked it to return the code to Studio.
pub(super) async fn assert_join_code_mailed(
    identity: &ZitadelClient,
    subject: &str,
) -> anyhow::Result<()> {
    let calls = fixture_calls(identity).await?;
    let sends = calls_ending(&calls, &format!("/v2/users/{subject}/email/send"));
    assert!(!sends.is_empty(), "no join code mailed: {calls:?}");
    let link = format!("{INSTANCE_ORIGIN}/#join={{{{.UserID}}}}:{{{{.Code}}}}");
    for send in sends {
        assert_eq!(send["body"], json!({"sendCode": {"urlTemplate": link}}));
    }
    Ok(())
}

pub(super) async fn hold_response(
    state: &AppState,
    subject: &str,
    code: &str,
) -> anyhow::Result<Response> {
    let body = json!({"subject": subject, "code": code, "loginToken": PRIVATE_INVITATION_BINDING});
    private_invitation_request(state, "POST", "/auth/join", None, body).await
}

/// Hold a join code for this browser's next sign-in, as the join page does.
pub(super) async fn hold(state: &AppState, subject: &str, code: &str) -> anyhow::Result<()> {
    let held = hold_response(state, subject, code).await?;
    assert_eq!(held.status(), StatusCode::OK);
    Ok(())
}

pub(super) async fn password_sign_in(state: &AppState, email: &str) -> anyhow::Result<Response> {
    let body = json!({
        "loginName": email, "password": "fixture-current-password",
        "loginToken": PRIVATE_INVITATION_BINDING,
    });
    private_invitation_request(state, "POST", "/auth/password", None, body).await
}

/// Whether the Studio user with `email` is a member of `org`.
pub(super) async fn member(pool: &sqlx::PgPool, org: Uuid, email: &str) -> anyhow::Result<bool> {
    let member = "SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id \
        WHERE m.org_id=$1 AND u.email=$2)";
    Ok(sqlx::query_scalar(member)
        .bind(org)
        .bind(email)
        .fetch_one(pool)
        .await?)
}

/// A password account in the identity service, as open sign-up or an earlier install makes.
async fn ready_account(identity: &ZitadelClient, email: &str) -> anyhow::Result<String> {
    let person = json!({"email": {"email": email}, "profile": {"givenName": email},
        "password": {"password": "fixture-current-password"}});
    let created = identity
        .request(HttpMethod::POST, "/v2/users/human", Some(person))
        .await?;
    Ok(created["userId"].as_str().unwrap().to_owned())
}

/// The invitation's `(proof_required, proof_failures, revoked)`.
async fn invitation_state(
    pool: &sqlx::PgPool,
    org: Uuid,
    subject: &str,
) -> anyhow::Result<Option<(bool, i64, bool)>> {
    let row = "SELECT proof_required,proof_failures,revoked_at IS NOT NULL \
        FROM identity_invitations WHERE org_id=$1 AND subject=$2";
    Ok(sqlx::query_as(row)
        .bind(org)
        .bind(subject)
        .fetch_optional(pool)
        .await?)
}

/// The fixture's current email code for `subject`: what its mailbox received, if unspent.
async fn mailbox_code(identity: &ZitadelClient, subject: &str) -> anyhow::Result<Value> {
    let users = identity
        .request(HttpMethod::POST, "/v2/users", Some(json!({})))
        .await?;
    let user = users["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["id"] == subject)
        .unwrap();
    Ok(user["emailCode"].clone())
}

async fn refusal(response: Response, status: StatusCode, code: &str) -> anyhow::Result<()> {
    assert_eq!(response.status(), status);
    let body = private_invitation_json(response).await?;
    assert_eq!(body["code"], code, "{body}");
    Ok(())
}

/// The invited account joins by signing in with the mailed code. A plain sign-in, another
/// account carrying the code, and a wrong code admit nobody.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_join_admits_only_the_invited_account_with_the_mailed_code() -> anyhow::Result<()>
{
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_join_admits_only_the_invited_account_with_the_mailed_code";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("join_admits_invited_account", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let eve = "eve@example.test";
        let invited = ready_account(&identity, ada).await?;
        ready_account(&identity, eve).await?;

        let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        let id: Uuid = serde_json::from_value(sent["invitationId"].clone())?;
        let expected = json!({"invitationId": id, "sent": true, "email": ada,
            "existingAccount": true});
        assert_eq!(sent, expected);
        assert_join_code_mailed(&identity, &invited).await?;
        let hours = hours_left(&pool, id).await?;
        assert!((0.9..=1.0).contains(&hours), "the code's hour: {hours}");
        let path = format!("/api/v1/identity/{org}");
        let overview =
            private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        let overview = private_invitation_json(overview).await?;
        assert_eq!(overview["invitations"][0]["existingAccount"], true);

        let plain = password_sign_in(&state, ada).await?;
        refusal(plain, StatusCode::FORBIDDEN, "access_denied").await?;
        assert!(!member(&pool, org, ada).await?);

        hold(&state, &invited, FIXTURE_MAILED_EMAIL_CODE).await?;
        let other = password_sign_in(&state, eve).await?;
        refusal(other, StatusCode::FORBIDDEN, "invitation_other_account").await?;
        assert!(!member(&pool, org, eve).await?);
        assert_eq!(
            mailbox_code(&identity, &invited).await?,
            FIXTURE_MAILED_EMAIL_CODE,
            "another account spends nothing"
        );
        assert_eq!(
            invitation_state(&pool, org, &invited).await?,
            Some((true, 0, false))
        );

        hold(&state, &invited, "WRONG1").await?;
        let wrong = password_sign_in(&state, ada).await?;
        refusal(wrong, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        assert!(!member(&pool, org, ada).await?);
        assert_eq!(
            invitation_state(&pool, org, &invited).await?,
            Some((true, 1, false))
        );

        hold(&state, &invited, FIXTURE_MAILED_EMAIL_CODE).await?;
        let joined = password_sign_in(&state, ada).await?;
        assert_eq!(joined.status(), StatusCode::OK);
        assert!(member(&pool, org, ada).await?);
        assert_eq!(invitation_state(&pool, org, &invited).await?, None);
        let grants = "SELECT count(*) FROM authz_grants g JOIN users u ON u.id=g.subject_id \
            WHERE g.org_id=$1 AND u.email=$2";
        let grants: i64 = sqlx::query_scalar(grants)
            .bind(org)
            .bind(ada)
            .fetch_one(&pool)
            .await?;
        assert!(grants > 0, "the invited member's roles");
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_join_requests")
            .fetch_one(&pool)
            .await?;
        assert_eq!(held, 0, "a sign-in takes the held code");
        Ok(())
    })
    .await
}

/// A join code admits nobody once it expired, once the account moved to another address, or
/// once the invitation took too many wrong codes. An earlier invitation by Account ID that is
/// renewed by email needs the code as well.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_join_code_dies_expired_moved_or_guessed() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_join_code_dies_expired_moved_or_guessed";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("join_code_dies", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let invited = ready_account(&identity, ada).await?;

        // An invitation by Account ID admits at a plain sign-in. Renewed by email, it no
        // longer does.
        let path = format!("/api/v1/identity/{org}/invitations");
        let by_id = json!({"name": "Ada", "subject": invited});
        let by_id = private_invitation_request(&state, "POST", &path, Some(&cookie), by_id).await?;
        assert_eq!(by_id.status(), StatusCode::OK);
        tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        assert_eq!(
            invitation_state(&pool, org, &invited).await?,
            Some((true, 0, false))
        );
        let plain = password_sign_in(&state, ada).await?;
        refusal(plain, StatusCode::FORBIDDEN, "access_denied").await?;

        identity
            .request(
                HttpMethod::POST,
                "/fixture/expire-email-codes",
                Some(json!({})),
            )
            .await?;
        hold(&state, &invited, FIXTURE_MAILED_EMAIL_CODE).await?;
        let expired = password_sign_in(&state, ada).await?;
        refusal(expired, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;

        // Inviting again mails a fresh code and clears the count.
        tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        assert_eq!(
            invitation_state(&pool, org, &invited).await?,
            Some((true, 0, false))
        );
        let moved = json!({"userId": invited, "email": "elsewhere@example.test"});
        identity
            .request(HttpMethod::POST, "/fixture/change-email", Some(moved))
            .await?;
        hold(&state, &invited, FIXTURE_MAILED_EMAIL_CODE).await?;
        let moved = password_sign_in(&state, ada).await?;
        refusal(moved, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        let back = json!({"userId": invited, "email": ada});
        identity
            .request(HttpMethod::POST, "/fixture/change-email", Some(back))
            .await?;
        assert!(!member(&pool, org, ada).await?);

        tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        for attempt in 1..=join::JOIN_ATTEMPTS {
            hold(&state, &invited, &format!("WRONG{attempt}")).await?;
            let wrong = password_sign_in(&state, ada).await?;
            refusal(wrong, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        }
        let ended = invitation_state(&pool, org, &invited).await?;
        assert_eq!(ended, Some((true, join::JOIN_ATTEMPTS, true)));
        let dead = hold_response(&state, &invited, FIXTURE_MAILED_EMAIL_CODE).await?;
        refusal(dead, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        assert!(!member(&pool, org, ada).await?);
        Ok(())
    })
    .await
}
