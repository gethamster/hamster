//! An emailed invitation to an address whose account can already sign in: only a sign-in as
//! that account, carrying the join token mailed to the address, admits it.
use super::*;

/// The join link Studio asked the identity service to mail `subject` last, from the fixture's
/// call log. It asserts the link is on this instance and that no call asked the identity
/// service to return a code to Studio. Returns the link's token.
pub(super) async fn mailed_join_token(
    identity: &ZitadelClient,
    subject: &str,
) -> anyhow::Result<String> {
    let calls = fixture_calls(identity).await?;
    // Not the verification message, which signup uses and which carries a code.
    let verification = calls_ending(&calls, &format!("/v2/users/{subject}/email/send"));
    assert!(verification.is_empty(), "{verification:?}");
    let written = calls_ending(&calls, "/text/message/passwordless_registration/en");
    let text = written
        .iter()
        .find(|call| call["method"] == "PUT")
        .expect("the invitation text is written");
    assert!(
        text["body"]["subject"]
            .as_str()
            .unwrap()
            .contains("invited to join a workspace")
    );
    assert_eq!(text["body"]["buttonText"], "Join");
    assert!(!text["body"].to_string().contains("{{.Code}}"));
    assert!(calls_ending(&calls, "/text/message/verifyemail/en").is_empty());
    let sends = calls_ending(
        &calls,
        &format!("/v2/users/{subject}/passkeys/registration_link"),
    );
    let last = sends.last().expect("no join link mailed");
    assert!(last["body"].get("returnCode").is_none(), "{last}");
    let template = last["body"]["sendLink"]["urlTemplate"]
        .as_str()
        .expect("a mailed link");
    let prefix = format!("{INSTANCE_ORIGIN}/#join={{{{.UserID}}}}:");
    let token = template
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("a join link on this instance: {template}"));
    assert_eq!(token.len(), 43, "a 256-bit token: {template}");
    Ok(token.to_owned())
}

pub(super) async fn hold_response(
    state: &AppState,
    subject: &str,
    token: &str,
) -> anyhow::Result<Response> {
    let body = json!({"subject": subject, "code": token, "loginToken": PRIVATE_INVITATION_BINDING});
    private_invitation_request(state, "POST", "/auth/join", None, body).await
}

/// Hold a join token for this browser's next sign-in, as the join page does.
pub(super) async fn hold(state: &AppState, subject: &str, token: &str) -> anyhow::Result<()> {
    let held = hold_response(state, subject, token).await?;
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

/// The invitation's `(proof_required, revoked)`, and whether it keeps the token in plain text.
async fn invitation_state(
    pool: &sqlx::PgPool,
    org: Uuid,
    subject: &str,
    token: &str,
) -> anyhow::Result<Option<(bool, bool)>> {
    let row = "SELECT proof_required,revoked_at IS NOT NULL,join_token_hash,email \
        FROM identity_invitations WHERE org_id=$1 AND subject=$2";
    let row: Option<(bool, bool, Option<String>, Option<String>)> = sqlx::query_as(row)
        .bind(org)
        .bind(subject)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|(proof, revoked, token_hash, _)| {
        if proof {
            assert_eq!(
                token_hash.as_deref(),
                Some(hash(token).as_str()),
                "only the hash"
            );
        }
        (proof, revoked)
    }))
}

async fn refusal(response: Response, status: StatusCode, code: &str) -> anyhow::Result<()> {
    assert_eq!(response.status(), status);
    let body = private_invitation_json(response).await?;
    assert_eq!(body["code"], code, "{body}");
    Ok(())
}

/// The invited account joins by signing in with the mailed link. A plain sign-in, another
/// account carrying the link, and a wrong token admit nobody; the link admits once.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_join_admits_only_the_invited_account_with_the_mailed_link() -> anyhow::Result<()>
{
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_join_admits_only_the_invited_account_with_the_mailed_link";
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
        let token = mailed_join_token(&identity, &invited).await?;
        let hours = hours_left(&pool, id).await?;
        assert!((167.9..=168.0).contains(&hours), "seven days: {hours}");
        let path = format!("/api/v1/identity/{org}");
        let overview =
            private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        let overview = private_invitation_json(overview).await?;
        assert_eq!(overview["invitations"][0]["existingAccount"], true);
        assert_eq!(
            invitation_state(&pool, org, &invited, &token).await?,
            Some((true, false))
        );

        // An address match alone admits nobody.
        let plain = password_sign_in(&state, ada).await?;
        refusal(plain, StatusCode::FORBIDDEN, "access_denied").await?;
        assert!(!member(&pool, org, ada).await?);

        // A wrong or guessed token is refused before any sign-in, and so is the right token
        // under another account's user ID.
        let guessed = hold_response(&state, &invited, "GUESSED").await?;
        refusal(guessed, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        let elsewhere = hold_response(&state, "someone-else", &token).await?;
        refusal(elsewhere, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;

        // The link opened, then another account signs in: refused, the invitation stays.
        hold(&state, &invited, &token).await?;
        let other = password_sign_in(&state, eve).await?;
        refusal(other, StatusCode::FORBIDDEN, "invitation_other_account").await?;
        assert!(!member(&pool, org, eve).await?);
        assert_eq!(
            invitation_state(&pool, org, &invited, &token).await?,
            Some((true, false))
        );

        hold(&state, &invited, &token).await?;
        let joined = password_sign_in(&state, ada).await?;
        assert_eq!(joined.status(), StatusCode::OK);
        assert!(member(&pool, org, ada).await?);
        assert_eq!(invitation_state(&pool, org, &invited, &token).await?, None);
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
        assert_eq!(held, 0, "a sign-in takes the held token");

        // Single use: the spent link is dead.
        let spent = hold_response(&state, &invited, &token).await?;
        refusal(spent, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        Ok(())
    })
    .await
}

/// A join link admits nobody once its invitation is revoked or renewed, and a token minted
/// for one organization's invitation admits only that one.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_join_link_dies_revoked_or_renewed_and_stays_in_its_organization()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_join_link_dies_revoked_or_renewed_and_stays_in_its_organization";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("join_link_dies", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let invited = ready_account(&identity, ada).await?;

        let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        let id: Uuid = serde_json::from_value(sent["invitationId"].clone())?;
        let first = mailed_join_token(&identity, &invited).await?;
        let plain = password_sign_in(&state, ada).await?;
        refusal(plain, StatusCode::FORBIDDEN, "access_denied").await?;

        // Inviting again mints a new link; the earlier one is dead, even if held before.
        hold(&state, &invited, &first).await?;
        tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        let second = mailed_join_token(&identity, &invited).await?;
        assert_ne!(first, second);
        let renewed = password_sign_in(&state, ada).await?;
        refusal(renewed, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        let renewed = hold_response(&state, &invited, &first).await?;
        refusal(renewed, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;

        // A token of another organization's invitation of the same account admits only there.
        let other_org = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other','other')")
            .bind(other_org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)",
        )
        .bind(other_org)
        .bind(owner.user_id)
        .execute(&pool)
        .await?;
        // Every organization holds the default roles an invitation grants.
        crate::authz::converge_tier_roles(pool.clone()).await;
        let other_token = "other-organization-token";
        let other = "INSERT INTO identity_invitations(id,org_id,issuer,subject,invited_by,\
            expires_at,proof_required,email,join_token_hash) \
            VALUES($1,$2,$3,$4,$5,now()+interval '1 day',true,$6,$7)";
        sqlx::query(other)
            .bind(Uuid::new_v4())
            .bind(other_org)
            .bind(&identity.config.issuer)
            .bind(&invited)
            .bind(owner.user_id)
            .bind(ada)
            .bind(hash(other_token))
            .execute(&pool)
            .await?;
        hold(&state, &invited, other_token).await?;
        let joined = password_sign_in(&state, ada).await?;
        assert_eq!(joined.status(), StatusCode::OK);
        assert!(member(&pool, other_org, ada).await?);
        assert!(
            !member(&pool, org, ada).await?,
            "the other link admits only its own"
        );
        assert_eq!(
            invitation_state(&pool, org, &invited, &second).await?,
            Some((true, false))
        );

        // Revoked, the current link is dead.
        super::super::identity_admin::revoke_invitation_as(&state, owner.user_id, org, id).await?;
        let revoked = hold_response(&state, &invited, &second).await?;
        refusal(revoked, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        assert!(!member(&pool, org, ada).await?);
        Ok(())
    })
    .await
}

/// A link held before its invitation is revoked admits nobody at the sign-in that follows.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_join_link_held_then_revoked_admits_nobody() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_join_link_held_then_revoked_admits_nobody";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("join_link_held_revoked", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let invited = ready_account(&identity, ada).await?;
        let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        let id: Uuid = serde_json::from_value(sent["invitationId"].clone())?;
        let token = mailed_join_token(&identity, &invited).await?;
        hold(&state, &invited, &token).await?;
        super::super::identity_admin::revoke_invitation_as(&state, owner.user_id, org, id).await?;
        let revoked = password_sign_in(&state, ada).await?;
        refusal(revoked, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        assert!(!member(&pool, org, ada).await?);
        Ok(())
    })
    .await
}

/// Where the instance sends no email, inviting an address whose account can already sign in
/// returns its join link once, to the inviting administrator, and asks the identity service to
/// mail nothing. The link admits only that account, once; inviting again gives a new link and
/// the earlier one dies. A plain sign-in admits nobody.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_unmailed_join_link_admits_only_the_invited_account_once() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_unmailed_join_link_admits_only_the_invited_account_once";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("unmailed_join_link", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let eve = "eve@example.test";
        let invited = ready_account(&identity, ada).await?;
        ready_account(&identity, eve).await?;
        let invite = || async {
            let (overview, response) = invitation_outcome(&state, org, &cookie, ada).await?;
            assert_eq!(overview["capabilities"]["emailInvitations"], false);
            assert_eq!(response.status(), StatusCode::OK);
            let result = private_invitation_json(response).await?;
            let prefix = format!("{INSTANCE_ORIGIN}/#join={invited}:");
            let token = result["joinUrl"]
                .as_str()
                .and_then(|url| url.strip_prefix(&prefix))
                .unwrap_or_else(|| panic!("a join link for the invited account: {result}"))
                .to_owned();
            assert_eq!(token.len(), 43, "a 256-bit token: {result}");
            assert_eq!(result["sent"], false, "{result}");
            assert_eq!(result["existingAccount"], true, "{result}");
            assert_eq!(result["email"], ada, "{result}");
            anyhow::Ok((result["invitationId"].clone(), token))
        };

        let (id, first) = invite().await?;
        let calls = fixture_calls(&identity).await?;
        let mailed = calls_ending(&calls, &format!("/{invited}/passkeys/registration_link"));
        assert!(mailed.is_empty(), "no mail is asked for: {mailed:?}");
        assert!(calls_ending(&calls, "/invite_code").is_empty(), "{calls:?}");
        let id: Uuid = serde_json::from_value(id)?;
        let hours = hours_left(&pool, id).await?;
        assert!((167.9..=168.0).contains(&hours), "seven days: {hours}");
        assert_eq!(
            invitation_state(&pool, org, &invited, &first).await?,
            Some((true, false))
        );

        // An address match alone admits nobody.
        let plain = password_sign_in(&state, ada).await?;
        refusal(plain, StatusCode::FORBIDDEN, "access_denied").await?;
        // Another account carrying the link is refused; the invitation stays.
        hold(&state, &invited, &first).await?;
        let other = password_sign_in(&state, eve).await?;
        refusal(other, StatusCode::FORBIDDEN, "invitation_other_account").await?;
        assert!(!member(&pool, org, eve).await?);

        // Inviting again renews the same invitation with a new link; the first one is dead.
        let (renewed, second) = invite().await?;
        assert_eq!(renewed, json!(id));
        assert_ne!(first, second);
        let dead = hold_response(&state, &invited, &first).await?;
        refusal(dead, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;

        hold(&state, &invited, &second).await?;
        let joined = password_sign_in(&state, ada).await?;
        assert_eq!(joined.status(), StatusCode::OK);
        assert!(member(&pool, org, ada).await?);
        assert_eq!(invitation_state(&pool, org, &invited, &second).await?, None);
        let spent = hold_response(&state, &invited, &second).await?;
        refusal(spent, StatusCode::BAD_REQUEST, "invitation_link_dead").await?;
        Ok(())
    })
    .await
}
