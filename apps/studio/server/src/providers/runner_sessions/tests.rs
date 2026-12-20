use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P384_SHA384_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL and process"]
async fn postgres_runner_sessions() -> anyhow::Result<()> {
    studio_db::test_util::isolated("runner_sessions", |pool| async move {
        let (state, _, cookie, browser) = seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(browser["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(browser["organizations"][0]["id"].clone())?;
        let app = router().with_state(state.clone());
        let base = "/api/v1/build-runners";
        let project = Uuid::new_v4();
        let id = Uuid::new_v4();
        // The database suite runs each ignored test in a separate process.
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT","session-fixture"); }
        let rng = SystemRandom::new();
        let algorithm = &ECDSA_P384_SHA384_ASN1_SIGNING;
        let pk = EcdsaKeyPair::generate_pkcs8(algorithm,&rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(algorithm,pk.as_ref(),&rng).unwrap();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Runner','runner')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO build_runners(id,tenant_id,label,platform,approved_by,public_key)
            VALUES($1,'session-fixture','Mac','darwin/arm64',$2,$3)")
            .bind(id).bind(actor).bind(key.public_key().as_ref()).execute(&pool).await?;
        sqlx::query("INSERT INTO build_runner_projects(runner_id,project_id) VALUES($1,$2)")
            .bind(id).bind(project).execute(&pool).await?;
        assert_eq!(get(&app,base,&cookie).await.status(),StatusCode::FORBIDDEN);
        assert_eq!(project_health(&pool,project).await?["state"],"unconfigured");
        sqlx::query("UPDATE build_runner_projects SET allow_releases=true WHERE runner_id=$1")
            .bind(id).execute(&pool).await?;
        assert_eq!(project_health(&pool,project).await?["state"],"offline");
        let challenge_url=format!("{base}/{id}/challenge");
        let session_url=format!("{base}/{id}/session");
        let beat=||Json(Resources{capabilities:vec!["native".into()],slots:1,free_slots:0,free_cpu:2.5,free_memory_bytes:64,free_disk_bytes:2048});
        let mut previous = HeaderMap::new();
        for lap in 0..3 {
            let challenge=body(http(&app,&challenge_url,json!({}),None,"","").await).await;
            let nonce=challenge["nonce"].as_str().unwrap();
            let message=format!("hamster-runner-session-v1\n{id}\n{nonce}");
            let proof=json!({"nonce":nonce,"signature":hex::encode(key.sign(&rng,message.as_bytes()).unwrap().as_ref())});
            let reply=body(http(&app,&session_url,proof.clone(),None,"","").await).await;
            assert_eq!(http(&app,&session_url,proof,None,"","").await.status(),StatusCode::UNAUTHORIZED);
            let mut headers=HeaderMap::new();
            headers.insert(header::AUTHORIZATION,format!("Bearer {}",reply["token"].as_str().unwrap()).parse()?);
            assert!(heartbeat(State(state.clone()),previous,beat()).await.is_err());
            assert_eq!(heartbeat(State(state.clone()),headers.clone(),beat()).await?,StatusCode::NO_CONTENT);
            let mut tx=pool.begin().await?;
            assert_eq!(authorize(&mut tx,&headers).await?.0,id);
            tx.commit().await?;
            let health=project_health(&pool,project).await?;
            assert_eq!(health["state"],"online");
            assert_eq!(health["runners"][0]["free_slots"],0);
            assert_eq!(project_health(&pool,Uuid::new_v4()).await?["state"],"unconfigured");
            if lap==1 {
                sqlx::query("UPDATE build_runner_sessions SET last_seen=now()-interval '90 seconds' WHERE runner_id=$1")
                    .bind(id).execute(&pool).await?;
                assert_eq!(project_health(&pool,project).await?["state"],"offline");
                assert!(heartbeat(State(state.clone()),headers.clone(),beat()).await.is_err());
            }
            previous=headers;
        }
        let mut tx=pool.begin().await?;
        revoke_runner(&mut tx,id).await?;
        tx.commit().await?;
        assert!(heartbeat(State(state),previous,beat()).await.is_err());
        assert_eq!(http(&app,&challenge_url,json!({}),None,"","").await.status(),StatusCode::GONE);
        assert_eq!(project_health(&pool,project).await?["state"],"unconfigured");
        Ok(())
    }).await
}
