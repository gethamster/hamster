use super::*;
use crate::{
    integrations::conversations::fake_harness::Environment, source::github::guard_tests,
    source::providers_in,
};
use serde_json::json;
use std::sync::Mutex;

struct Fixture {
    state: AppState,
    org: Uuid,
    starter: Uuid,
    /// Two threads that work in both repositories.
    threads: [Uuid; 2],
    repositories: [Uuid; 2],
    _environment: Environment,
}

const TENANT: &str = "thread-sign-in-test";

async fn fixture(pool: sqlx::PgPool) -> anyhow::Result<Fixture> {
    let environment = Environment::keys(&["STUDIO_SANDBOX_ACCESS_TENANT", "STUDIO_OUR_GIT_URL"]);
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", TENANT);
        std::env::set_var("STUDIO_OUR_GIT_URL", "https://source.example.test/git/");
    }
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let starter: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Sign-in','sign-in')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(starter).execute(&pool).await?;
    let repositories = [Uuid::new_v4(), Uuid::new_v4()];
    let mut recorded = Vec::new();
    for (id, name) in repositories.iter().zip(["app", "docs"]) {
        let remote = format!("https://source.example.test/git/team/{name}.git");
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,$2,'our-git','token',$3,'organization',$4,$5,$3,$6,$7,$8,'active')")
            .bind(id).bind(TENANT).bind(name).bind(org).bind(starter).bind(provider_name(*id))
            .bind(profile_name(&id.simple().to_string())).bind(json!({"remote":remote})).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
            .bind(id).bind(project).bind(format!("team/{name}")).execute(&pool).await?;
        recorded.push(json!({"provider":"our_git","repositoryId":id,"fullName":format!("team/{name}"),"defaultBranch":"main","remote":remote}));
    }
    let mut threads = [Uuid::nil(); 2];
    for thread in &mut threads {
        (*thread, _) = guard_tests::running_thread(&pool, org, project, starter).await?;
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
            .bind(*thread).bind(project).bind(json!(recorded)).execute(&pool).await?;
    }
    Ok(Fixture {
        state,
        org,
        starter,
        threads,
        repositories,
        _environment: environment,
    })
}

impl Fixture {
    /// Records a sign-in made from the repository's configuration.
    async fn sign_in(&self, thread: Uuid, repository: Uuid, state: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO thread_git_connections(id,thread_id,repository_id,org_id,actor_id,public_config,token_hash,state) SELECT $1,$2,id,$3,$4,public_config,$5,$6 FROM provider_connections WHERE id=$7")
            .bind(id).bind(thread).bind(self.org).bind(self.starter).bind(id.to_string()).bind(state)
            .bind(repository).execute(&self.state.pool).await?;
        Ok(id)
    }

    async fn given(&self, thread: Uuid) -> AppResult<Vec<String>> {
        let mut names = providers_in(&self.state.pool, thread, self.starter).await?;
        names.sort();
        Ok(names)
    }
}

fn names(ids: &[Uuid]) -> Vec<String> {
    let mut names: Vec<_> = ids.iter().copied().map(provider_name).collect();
    names.sort();
    names
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_sandbox_gets_its_threads_own_sign_in_in_place_of_the_shared_one()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("thread_sign_in_given", |pool| async move {
        let fixture = fixture(pool.clone()).await?;
        let ([first, second], [app, docs]) = (fixture.threads, fixture.repositories);
        assert_eq!(fixture.given(first).await?, names(&[app, docs]));

        // One that is not stored at the gateway yet, or is over, is not given.
        fixture.sign_in(first, docs, "pending").await?;
        fixture.sign_in(first, app, "revoking").await?;
        assert_eq!(fixture.given(first).await?, names(&[app, docs]));
        let own = fixture.sign_in(first, app, "active").await?;
        assert_eq!(fixture.given(first).await?, names(&[own, docs]));
        assert_eq!(fixture.given(second).await?, names(&[app, docs]));

        // One made for an earlier address of the repository is not given.
        sqlx::query("UPDATE provider_connections SET public_config=public_config||'{\"allowedIps\":\"[\\\"10.0.0.1\\\"]\"}' WHERE id=$1")
            .bind(app).execute(&pool).await?;
        assert_eq!(fixture.given(first).await?, names(&[app, docs]));

        // The owner may take it out of the sandbox again, also when it is over.
        for (org, name, expected) in [
            (fixture.org, provider_name(own), true),
            (fixture.org, provider_name(app), true),
            (Uuid::new_v4(), provider_name(own), false),
            (fixture.org, provider_name(Uuid::new_v4()), false),
        ] {
            let names = [name];
            let starter = Some(fixture.starter);
            let answer = crate::providers::can_detach(&pool, org, starter, &names).await?;
            assert_eq!(answer, expected, "{names:?}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_threads_sign_in_is_stored_as_its_starter_and_deleted_by_studio()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("thread_sign_in_writes", |pool| async move {
        let fixture = fixture(pool.clone()).await?;
        let (org, starter) = (fixture.org, fixture.starter);
        let id = fixture
            .sign_in(fixture.threads[0], fixture.repositories[0], "pending")
            .await?;
        let name = provider_name(id);
        let ask = |org, actor, name: String, method: &'static str| {
            let pool = pool.clone();
            async move { may_write(&pool, org, actor, &name, Some(method), None).await }
        };
        let public = json!({"remote":"https://source.example.test/git/team/app.git",
            "repository":fixture.repositories[0].simple().to_string()});
        let mut moved = public.clone();
        moved["remote"] = json!("https://source.example.test/git/team/docs.git");
        let mut unnamed = public.clone();
        unnamed.as_object_mut().unwrap().remove("repository");
        for state in ["pending", "active"] {
            sqlx::query("UPDATE thread_git_connections SET state=$2 WHERE id=$1")
                .bind(id)
                .bind(state)
                .execute(&pool)
                .await?;
            for (actor, expected) in [
                (starter, true),
                (Uuid::new_v4(), false),
                (SYSTEM_PLACEMENT_ACTOR, false),
            ] {
                let answer = ask(org, actor, name.clone(), "CreateProvider").await?;
                assert_eq!(answer, Some(expected), "{state} {actor}");
                // Reading the definition as Studio starts the move of an old token, which is
                // for a repository's own connection only.
                let answer = ask(org, actor, name.clone(), "GetProviderProfile").await?;
                assert_eq!(answer, Some(expected), "{state} {actor}");
                // The definition is updated only to the one Studio made it with, although the
                // sign-in's id is not the repository's.
                for (config, exact) in [
                    (Some(&public), true),
                    (Some(&moved), false),
                    (Some(&unnamed), false),
                    (None, false),
                ] {
                    let method = Some("UpdateProviderProfiles");
                    let answer = may_write(&pool, org, actor, &name, method, config).await?;
                    assert_eq!(
                        answer,
                        Some(expected && exact),
                        "{state} {actor} {config:?}"
                    );
                }
                let answer = may_write(
                    &pool,
                    org,
                    actor,
                    &name,
                    Some("CreateProvider"),
                    Some(&public),
                )
                .await?;
                assert_eq!(answer, Some(false), "only an update carries a definition");
            }
        }
        sqlx::query("UPDATE thread_git_connections SET state='revoking' WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await?;
        for (actor, method, expected) in [
            (SYSTEM_PLACEMENT_ACTOR, "DeleteProvider", true),
            (SYSTEM_PLACEMENT_ACTOR, "DeleteProviderProfile", true),
            (SYSTEM_PLACEMENT_ACTOR, "CreateProvider", false),
            (starter, "CreateProvider", false),
            (starter, "DeleteProvider", false),
        ] {
            let answer = ask(org, actor, name.clone(), method).await?;
            assert_eq!(answer, Some(expected), "{actor} {method}");
        }
        // Any other name keeps its own rules.
        for other in [
            provider_name(fixture.repositories[0]),
            "github-user-0123456789ab".into(),
        ] {
            assert_eq!(ask(org, starter, other, "CreateProvider").await?, None);
        }
        assert_eq!(
            ask(Uuid::new_v4(), starter, name, "CreateProvider").await?,
            None
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_sign_ins_are_deleted_when_the_sandbox_is_gone() -> anyhow::Result<()> {
    studio_db::test_util::isolated("thread_sign_in_retire", |pool| async move {
        let fixture = fixture(pool.clone()).await?;
        let ([first, second], [app, docs]) = (fixture.threads, fixture.repositories);
        let gone = fixture.sign_in(first, app, "active").await?;
        let unfinished = fixture.sign_in(first, docs, "pending").await?;
        let replaced = fixture.sign_in(second, app, "revoking").await?;
        let kept = fixture.sign_in(second, app, "active").await?;
        let without_sandbox = fixture.sign_in(Uuid::new_v4(), docs, "active").await?;
        // Work that is over keeps its sign-in until its sandbox is deleted.
        sqlx::query("UPDATE team_work SET state='completed'").execute(&pool).await?;
        sqlx::query("UPDATE team_delivery_environments SET phase=CASE WHEN thread_id=$1 THEN 'retired' ELSE 'suspended' END")
            .bind(first).execute(&pool).await?;

        let asked = Mutex::new(Vec::new());
        let retire = |held: Option<Uuid>| {
            let (asked, state) = (&asked, &fixture.state);
            retire_with(state, move |id, _| {
                asked.lock().unwrap().push(id);
                async move {
                    if Some(id) == held {
                        Err(Error::Status(tonic::Code::FailedPrecondition))
                    } else {
                        Ok(())
                    }
                }
            })
        };
        let left = async || {
            sqlx::query_as::<_, (Uuid, String)>(
                "SELECT id,state FROM thread_git_connections ORDER BY state",
            )
            .fetch_all(&pool)
            .await
        };
        assert_eq!(retire(Some(gone)).await?, 3);
        let mut first_pass = std::mem::take(&mut *asked.lock().unwrap());
        first_pass.sort();
        let mut expected = vec![gone, unfinished, replaced, without_sandbox];
        expected.sort();
        assert_eq!(first_pass, expected);
        assert_eq!(
            left().await?,
            [(kept, "active".to_owned()), (gone, "revoking".to_owned())]
        );
        // One the gateway still refused is tried again.
        assert_eq!(retire(None).await?, 1);
        assert_eq!(*asked.lock().unwrap(), [gone]);
        assert_eq!(left().await?, [(kept, "active".to_owned())]);
        assert_eq!(retire(None).await?, 0);
        Ok(())
    })
    .await
}
