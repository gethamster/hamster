use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::http::StatusCode;
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P384_SHA384_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and isolated environment"]
async fn postgres_build_runner_approval() -> anyhow::Result<()> {
    studio_db::test_util::isolated("runner_approval", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let identity = Uuid::new_v4();
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Runner project','runner-project')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,'https://identity.example.test','runner')")
            .bind(identity).bind(actor).execute(&pool).await?;
    let (cookie, csrf) =
        crate::settings::tests::web_search_browser_session(&pool, &state, actor, identity).await?;
    // The database runner executes this test in its own process.
    for (name, value) in [
        ("STUDIO_SANDBOX_ACCESS_TENANT", "fixture"),
        ("STUDIO_OIDC_ISSUER", "https://identity.example.test"),
        ("STUDIO_ZITADEL_API_URL", "https://identity.example.test"),
        ("STUDIO_OIDC_CLIENT_ID", "studio"),
        ("STUDIO_ZITADEL_ORG_ID", "fixture"),
        ("STUDIO_IDENTITY_ROLE_SYNC", "false"),
    ] {
        unsafe { std::env::set_var(name, value) }
    }
    let app = router().with_state(state);
    let installer = get(&app, "/api/v1/build-runners/install.rs", "").await;
    assert_eq!(installer.status(), StatusCode::OK);
    let expected = installer.headers()["x-content-sha384"].clone();
    let source = axum::body::to_bytes(installer.into_body(), 2 * 1024 * 1024).await?;
    assert_eq!(expected, hex::encode(Sha384::digest(&source)));
    assert!(std::str::from_utf8(&source)?.contains("const SOURCE_SHA384:"));
    let rng = SystemRandom::new();
    let alg = &ECDSA_P384_SHA384_ASN1_SIGNING;
    let pk = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
    let key = EcdsaKeyPair::from_pkcs8(alg, pk.as_ref(), &rng).unwrap();
    let base = "/api/v1/build-runners/register";
    for mode in ["deny", "expired", "approve"] {
        let id = Uuid::new_v4();
        let path = format!("{base}/{id}");
        let approval = format!("/api/v1/build-runners/approval/{id}");
        let request = json!({"id":id,"label":"Test Mac","platform":"darwin/arm64","publicKey":hex::encode(key.public_key().as_ref())});
        let challenge = body(http(&app, base, request, None, "", "").await).await;
        let nonce = challenge["challenge"].as_str().unwrap();
        let message = format!(
            "hamster.build.register.v1\nhttp://localhost:18782\n{id}\n{nonce}\ndarwin/arm64\nTest Mac"
        );
        let proof =
            |data: &[u8]| json!({"signature":hex::encode(key.sign(&rng,data).unwrap().as_ref())});
        assert_eq!(
            http(&app, &path, proof(b"wrong"), None, "", "")
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        let valid = proof(message.as_bytes());
        let code = body(http(&app, &path, valid.clone(), None, "", "").await).await["code"].clone();
        assert!(code.is_string());
        assert!(
            !http(&app, &path, valid, None, "", "")
                .await
                .status()
                .is_success()
        );
        if mode == "deny" {
            assert_eq!(
                get(&app, &approval, &cookie).await.status(),
                StatusCode::FORBIDDEN
            );
            sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES ($1)")
                .bind(identity)
                .execute(&pool)
                .await?;
        }
        let view = body(get(&app, &approval, &cookie).await).await;
        assert_eq!(view["code"], code);
        assert_eq!(
            view["fingerprint"],
            hex::encode(Sha384::digest(key.public_key().as_ref()))
        );
        assert!(
            view["projects"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == json!(project))
        );
        let mut decision = json!({"code":code,"approve":true,"projects":[{"projectId":project,"allowReleases":true}]});
        assert!(
            !http(&app, &approval, decision.clone(), None, &cookie, "wrong")
                .await
                .status()
                .is_success()
        );
        if mode == "expired" {
            sqlx::query("UPDATE build_runner_requests SET expires_at=now() WHERE id=$1")
                .bind(id)
                .execute(&pool)
                .await?;
            assert!(
                !http(&app, &approval, decision, None, &cookie, &csrf)
                    .await
                    .status()
                    .is_success()
            );
            continue;
        }
        if mode == "deny" {
            decision = json!({"code":code,"approve":false,"projects":[]});
        } else {
            let mut bad = decision.clone();
            bad["projects"][0]["projectId"] = json!(Uuid::new_v4());
            assert_eq!(
                http(&app, &approval, bad, None, &cookie, &csrf)
                    .await
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            http(&app, &approval, decision.clone(), None, &cookie, &csrf)
                .await
                .status(),
            StatusCode::OK
        );
        assert!(
            !http(&app, &approval, decision, None, &cookie, &csrf)
                .await
                .status()
                .is_success()
        );
        let status = body(get(&app, &path, "").await).await;
        assert_eq!(
            status["status"],
            if mode == "deny" { "denied" } else { "approved" }
        );
    }
    let grants: Vec<(Uuid, bool)> =
        sqlx::query_as("SELECT project_id,allow_releases FROM build_runner_projects")
            .fetch_all(&pool)
            .await?;
    assert_eq!(grants, vec![(project, true)]);
    Ok(())
}
