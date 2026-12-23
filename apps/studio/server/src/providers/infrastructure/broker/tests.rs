use super::*;
use crate::model_access::smoke::seed;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL and process"]
async fn postgres_registered_dispatch() -> anyhow::Result<()> {
    studio_db::test_util::isolated("registered_dispatch", |pool| async move {
        let (state, _, _, browser) = seed(pool.clone()).await?;
        let actor:Uuid=serde_json::from_value(browser["user"]["id"].clone())?;
        let org:Uuid=serde_json::from_value(browser["organizations"][0]["id"].clone())?;
        let project=Uuid::new_v4();
        let runner=Uuid::new_v4();
        let repository=Uuid::new_v4();
        let submission=Uuid::new_v4();
        let operation=Uuid::new_v4();
        let executor=Uuid::new_v4();
        let control=Uuid::new_v4().simple().to_string();
        let machine_token="a".repeat(96);
        // Studio's ignored database tests each run in an isolated process.
        unsafe {
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT","instance");
            std::env::set_var("STUDIO_MANAGED_RELEASES_ORGANIZATIONS",json!([org]).to_string());
            std::env::set_var("STUDIO_MANAGED_RELEASES_TOKEN",&control);
        }
        let rng=SystemRandom::new();
        let alg=&signature::ECDSA_P384_SHA384_ASN1_SIGNING;
        let pk=signature::EcdsaKeyPair::generate_pkcs8(alg,&rng).unwrap();
        let key=signature::EcdsaKeyPair::from_pkcs8(alg,pk.as_ref(),&rng).unwrap();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Dispatch','dispatch')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data)
            VALUES($1,$2,$3,'thread',$4,'{}')").bind(operation).bind(org).bind(project).bind(actor).execute(&pool).await?;
        let name=repository.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state)
            VALUES($1,'instance','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,'{}','active')")
            .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
            .bind(system_provider_library::connection_name(&name)).bind(system_provider_library::profile_name(&name)).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected)
            VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
        let commit="a".repeat(40);
        let tree="b".repeat(40);
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,approved_by,approved_at,merge_sha)
            VALUES($1,$2,$3,$4,'a','b',$5,$6,'merged',$6,now(),$7)")
            .bind(submission).bind(project).bind(operation).bind(repository).bind(&tree).bind(actor).bind(&commit).execute(&pool).await?;
        sqlx::query("INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at)
            VALUES($1,'our_git',$2,'refs/heads/main',$3,$4,'our_git:export-import:test',now())")
            .bind(project).bind(repository.to_string()).bind(&commit).bind(&tree).execute(&pool).await?;
        sqlx::query("INSERT INTO build_runners(id,tenant_id,label,platform,approved_by,public_key)
            VALUES($1,'instance','Mac','darwin/arm64',$2,$3)")
            .bind(runner).bind(actor).bind(key.public_key().as_ref()).execute(&pool).await?;
        sqlx::query("INSERT INTO build_runner_projects VALUES($1,$2,true)").bind(runner).bind(project).execute(&pool).await?;
        sqlx::query("INSERT INTO build_runner_sessions(runner_id,session_id,token_hash,reported,expires_at,last_seen,capabilities,slots,free_slots,free_cpu,free_memory_bytes,free_disk_bytes)
            VALUES($1,$2,$3,true,now()+interval '10 minutes',now(),'[\"native\"]',1,1,2,1024,9000000000)")
            .bind(runner).bind(Uuid::new_v4()).bind(Sha384::digest(&machine_token).to_vec()).execute(&pool).await?;
        let candidate=candidates(&pool,"instance",project).await?.remove(0);
        assert_eq!(candidate["free_slots"],1);
        assert!(candidates(&pool,"another",project).await?.is_empty());
        assert!(candidates(&pool,"instance",Uuid::new_v4()).await?.is_empty());
        let auth=|token:&str| {
            let mut headers=HeaderMap::new();
            headers.insert(header::AUTHORIZATION,format!("Bearer {token}").parse().unwrap());
            headers
        };
        let send=|request:Value| {
            let a=json!({"build_id":"1".repeat(64),"binding":candidate["binding"],"operation_id":operation,
                "source":commit,"sources":{"sdk":tree},"expires_at":chrono::Utc::now().timestamp()+3600,"request":request});
            controller(State(state.clone()),Path((org.to_string(),project.to_string())),auth(&control),
                Json(serde_json::from_value(a).unwrap()))
        };
        let digest=hex::encode(Sha384::digest(b"source"));
        let offer=json!({"type":"offer","manifest":{"platform":"darwin/arm64","repository_id":repository,
            "branch_ref":"refs/heads/main","tree_sha":tree,"files":[{"name":"source.tar","sha384":digest,"size":6}]}});
        assert!(send(offer.clone()).await.is_err());
        sqlx::query("UPDATE source_merged_revisions SET approval_reference=$2 WHERE project_id=$1")
            .bind(project).bind(format!("our_git:{submission}")).execute(&pool).await?;
        let first=send(offer.clone()).await?.0;
        assert_eq!(first,send(offer).await?.0);
        assert_eq!(parse(&first["job"])?["sources"],json!({"sdk":tree}));
        assert_eq!(candidates(&pool,"instance",project).await?[0]["free_slots"],0);
        let chunk=json!({"type":"input","sha384":digest,"offset":0,"data":STANDARD.encode(b"source")});
        let _=send(chunk.clone()).await?;
        let _=send(chunk).await?;
        let _=send(json!({"type":"poll"})).await?;
        let mac=|token:&str,owner,action|machine(State(state.clone()),auth(token),
            Json(MachineRequest{operation_id:Some(operation),executor:owner,action}));
        let taken=mac(&machine_token,executor,Action::Take).await?.0;
        assert_eq!(first["job"],taken);
        assert!(mac(&machine_token,Uuid::new_v4(),Action::Take).await.is_err());
        // The Mac lost the build and asks for work again: it gets the same build, and every
        // call of the earlier attempt is refused.
        let earlier=executor;
        let next=|owner|machine(State(state.clone()),auth(&machine_token),
            Json(MachineRequest{operation_id:None,executor:owner,action:Action::Next}));
        let away=|minutes:i32| sqlx::query("UPDATE build_runner_jobs SET contacted_at=now()-make_interval(mins=>$1)")
            .bind(minutes).execute(&pool);
        away(5).await?;
        let _=mac(&machine_token,earlier,Action::Check).await?;
        assert!(next(Uuid::new_v4()).await?.0.is_null(),"no build is handed out without its controller");
        away(11).await?;
        assert!(mac(&machine_token,earlier,Action::Check).await.is_err());
        assert_eq!(candidates(&pool,"instance",project).await?[0]["free_slots"],1);
        let _=send(json!({"type":"poll"})).await?;
        assert_eq!(candidates(&pool,"instance",project).await?[0]["free_slots"],0);
        let failed=json!({"payload":json!({"job_sha384":hex::encode(Sha384::digest(field(&taken,"payload")?)),
            "execution":{"build_id":"1".repeat(64),"logs":[],"outcome":{"status":"failed","code":"earlier"}}}).to_string()});
        let failed=json!({"payload":failed["payload"],"signature":
            hex::encode(key.sign(&rng,field(&failed,"payload")?.as_bytes()).unwrap().as_ref())});
        let _=mac(&machine_token,earlier,Action::Result{result:failed.clone()}).await?;
        let executor=Uuid::new_v4();
        let again=next(executor).await?.0;
        assert_eq!((&again["operation_id"],&again["signing_key"]),(&json!(operation),&first["signing_key"]));
        assert_eq!(again,next(executor).await?.0);
        for action in [Action::Check,Action::Take,Action::Finish,Action::Result{result:failed},
            Action::Input{sha384:digest.clone(),offset:0},
            Action::Output{sha384:digest.clone(),offset:0,data:STANDARD.encode(b"source")}] {
            assert!(mac(&machine_token,earlier,action).await.is_err());
        }
        assert_eq!(mac(&machine_token,executor,Action::Take).await?.0,taken);
        assert!(sqlx::query_scalar::<_,bool>("SELECT result IS NULL AND given=1 FROM build_runner_jobs JOIN build_runner_handouts USING(operation_id)")
            .fetch_one(&pool).await?);
        // Three times is the limit. Then the controller hears it, and the Mac is free.
        assert!(!next(Uuid::new_v4()).await?.0.is_null());
        assert!(!next(Uuid::new_v4()).await?.0.is_null());
        assert_eq!(send(json!({"type":"poll"})).await?.0["lost"],false);
        assert!(next(Uuid::new_v4()).await?.0.is_null());
        assert!(next(Uuid::new_v4()).await?.0.is_null());
        assert_eq!(send(json!({"type":"poll"})).await?.0["lost"],true);
        assert_eq!(candidates(&pool,"instance",project).await?[0]["free_slots"],1);
        let restore=||sqlx::query("WITH h AS (UPDATE build_runner_handouts SET given=1) UPDATE build_runner_jobs SET executor=$1").bind(executor).execute(&pool);
        restore().await?;
        // The build of an archived project ends at once, and one whose stored job cannot be read.
        let damage=|sql:&'static str|sqlx::query(sql).execute(&pool);
        for (broken,repaired) in [
            ("UPDATE projects SET archived_at=now()","UPDATE projects SET archived_at=NULL"),
            ("UPDATE build_runner_jobs SET job=job||'{\"payload\":\"{}\"}',signing_key=job->>'payload'||'|'||signing_key",
             "UPDATE build_runner_jobs SET signing_key=split_part(signing_key,'|',2),job=job||jsonb_build_object('payload',split_part(signing_key,'|',1))"),
        ] {
            damage(broken).await?;
            assert!(next(Uuid::new_v4()).await?.0.is_null(),"{broken}");
            damage(repaired).await?;
            assert_eq!(send(json!({"type":"poll"})).await?.0["lost"],true,"{broken}");
            restore().await?;
        }
        // A commit that lost its approval is not handed out again: the build ends at once.
        let approve=|state:&'static str|sqlx::query("UPDATE source_merged_revisions SET approval_reference=$1")
            .bind(format!("our_git:{state}")).execute(&pool);
        approve("export-import:test").await?;
        assert!(next(Uuid::new_v4()).await?.0.is_null());
        assert_eq!(send(json!({"type":"poll"})).await?.0["lost"],true);
        assert_eq!(candidates(&pool,"instance",project).await?[0]["free_slots"],1);
        restore().await?;
        let fresh="c".repeat(96);
        sqlx::query("UPDATE build_runner_sessions SET session_id=$2,token_hash=$3 WHERE runner_id=$1")
            .bind(runner).bind(Uuid::new_v4()).bind(Sha384::digest(&fresh).to_vec()).execute(&pool).await?;
        assert!(mac(&machine_token,executor,Action::Check).await.is_err());
        assert_eq!(mac(&fresh,executor,Action::Take).await?.0,taken);
        let payload=json!({"job_sha384":hex::encode(Sha384::digest(field(&taken,"payload")?)),
            "execution":{"build_id":"1".repeat(64),"logs":[],"outcome":{"status":"failed","code":"fixture"}}}).to_string();
        let signature=hex::encode(key.sign(&rng,payload.as_bytes()).unwrap().as_ref());
        let result=json!({"payload":payload,"signature":signature});
        let mut altered=result.clone();
        altered["payload"]=json!(format!("{payload} "));
        assert!(mac(&fresh,executor,Action::Result{result:altered}).await.is_err());
        let _=mac(&fresh,executor,Action::Result{result}).await?;
        // A paused Mac gets nothing, also not the build it had.
        sqlx::query("UPDATE build_runner_projects SET allow_releases=false").execute(&pool).await?;
        for (id,owner,action) in [(None,Uuid::new_v4(),Action::Next),(Some(operation),executor,Action::Check)] {
            assert!(machine(State(state.clone()),auth(&fresh),Json(MachineRequest{operation_id:id,executor:owner,action})).await.is_err());
        }
        let mut tx=pool.begin().await?;
        crate::providers::runner_sessions::revoke_runner(&mut tx,runner).await?;
        tx.commit().await?;
        assert!(mac(&fresh,executor,Action::Finish).await.is_err());
        assert!(send(json!({"type":"poll"})).await.is_err());
        assert!(sqlx::query_scalar::<_,bool>("SELECT cancelled FROM build_runner_jobs WHERE operation_id=$1")
            .bind(operation).fetch_one(&pool).await?);
        Ok(())
    }).await
}
