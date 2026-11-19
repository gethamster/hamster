//! A revoked tenant grant must stop an agent's access on the next recheck.
use super::*;
use crate::auth::identity::IdentityConfig;
use axum::{Json, Router, routing::post};
use serde_json::Value;
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

const MEMBER: u8 = 1;
const ADMIN: u8 = 2;

/// A tenant identity whose grant search answers with the role in `role` (0 = none).
async fn identity(role: Arc<AtomicU8>) -> anyhow::Result<(ZitadelClient, tempfile::NamedTempFile)> {
    let app = Router::new().route(
        "/management/v1/users/grants/_search",
        post(move |Json(body): Json<Value>| {
            let role = role.load(Ordering::SeqCst);
            async move {
                let user = body["queries"][0]["userIdQuery"]["userId"].clone();
                let keys = match role {
                    ADMIN => vec!["tenant_admin"],
                    MEMBER => vec!["tenant_member"],
                    _ => return Json(json!({"result":[]})),
                };
                Json(json!({"result":[{"userId":user,"projectId":"project","state":"USER_GRANT_STATE_ACTIVE","roleKeys":keys}]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    let mut credential = tempfile::NamedTempFile::new()?;
    writeln!(credential, "disposable-mock-token")?;
    let z = ZitadelClient::new(IdentityConfig {
        api_url: format!("http://{address}"),
        issuer: format!("http://{address}"),
        service_token_file: credential.path().into(),
        service_key_file: None,
        client_id: "fixture".into(),
        client_secret_file: None,
        org_id: "fixture".into(),
        project_id: "project".into(),
        hosted: false,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    Ok((z, credential))
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_agent_recheck_follows_tenant_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("agent_recheck", |pool| async move {
        let s = crate::auth::identity_tests::state(pool.clone()).await?;
        let role = Arc::new(AtomicU8::new(MEMBER));
        let (z, _credential) = identity(role.clone()).await?;
        let owner = Uuid::new_v4();
        let user = Uuid::new_v4();
        for id in [owner, user] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Recheck test')").bind(id).execute(&pool).await?;
        }
        let org = s.authz.bootstrap_org(owner).await?;
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject,recovery) VALUES($1,$2,$3,'tenant-subject',false)")
            .bind(Uuid::new_v4()).bind(user).bind(&z.config.issuer).execute(&pool).await?;

        assert_eq!(recheck_with(&s, &z, org, user).await?, CurrentRole::Member);
        s.authz.check(user, org, org, "read").await?;

        role.store(0, Ordering::SeqCst);
        assert_eq!(recheck_with(&s, &z, org, user).await?, CurrentRole::Absent);
        assert!(s.authz.check(user, org, org, "read").await.is_err(), "a revoked grant must refuse the agent");

        role.store(ADMIN, Ordering::SeqCst);
        assert_eq!(recheck_with(&s, &z, org, user).await?, CurrentRole::Admin);
        s.authz.check(user, org, org, "manage_org").await?;

        // A person with no identity at this issuer holds no tenant role.
        let stranger = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'No identity')").bind(stranger).execute(&pool).await?;
        assert_eq!(recheck_with(&s, &z, org, stranger).await?, CurrentRole::Absent);
        Ok(())
    })
    .await
}

/// A member the instance invited holds no tenant grant. The recheck finds none and must leave
/// the invitation's own roles in place, so their agent keeps working.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_agent_recheck_keeps_an_instance_invited_members_roles() -> anyhow::Result<()> {
    studio_db::test_util::isolated("agent_recheck_invited", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let (identity, _credential) = identity(Arc::new(AtomicU8::new(0))).await?;
        let owner = Uuid::new_v4();
        let member = Uuid::new_v4();
        for id in [owner, member] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Recheck test')")
                .bind(id)
                .execute(&pool)
                .await?;
        }
        let org = state.authz.bootstrap_org(owner).await?;
        sqlx::query(
            "INSERT INTO external_identities(id,user_id,issuer,subject,recovery) \
             VALUES($1,$2,$3,'invited-subject',false)",
        )
        .bind(Uuid::new_v4())
        .bind(member)
        .bind(&identity.config.issuer)
        .execute(&pool)
        .await?;
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_invited_member_in_tx(&mut tx, org, member)
            .await?;
        tx.commit().await?;

        let role = recheck_with(&state, &identity, org, member).await?;
        assert_eq!(role, CurrentRole::Absent);
        for action in ["read", "edit", "execute"] {
            state.authz.check(member, org, org, action).await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unreachable_identity_refuses() -> anyhow::Result<()> {
    let (z, _credential) = identity(Arc::new(AtomicU8::new(MEMBER))).await?;
    let broken = ZitadelClient::new(IdentityConfig {
        api_url: "http://127.0.0.1:9".into(),
        ..z.config.clone()
    })?;
    assert!(
        current_in(&broken, "tenant-subject").await.is_err(),
        "a failed read must not count as a role"
    );
    assert_eq!(current_in(&z, "tenant-subject").await?, CurrentRole::Member);
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_startup_removes_a_former_owners_installation_authority() -> anyhow::Result<()> {
    studio_db::test_util::isolated("former_owner", |pool| async move {
        let issuer = "https://tenant.identity.test";
        let mut identities = Vec::new();
        for (issuer, subject) in [
            (issuer, "former"),
            (issuer, "owner"),
            ("https://other.test", "elsewhere"),
        ] {
            let (user, identity) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(user)
                .bind(subject)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)",
            )
            .bind(identity)
            .bind(user)
            .bind(issuer)
            .bind(subject)
            .execute(&pool)
            .await?;
            sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
                .bind(identity)
                .execute(&pool)
                .await?;
            identities.push(identity);
        }
        let config = IdentityConfig {
            api_url: issuer.into(),
            issuer: issuer.into(),
            service_token_file: "/unused".into(),
            service_key_file: None,
            client_id: "fixture".into(),
            client_secret_file: None,
            org_id: "fixture".into(),
            project_id: "project".into(),
            hosted: false,
            bootstrap_subject: Some("owner".into()),
            setup_token_file: None,
        };
        let remaining = || async {
            sqlx::query_scalar::<_, uuid::Uuid>(
                "SELECT identity_id FROM identity_administrators ORDER BY identity_id",
            )
            .fetch_all(&pool)
            .await
        };
        let retire = crate::auth::identity::retire_former_owners;
        assert_eq!(
            retire(&pool, &config, true).await?.installation_authority,
            0,
            "self-hosted installations keep their administrators"
        );
        let hosted = IdentityConfig {
            hosted: true,
            ..config
        };
        assert_eq!(
            retire(&pool, &hosted, true).await?.installation_authority,
            1
        );
        let mut kept = identities[1..].to_vec();
        kept.sort();
        assert_eq!(
            remaining().await?,
            kept,
            "the owner and other issuers keep authority"
        );
        assert_eq!(
            retire(&pool, &hosted, true).await?.installation_authority,
            0,
            "startup is idempotent"
        );
        let unowned = IdentityConfig {
            bootstrap_subject: None,
            ..hosted
        };
        assert_eq!(
            retire(&pool, &unowned, true).await?.installation_authority,
            1,
            "an unassigned instance has no owner"
        );
        Ok(())
    })
    .await
}

/// The sources of every grant `user` holds, in order.
async fn grant_sources(pool: &sqlx::PgPool, user: Uuid) -> anyhow::Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT source FROM authz_grants WHERE subject_id=$1 ORDER BY source")
            .bind(user)
            .fetch_all(pool)
            .await?,
    )
}

/// Give `user` an identity at `issuer` and return its id.
async fn add_identity(
    pool: &sqlx::PgPool,
    user: Uuid,
    issuer: &str,
    subject: &str,
) -> anyhow::Result<Uuid> {
    let identity = Uuid::new_v4();
    let insert = "INSERT INTO external_identities(id,user_id,issuer,subject,recovery) \
        VALUES($1,$2,$3,$4,false)";
    sqlx::query(insert)
        .bind(identity)
        .bind(user)
        .bind(issuer)
        .bind(subject)
        .execute(pool)
        .await?;
    Ok(identity)
}

/// A user holding `subject` at `issuer` with installation authority, as sign-in leaves the
/// configured bootstrap subject.
async fn add_owner(pool: &sqlx::PgPool, issuer: &str, subject: &str) -> anyhow::Result<Uuid> {
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(user)
        .bind(subject)
        .execute(pool)
        .await?;

    let identity = add_identity(pool, user, issuer, subject).await?;
    sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)")
        .bind(identity)
        .execute(pool)
        .await?;
    Ok(user)
}

/// The organization's authorization revision, and whether the cache was told about it.
async fn announced_revision(pool: &sqlx::PgPool, org: Uuid) -> anyhow::Result<(i64, bool)> {
    let read = "SELECT o.auth_revision, EXISTS(SELECT 1 FROM authz_invalidation_outbox x \
        WHERE x.org_id=o.id AND x.revision=o.auth_revision) FROM organizations o WHERE o.id=$1";
    Ok(sqlx::query_as(read).bind(org).fetch_one(pool).await?)
}

/// After an ownership transfer the former owner keeps the account site's Admin role and
/// nothing else, so revoking that role on the account site ends their admin access.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_a_former_owner_keeps_only_the_account_site_role() -> anyhow::Result<()> {
    studio_db::test_util::isolated("former_owner_revoked", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let role = Arc::new(AtomicU8::new(ADMIN));
        let (zitadel, _credential) = identity(role.clone()).await?;
        let issuer = zitadel.config.issuer.as_str();
        let former = add_owner(&pool, issuer, "former-subject").await?;
        let owner = add_owner(&pool, issuer, "owner-subject").await?;
        // Each owner's sign-in bootstraps them and applies their account-site Admin role.
        let org = state.authz.bootstrap_org(former).await?;
        let applied = recheck_with(&state, &zitadel, org, former).await?;
        assert_eq!(applied, CurrentRole::Admin);
        state.authz.bootstrap_org(owner).await?;
        let applied = recheck_with(&state, &zitadel, org, owner).await?;
        assert_eq!(applied, CurrentRole::Admin);

        let self_hosted = IdentityConfig {
            hosted: false,
            bootstrap_subject: Some("owner-subject".into()),
            ..zitadel.config.clone()
        };
        let retire = crate::auth::identity::retire_former_owners;
        let nothing = crate::auth::identity::RetiredOwners::default();
        assert_eq!(retire(&pool, &self_hosted, true).await?, nothing);
        assert_eq!(
            grant_sources(&pool, former).await?,
            ["bootstrap", "tenant_identity"],
            "self-hosted installations keep every grant"
        );
        let hosted = IdentityConfig {
            hosted: true,
            ..self_hosted
        };
        let (before, _) = announced_revision(&pool, org).await?;
        let retired = retire(&pool, &hosted, true).await?;
        assert_eq!(retired.installation_authority, 1);
        assert_eq!(retired.bootstrap_grants, 1);
        let (after, announced) = announced_revision(&pool, org).await?;
        assert!(
            after > before && announced,
            "the removal must advance the revision and tell the cache: {before} -> {after}"
        );
        assert_eq!(
            grant_sources(&pool, former).await?,
            ["tenant_identity"],
            "the former owner keeps only the account site's role"
        );
        assert_eq!(
            grant_sources(&pool, owner).await?,
            ["bootstrap", "tenant_identity"],
            "the current owner keeps the bootstrap Admin"
        );
        state.authz.check(former, org, org, "manage_org").await?;

        role.store(0, Ordering::SeqCst);
        let applied = recheck_with(&state, &zitadel, org, former).await?;
        assert_eq!(applied, CurrentRole::Absent);
        let refused = state
            .authz
            .check(former, org, org, "manage_org")
            .await
            .is_err();
        assert!(
            refused,
            "a former owner revoked on the account site must lose manage_org"
        );
        assert!(grant_sources(&pool, former).await?.is_empty());
        Ok(())
    })
    .await
}

/// Ownership goes from A to B and back to A. A's earlier first sign-in is recorded, so signing
/// in again does not bootstrap A a second time: A is Admin through the account site's role.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_a_returning_owner_is_admin_through_the_account_site() -> anyhow::Result<()> {
    studio_db::test_util::isolated("returning_owner", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let role = Arc::new(AtomicU8::new(ADMIN));
        let (zitadel, _credential) = identity(role.clone()).await?;
        let issuer = zitadel.config.issuer.as_str();
        let first = add_owner(&pool, issuer, "first-subject").await?;
        let second = add_owner(&pool, issuer, "second-subject").await?;
        let org = state.authz.bootstrap_org(first).await?;
        recheck_with(&state, &zitadel, org, first).await?;
        state.authz.bootstrap_org(second).await?;
        recheck_with(&state, &zitadel, org, second).await?;

        let retire = crate::auth::identity::retire_former_owners;
        for owner in ["second-subject", "first-subject"] {
            let config = IdentityConfig {
                hosted: true,
                bootstrap_subject: Some(owner.into()),
                ..zitadel.config.clone()
            };
            assert_eq!(retire(&pool, &config, true).await?.bootstrap_grants, 1);
        }
        let applied = recheck_with(&state, &zitadel, org, first).await?;
        assert_eq!(applied, CurrentRole::Admin);
        assert_eq!(grant_sources(&pool, first).await?, ["tenant_identity"]);
        state.authz.check(first, org, org, "manage_org").await?;
        Ok(())
    })
    .await
}

/// A person who was never owner, made Admin on the account site and then revoked, keeps nothing.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_a_revoked_account_site_admin_keeps_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("revoked_admin", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let role = Arc::new(AtomicU8::new(ADMIN));
        let (zitadel, _credential) = identity(role.clone()).await?;
        let (owner, admin) = (Uuid::new_v4(), Uuid::new_v4());
        for user in [owner, admin] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Revoked admin test')")
                .bind(user)
                .execute(&pool)
                .await?;
        }
        let org = state.authz.bootstrap_org(owner).await?;
        add_identity(&pool, admin, &zitadel.config.issuer, "admin-subject").await?;

        let applied = recheck_with(&state, &zitadel, org, admin).await?;
        assert_eq!(applied, CurrentRole::Admin);
        state.authz.check(admin, org, org, "manage_org").await?;

        role.store(0, Ordering::SeqCst);
        let applied = recheck_with(&state, &zitadel, org, admin).await?;
        assert_eq!(applied, CurrentRole::Absent);
        let refused = state
            .authz
            .check(admin, org, org, "manage_org")
            .await
            .is_err();
        assert!(refused, "a revoked account-site Admin must lose manage_org");
        assert!(grant_sources(&pool, admin).await?.is_empty());
        Ok(())
    })
    .await
}
