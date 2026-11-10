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
