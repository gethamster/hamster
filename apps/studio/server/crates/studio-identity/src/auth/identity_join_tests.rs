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
pub(super) async fn ready_account(identity: &ZitadelClient, email: &str) -> anyhow::Result<String> {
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
            "existingAccount": true,
            "access": {"scope": "workspace", "role": "Contributor", "projects": []}});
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

/// The token of the join link inviting `subject` gave: the one in the result where the
/// instance sends no mail, otherwise the one it asked the identity service to mail.
async fn join_token(
    identity: &ZitadelClient,
    subject: &str,
    sent: &Value,
) -> anyhow::Result<String> {
    let Some(url) = sent["joinUrl"].as_str() else {
        return mailed_join_token(identity, subject).await;
    };
    let prefix = format!("{INSTANCE_ORIGIN}/#join={subject}:");
    Ok(url
        .strip_prefix(&prefix)
        .expect("a join link for the account")
        .to_owned())
}

/// Whether `user`'s membership of `org` is active.
async fn active_member(pool: &sqlx::PgPool, org: Uuid, user: Uuid) -> anyhow::Result<bool> {
    let active = "SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2";
    Ok(sqlx::query_scalar(active)
        .bind(org)
        .bind(user)
        .fetch_one(pool)
        .await?)
}

/// Who restored `user`'s membership of `org`, from the audit log, oldest first.
async fn restorations(pool: &sqlx::PgPool, org: Uuid, user: Uuid) -> anyhow::Result<Vec<Uuid>> {
    let restored = "SELECT actor_id FROM audit_events WHERE org_id=$1 \
        AND action='membership.status' AND data->>'userId'=$2 AND data->>'active'='true' \
        ORDER BY id";
    Ok(sqlx::query_scalar(restored)
        .bind(org)
        .bind(user.to_string())
        .fetch_all(pool)
        .await?)
}

/// A suspended member invited again joins with the new link and is active again, restored
/// once by the inviting administrator. An invitation from before the suspension, or from an
/// administrator who can no longer restore the member, leaves the suspension in place; an
/// active member accepting an invitation is left as they are.
async fn suspended_member_invited_again(test: &str, case: &str) -> anyhow::Result<()> {
    if private_invitation_child(test, case).await? {
        return Ok(());
    }
    studio_db::test_util::isolated("suspended_invited_again", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let invited = ready_account(&identity, ada).await?;
        let invite = || async {
            let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
            join_token(&identity, &invited, &sent).await
        };
        let joined = invite().await?;
        hold(&state, &invited, &joined).await?;
        assert_eq!(
            password_sign_in(&state, ada).await?.status(),
            StatusCode::OK
        );
        let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email=$1")
            .bind(ada)
            .fetch_one(&pool)
            .await?;

        // Ada's own private conversation does not keep the inviter from restoring her.
        let conversation = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'conversation',true,$3)")
            .bind(conversation).bind(org).bind(user).execute(&mut *tx).await?;
        state.authz.grant_owner_in_tx(&mut tx, org, conversation, user).await?;
        tx.commit().await?;

        // An invitation pending when the member is suspended restores nothing.
        let before = invite().await?;
        crate::authz::change_membership_as(&state, owner.user_id, org, user, false).await?;
        hold(&state, &invited, &before).await?;
        let refused = password_sign_in(&state, ada).await?;
        refusal(refused, StatusCode::FORBIDDEN, "access_denied").await?;
        assert!(!active_member(&pool, org, user).await?);
        assert_eq!(
            invitation_state(&pool, org, &invited, &before).await?,
            Some((true, false))
        );

        let after = invite().await?;
        hold(&state, &invited, &after).await?;
        let restored = password_sign_in(&state, ada).await?;
        let status = restored.status();
        let body = private_invitation_json(restored).await?;
        let pending = invitation_state(&pool, org, &invited, &after).await?;
        assert_eq!(status, StatusCode::OK, "{body}; invitation {pending:?}");
        assert!(active_member(&pool, org, user).await?);
        assert_eq!(pending, None);
        assert_eq!(restorations(&pool, org, user).await?, vec![owner.user_id]);

        // An active member accepting an invitation is not restored again.
        let active = invite().await?;
        hold(&state, &invited, &active).await?;
        assert_eq!(
            password_sign_in(&state, ada).await?.status(),
            StatusCode::OK
        );
        assert_eq!(restorations(&pool, org, user).await?, vec![owner.user_id]);

        // An inviter who can no longer restore the member restores nothing: here the
        // suspended member herself.
        crate::authz::change_membership_as(&state, owner.user_id, org, user, false).await?;
        let unauthorized = invite().await?;
        sqlx::query("UPDATE identity_invitations SET invited_by=$1 WHERE org_id=$2")
            .bind(user)
            .bind(org)
            .execute(&pool)
            .await?;
        hold(&state, &invited, &unauthorized).await?;
        let refused = password_sign_in(&state, ada).await?;
        refusal(refused, StatusCode::FORBIDDEN, "access_denied").await?;
        assert!(!active_member(&pool, org, user).await?);
        assert_eq!(restorations(&pool, org, user).await?, vec![owner.user_id]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_hosted_suspended_member_invited_again_joins() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_hosted_suspended_member_invited_again_joins";
    suspended_member_invited_again(TEST, "provisioned").await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_suspended_member_invited_again_joins() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_standalone_suspended_member_invited_again_joins";
    suspended_member_invited_again(TEST, "lifecycle").await
}

/// A log written to a temporary file for the rest of the calling thread's test.
fn capture_log() -> anyhow::Result<(tempfile::NamedTempFile, tracing::subscriber::DefaultGuard)> {
    let log = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log.reopen()?)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    Ok((log, guard))
}

/// The lines of `log` that record an invitation which did not restore its suspended member.
fn refused_restores(log: &tempfile::NamedTempFile) -> anyhow::Result<Vec<String>> {
    let captured = std::fs::read_to_string(log.path())?;
    let refused = captured
        .lines()
        .filter(|line| line.contains("Invitation did not restore a suspended member"))
        .map(str::to_owned);
    Ok(refused.collect())
}

/// A suspended member who is still active in another organization signs in there. An
/// invitation that did not readmit them stays pending: one from before the suspension, one
/// whose sender may not manage the organization, and one carrying the very time of the
/// suspension, as the migration that added these times writes for earlier rows.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_suspended_member_kept_out_keeps_the_invitation() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_suspended_member_kept_out_keeps_the_invitation";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    let (log, _capture) = capture_log()?;
    studio_db::test_util::isolated("suspended_kept_out", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let invited = ready_account(&identity, ada).await?;
        let invite = || async {
            let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
            let id: Uuid = serde_json::from_value(sent["invitationId"].clone())?;
            anyhow::Ok((id, join_token(&identity, &invited, &sent).await?))
        };
        let (_, joined) = invite().await?;
        hold(&state, &invited, &joined).await?;
        assert_eq!(
            password_sign_in(&state, ada).await?.status(),
            StatusCode::OK
        );
        let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email=$1")
            .bind(ada)
            .fetch_one(&pool)
            .await?;
        let elsewhere = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other','other')")
            .bind(elsewhere)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(elsewhere)
            .bind(user)
            .execute(&pool)
            .await?;

        let (state, invited, pool) = (&state, &invited, &pool);
        // Signs in carrying `token` and answers whether the invitation is still pending.
        let kept_out = |token: String| async move {
            hold(state, invited, &token).await?;
            let signed_in = password_sign_in(state, ada).await?;
            assert_eq!(signed_in.status(), StatusCode::OK, "active elsewhere");
            assert!(!active_member(pool, org, user).await?);
            let pending = invitation_state(pool, org, invited, &token).await?;
            anyhow::Ok(pending == Some((true, false)))
        };

        let (_, before) = invite().await?;
        crate::authz::change_membership_as(state, owner.user_id, org, user, false).await?;
        let before = kept_out(before).await?;

        let (unmanaged_id, unmanaged) = invite().await?;
        sqlx::query("UPDATE identity_invitations SET invited_by=$1 WHERE org_id=$2")
            .bind(user)
            .bind(org)
            .execute(pool)
            .await?;
        let unmanaged = kept_out(unmanaged).await?;

        let (_, same_time) = invite().await?;
        sqlx::query(
            "UPDATE identity_invitations i SET issued_at=m.suspended_at FROM memberships m \
             WHERE m.org_id=i.org_id AND m.user_id=$1 AND i.org_id=$2",
        )
        .bind(user)
        .bind(org)
        .execute(pool)
        .await?;
        let same_time = kept_out(same_time).await?;
        assert_eq!(
            [before, unmanaged, same_time],
            [true; 3],
            "still pending: before the suspension, unmanaged sender, same time"
        );
        assert!(restorations(pool, org, user).await?.is_empty());

        let refused = refused_restores(&log)?;
        assert_eq!(refused.len(), 1, "{refused:?}");
        let line = &refused[0];
        assert!(line.contains(&format!("organization={org}")), "{line}");
        assert!(
            line.contains(&format!("invitation={unmanaged_id}")),
            "{line}"
        );
        assert!(
            line.contains("sender may not manage the organization"),
            "{line}"
        );
        assert!(
            !line.contains(ada) && !line.contains(invited.as_str()),
            "{line}"
        );
        Ok(())
    })
    .await
}

/// A sender who manages the organization but may not pass on the suspended member's access
/// (here the owner grant of the member's own private thread) restores nothing: the member
/// stays suspended, the invitation pending, and the log names that reason.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_hosted_restore_needs_the_senders_delegation() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::join_tests::\
        postgres_hosted_restore_needs_the_senders_delegation";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    let (log, _capture) = capture_log()?;
    studio_db::test_util::isolated("restore_needs_delegation", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let ada = "ada@example.test";
        let invited = ready_account(&identity, ada).await?;
        let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        hold(
            &state,
            &invited,
            &join_token(&identity, &invited, &sent).await?,
        )
        .await?;
        assert_eq!(
            password_sign_in(&state, ada).await?.status(),
            StatusCode::OK
        );
        let user: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email=$1")
            .bind(ada)
            .fetch_one(&pool)
            .await?;
        let thread = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) \
             VALUES($1,$2,$2,'thread',true,$3)",
        )
        .bind(thread)
        .bind(org)
        .bind(user)
        .execute(&pool)
        .await?;
        let mut tx = pool.begin().await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, user)
            .await?;
        tx.commit().await?;
        crate::authz::change_membership_as(&state, owner.user_id, org, user, false).await?;

        let sent = tenant_invite(&state, org, &cookie, "Ada", ada).await?;
        let id: Uuid = serde_json::from_value(sent["invitationId"].clone())?;
        let token = join_token(&identity, &invited, &sent).await?;
        hold(&state, &invited, &token).await?;
        let refused = password_sign_in(&state, ada).await?;
        refusal(refused, StatusCode::FORBIDDEN, "access_denied").await?;
        assert!(!active_member(&pool, org, user).await?);
        assert_eq!(
            invitation_state(&pool, org, &invited, &token).await?,
            Some((true, false))
        );
        assert!(restorations(&pool, org, user).await?.is_empty());

        let refused = refused_restores(&log)?;
        assert_eq!(refused.len(), 1, "{refused:?}");
        let line = &refused[0];
        assert!(line.contains(&format!("organization={org}")), "{line}");
        assert!(line.contains(&format!("invitation={id}")), "{line}");
        assert!(
            line.contains("sender may not pass on the member's access"),
            "{line}"
        );
        Ok(())
    })
    .await
}
