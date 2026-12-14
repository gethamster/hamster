//! An invitation carries its project access (decision "An invite carries its project access,
//! applied when the person accepts"): a project invitation admits its person to those
//! projects only, at no moment to anything else, and a workspace invitation behaves as before.
use super::join_tests::{hold, mailed_join_token, password_sign_in, ready_account};
use super::*;

/// A project of `org`, made by `owner`.
async fn project(state: &AppState, owner: Uuid, org: Uuid, name: &str) -> anyhow::Result<Uuid> {
    let mut tx = state.pool.begin().await?;
    let input = crate::authz::ProjectInput {
        name: name.into(),
        unit_id: None,
        repository_id: None,
        slug: None,
        backend_tenant_id: None,
        backend_project_id: None,
    };
    let created = crate::authz::create_project_in_tx(state, &mut tx, owner, org, input).await?;
    tx.commit().await?;
    Ok(serde_json::from_value(created["id"].clone())?)
}

/// People's invitation with `body`, answered with its status and JSON.
async fn invite(
    state: &AppState,
    org: Uuid,
    cookie: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let path = format!("/api/v1/identity/{org}/invitations");
    let response = private_invitation_request(state, "POST", &path, Some(cookie), body).await?;
    let status = response.status();
    Ok((status, private_invitation_json(response).await?))
}

async fn user_id(pool: &sqlx::PgPool, email: &str) -> anyhow::Result<Uuid> {
    Ok(sqlx::query_scalar("SELECT id FROM users WHERE email=$1")
        .bind(email)
        .fetch_one(pool)
        .await?)
}

/// Whether `user` may take `action` on `resource`, from a fresh policy snapshot.
async fn may(
    state: &AppState,
    user: Uuid,
    org: Uuid,
    resource: Uuid,
    action: &str,
) -> anyhow::Result<bool> {
    crate::authz::invalidate_request_cache();
    match state.authz.check(user, org, resource, action).await {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The projects the person's session lists, by ID.
async fn listed(state: &AppState, user: Uuid) -> anyhow::Result<Vec<Uuid>> {
    crate::authz::invalidate_request_cache();
    let projects = state.authz.accessible_projects(user).await?;
    Ok(projects
        .iter()
        .map(|project| serde_json::from_value(project["id"].clone()).unwrap())
        .collect())
}

/// Every grant the person holds in `org`: `(resource, role, source)`.
async fn grants(
    pool: &sqlx::PgPool,
    org: Uuid,
    user: Uuid,
) -> anyhow::Result<Vec<(Uuid, String, String)>> {
    Ok(sqlx::query_as(
        "SELECT g.resource_id,r.name,g.source FROM authz_grants g JOIN authz_roles r \
         ON r.org_id=g.org_id AND r.id=g.role_id WHERE g.org_id=$1 AND g.subject_type='user' \
         AND g.subject_id=$2 ORDER BY r.name,g.resource_id",
    )
    .bind(org)
    .bind(user)
    .fetch_all(pool)
    .await?)
}

/// How many invitations of `subject` a Studio from before invitations carried access would
/// admit, with its admission query as written there.
async fn older_studio_admits(
    pool: &sqlx::PgPool,
    identity: &ZitadelClient,
    subject: &str,
    token: Option<&str>,
) -> anyhow::Result<i64> {
    let before = "SELECT count(*) FROM identity_invitations WHERE issuer=$1 AND subject=$2 \
        AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now()) \
        AND (NOT proof_required OR join_token_hash=$3)";
    Ok(sqlx::query_scalar(before)
        .bind(&identity.config.issuer)
        .bind(subject)
        .bind(token.map(super::super::hash))
        .fetch_one(pool)
        .await?)
}

/// Accepting a project invitation admits its person to that project only: before accepting
/// they hold nothing, from the sign-in that accepts it they read and change that project and
/// nothing else, and a Studio from before project invitations admits nobody with one. A
/// workspace invitation admits to every project as before, and an Admin invitation cannot
/// name projects.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_project_invitation_admits_to_its_projects_only() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::scope_tests::\
        postgres_project_invitation_admits_to_its_projects_only";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("invitation_project_scope", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let descubre = project(&state, owner.user_id, org, "Descubre").await?;
        let other = project(&state, owner.user_id, org, "Other work").await?;

        // An Admin has every project, so an Admin invitation to a project is refused.
        let (status, refused) = invite(&state, org, &cookie, json!({"email": "x@example.test",
            "projects": ["Descubre"], "role": "Admin"})).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        // An unknown project is refused, and nothing is recorded.
        let (status, refused) = invite(&state, org, &cookie, json!({"email": "x@example.test",
            "projects": ["Nowhere"]})).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations WHERE org_id=$1")
            .bind(org).fetch_one(&pool).await?;
        assert_eq!(pending, 0);

        // Ada is invited to Descubre by name, with the default role.
        let ada = "ada@example.test";
        let ada_subject = ready_account(&identity, ada).await?;
        let (status, sent) = invite(&state, org, &cookie, json!({"name": "Ada", "email": ada,
            "projects": ["descubre"], "note": "Bienvenida al equipo"})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["access"], json!({"scope": "projects", "role": "Contributor",
            "projects": [{"projectId": descubre, "name": "Descubre"}]}));
        let token = mailed_join_token(&identity, &ada_subject).await?;

        // The pending invitation shows the access it grants.
        let path = format!("/api/v1/identity/{org}");
        let overview = private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        let overview = private_invitation_json(overview).await?;
        let listed_invitation = &overview["invitations"][0];
        assert_eq!(listed_invitation["access"]["scope"], "projects", "{overview}");
        assert_eq!(listed_invitation["note"], "Bienvenida al equipo");

        // Accepting: the sign-in that admits Ada gives Descubre and nothing else.
        hold(&state, &ada_subject, &token).await?;
        let joined = password_sign_in(&state, ada).await?;
        assert_eq!(joined.status(), StatusCode::OK);
        let ada_cookie = private_invitation_cookie(&state, &joined);
        let ada_id = user_id(&pool, ada).await?;
        // Once in, Ada reads her inviter's note; the owner, who sent it, has none of their own.
        let welcome = private_invitation_request(&state, "GET", "/api/v1/identity/me/welcome",
            Some(&ada_cookie), Value::Null).await?;
        let welcome = private_invitation_json(welcome).await?;
        assert_eq!(welcome["welcome"]["note"], "Bienvenida al equipo", "{welcome}");
        let theirs = private_invitation_request(&state, "GET", "/api/v1/identity/me/welcome",
            Some(&cookie), Value::Null).await?;
        assert_eq!(private_invitation_json(theirs).await?["welcome"], Value::Null);
        assert_eq!(
            grants(&pool, org, ada_id).await?,
            [(descubre, "Contributor".to_string(), "role".to_string())],
            "only the invited project, no workspace grant"
        );
        assert!(may(&state, ada_id, org, descubre, "read").await?);
        assert!(may(&state, ada_id, org, descubre, "create").await?);
        assert!(may(&state, ada_id, org, descubre, "edit").await?);
        assert!(!may(&state, ada_id, org, descubre, "manage_access").await?);
        for action in ["read", "comment", "create", "edit", "git_read"] {
            assert!(!may(&state, ada_id, org, other, action).await?, "{action} on another project");
            assert!(!may(&state, ada_id, org, org, action).await?, "{action} on the workspace");
        }
        assert_eq!(listed(&state, ada_id).await?, [descubre], "her session lists Descubre only");
        let invitations: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations WHERE org_id=$1")
            .bind(org).fetch_one(&pool).await?;
        assert_eq!(invitations, 0, "the accepted invitation is spent");

        // A Read only project invitation: reads Descubre, changes nothing, sees no other.
        let lin = "lin@example.test";
        let lin_subject = ready_account(&identity, lin).await?;
        let (status, sent) = invite(&state, org, &cookie, json!({"email": lin,
            "projects": [descubre.to_string()], "role": "read only"})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["access"]["role"], "Read only");
        let token = mailed_join_token(&identity, &lin_subject).await?;
        hold(&state, &lin_subject, &token).await?;
        assert_eq!(password_sign_in(&state, lin).await?.status(), StatusCode::OK);
        let lin_id = user_id(&pool, lin).await?;
        assert!(may(&state, lin_id, org, descubre, "read").await?);
        assert!(!may(&state, lin_id, org, descubre, "edit").await?);
        assert!(!may(&state, lin_id, org, other, "read").await?);
        assert_eq!(listed(&state, lin_id).await?, [descubre]);

        // Invited again as Contributor to the same project, Lin is raised from Read only.
        let (status, sent) = invite(&state, org, &cookie, json!({"email": lin,
            "projects": ["Descubre"], "role": "Contributor"})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        let token = mailed_join_token(&identity, &lin_subject).await?;
        hold(&state, &lin_subject, &token).await?;
        assert_eq!(password_sign_in(&state, lin).await?.status(), StatusCode::OK);
        assert!(may(&state, lin_id, org, descubre, "edit").await?, "raised to Contributor");
        assert_eq!(
            grants(&pool, org, lin_id).await?,
            [(descubre, "Contributor".to_string(), "role".to_string())],
            "one project role, the invited one"
        );
        assert!(!may(&state, lin_id, org, other, "read").await?);

        // A workspace Read only invitation is guarded from an older Studio too, and here it
        // gives Read only on every project.
        let ro = "ro@example.test";
        let ro_subject = ready_account(&identity, ro).await?;
        let (status, sent) = invite(&state, org, &cookie, json!({"email": ro, "role": "Read only"})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["access"], json!({"scope": "workspace", "role": "Read only", "projects": []}));
        let token = mailed_join_token(&identity, &ro_subject).await?;
        assert_eq!(older_studio_admits(&pool, &identity, &ro_subject, Some(&token)).await?, 0);
        hold(&state, &ro_subject, &token).await?;
        assert_eq!(password_sign_in(&state, ro).await?.status(), StatusCode::OK);
        let ro_id = user_id(&pool, ro).await?;
        for project in [descubre, other] {
            assert!(may(&state, ro_id, org, project, "read").await?);
            assert!(!may(&state, ro_id, org, project, "edit").await?, "Read only, not Contributor");
        }

        // Editing a pending invitation before acceptance: a workspace invitation narrowed to
        // Descubre stays guarded and admits to Descubre only.
        let ed = "ed@example.test";
        let ed_subject = ready_account(&identity, ed).await?;
        let (status, sent) = invite(&state, org, &cookie, json!({"email": ed})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        let token = mailed_join_token(&identity, &ed_subject).await?;
        assert_eq!(older_studio_admits(&pool, &identity, &ed_subject, Some(&token)).await?, 1, "a plain workspace invitation is unchanged");
        let path = format!("/api/v1/identity/{org}/invitations/{}", sent["invitationId"].as_str().unwrap());
        let edited = private_invitation_request(&state, "PATCH", &path, Some(&cookie),
            json!({"projects": ["Descubre"], "role": "Read only", "note": "Solo Descubre"})).await?;
        assert_eq!(edited.status(), StatusCode::OK);
        let edited = private_invitation_json(edited).await?;
        assert_eq!(edited["access"]["scope"], "projects", "{edited}");
        assert_eq!(older_studio_admits(&pool, &identity, &ed_subject, Some(&token)).await?, 0, "narrowed: guarded");
        hold(&state, &ed_subject, &token).await?;
        assert_eq!(password_sign_in(&state, ed).await?.status(), StatusCode::OK, "the mailed link still works");
        let ed_id = user_id(&pool, ed).await?;
        assert_eq!(
            grants(&pool, org, ed_id).await?,
            [(descubre, "Read only".to_string(), "role".to_string())]
        );
        assert!(!may(&state, ed_id, org, other, "read").await?);

        // A workspace invitation behaves as before: Contributor on every project.
        let bob = "bob@example.test";
        let bob_subject = ready_account(&identity, bob).await?;
        let (status, sent) = invite(&state, org, &cookie, json!({"email": bob})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        assert_eq!(sent["access"], json!({"scope": "workspace", "role": "Contributor", "projects": []}));
        let token = mailed_join_token(&identity, &bob_subject).await?;
        hold(&state, &bob_subject, &token).await?;
        assert_eq!(password_sign_in(&state, bob).await?.status(), StatusCode::OK);
        let bob_id = user_id(&pool, bob).await?;
        assert_eq!(
            grants(&pool, org, bob_id).await?,
            [(org, "Contributor".to_string(), "invitation".to_string())]
        );
        for project in [descubre, other] {
            assert!(may(&state, bob_id, org, project, "edit").await?);
        }
        let mut both = vec![descubre, other];
        both.sort();
        let mut bob_listed = listed(&state, bob_id).await?;
        bob_listed.sort();
        assert_eq!(bob_listed, both);

        // A brand-new account invited to a project signs up with the mailed code and joins
        // that project only.
        let (status, sent) = invite(&state, org, &cookie, json!({"email": "new@example.test",
            "projects": ["Descubre"]})).await?;
        assert_eq!(status, StatusCode::OK, "{sent}");
        let new_subject: String = sqlx::query_scalar(
            "SELECT subject FROM identity_invitations WHERE org_id=$1 AND email='new@example.test'",
        )
        .bind(org).fetch_one(&pool).await?;
        let accepted = finish_invitation(&state, &new_subject, "fixture-invite-code",
            "fixture-current-password").await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        let new_id: Uuid =
            serde_json::from_value(private_invitation_json(accepted).await?["userId"].clone())?;
        assert_eq!(
            grants(&pool, org, new_id).await?,
            [(descubre, "Contributor".to_string(), "role".to_string())]
        );
        assert_eq!(listed(&state, new_id).await?, [descubre]);

        // A Studio from before project invitations admits nobody with a pending one: its
        // admission and invite-code checks, run as written there, find no invitation, so a
        // rollback leaves the invitation pending rather than admitting the person everywhere.
        let eve = "eve@example.test";
        let eve_subject = ready_account(&identity, eve).await?;
        let (status, _) = invite(&state, org, &cookie, json!({"email": eve, "projects": ["Descubre"]})).await?;
        assert_eq!(status, StatusCode::OK);
        let token = mailed_join_token(&identity, &eve_subject).await?;
        let (status, _) = invite(&state, org, &cookie, json!({"email": "late@example.test",
            "projects": ["Descubre"]})).await?;
        assert_eq!(status, StatusCode::OK);
        let late_subject: String = sqlx::query_scalar(
            "SELECT subject FROM identity_invitations WHERE org_id=$1 AND email='late@example.test'",
        )
        .bind(org).fetch_one(&pool).await?;
        let before_admitting = "SELECT count(*) FROM identity_invitations WHERE issuer=$1 AND subject=$2 \
            AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now()) \
            AND (NOT proof_required OR join_token_hash=$3)";
        let issuer = &identity.config.issuer;
        for (subject, carried) in [(&eve_subject, Some(super::super::hash(&token))), (&late_subject, None)] {
            let admitted: i64 = sqlx::query_scalar(before_admitting)
                .bind(issuer).bind(subject).bind(&carried).fetch_one(&pool).await?;
            assert_eq!(admitted, 0, "an earlier Studio admits nobody");
        }
        let before_code = "SELECT count(*) FROM identity_invitations WHERE issuer=$1 AND subject=$2 \
            AND NOT proof_required AND revoked_at IS NULL";
        let code: i64 = sqlx::query_scalar(before_code)
            .bind(issuer).bind(&late_subject).fetch_one(&pool).await?;
        assert_eq!(code, 0, "an earlier Studio refuses the invite code");
        // This Studio still admits Eve with her mailed link.
        hold(&state, &eve_subject, &token).await?;
        assert_eq!(password_sign_in(&state, eve).await?.status(), StatusCode::OK);
        let eve_id = user_id(&pool, eve).await?;
        assert_eq!(listed(&state, eve_id).await?, [descubre]);
        Ok(())
    })
    .await
}
