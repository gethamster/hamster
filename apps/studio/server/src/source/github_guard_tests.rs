use super::*;
use system_github_authority::fake::{self, GitHub};

use sqlx::PgPool;

/// Links `login` as if it reached both repositories of installation 1 when it
/// linked, so the live write check is what decides.
async fn link(pool: &PgPool, member: Uuid, login: &str) -> anyhow::Result<()> {
    let id = fake::user_id(login) as i64;
    sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,$3,'{\"1\":[2,3]}') ON CONFLICT(user_id) DO UPDATE SET github_user_id=EXCLUDED.github_user_id,login=EXCLUDED.login,reach=EXCLUDED.reach")
        .bind(member)
        .bind(id)
        .bind(login)
        .execute(pool)
        .await?;
    Ok(())
}

fn pick() -> Vec<Selected> {
    vec![Selected {
        installation_id: 1,
        repository_id: 2,
        base_branch: None,
    }]
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_only_a_member_who_can_push_binds_a_repository() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_bind_guard", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Guard','guard')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,404,'stale','Organization')").bind(org).execute(&pool).await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let rows = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM project_repositories WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(&pool)
            .await
        };

        let unlinked = save_with(&state, &app, actor, org, project, pick()).await;
        assert!(
            matches!(&unlinked, Err(AppError::SourceGitHubReach(message)) if message == "Your GitHub authorization is unavailable."),
            "{unlinked:?}"
        );
        for login in ["reader", "stranger", "imposter", "nobody"] {
            link(&pool, actor, login).await?;
            let refused = save_with(&state, &app, actor, org, project, pick()).await;
            assert!(
                matches!(&refused, Err(AppError::Invalid(message)) if message.contains("write access to acme/two")),
                "{login}: {refused:?}"
            );
        }
        link(&pool, actor, "flaky").await?;
        assert!(matches!(
            save_with(&state, &app, actor, org, project, pick()).await,
            Err(AppError::Unavailable(_))
        ));
        assert_eq!(rows().await?, 0);

        for login in ["writer", "admin"] {
            link(&pool, actor, login).await?;
            sqlx::query("UPDATE member_github_accounts SET reach=reach || '{\"404\":[2]}'::jsonb WHERE user_id=$1")
                .bind(actor).execute(&pool).await?;
            let reached = crate::github::repositories::reachable(&pool, &app, org, actor).await?;
            assert!(reached.all.iter().any(|(_, _, repository)| repository.id == 2));
            assert_eq!(reached.unreachable[0].account, "stale");
            assert_eq!(reached.unreachable[0].reason, "installation_not_connected");
            assert!(!reached.repositories_unavailable(), "A stale installation must not hide the healthy repository picker");
            save_with(&state, &app, actor, org, project, pick()).await?;
            let added_by: Option<Uuid> =
                sqlx::query_scalar("SELECT added_by FROM project_repositories WHERE project_id=$1")
                    .bind(project)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(added_by, Some(actor), "{login}");
        }
        // Clearing a project's repositories needs no GitHub link.
        sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
            .bind(actor)
            .execute(&pool)
            .await?;
        save_with(&state, &app, actor, org, project, Vec::new()).await?;
        assert_eq!(rows().await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_starter_gets_githubs_own_push_answer_for_each_repository() -> anyhow::Result<()>
{
    use super::super::bindings::{listed, project_selection, starter_pushes};
    use Outcome::{Denied, NotLinked, Write};
    use std::sync::Arc;

    studio_db::test_util::isolated("github_push_answer", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let starter: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Push','push')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        let (github, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let api_url = &api;
        let fixture = move || async move { Ok::<_, AppError>(Arc::new(GitHubApp::fixture(api_url))) };
        link(&pool, starter, "writer").await?;
        let both = [2, 3].map(|repository_id| Selected {
            installation_id: 1,
            repository_id,
            base_branch: None,
        });
        save_with(&state, &app, starter, org, project, Vec::from(both)).await?;
        let bound = || async {
            sqlx::query_as::<_, (i64, Option<Uuid>)>(
                "SELECT repository_id,added_by FROM project_repositories WHERE project_id=$1 ORDER BY repository_id",
            )
            .bind(project)
            .fetch_all(&pool)
            .await
        };
        let before = bound().await?;
        let requests = || {
            ["GET", "POST", "DELETE"]
                .map(|method| github.calls(method, "").len())
                .iter()
                .sum::<usize>()
        };
        let answer = |two, three| HashMap::from([("2".to_owned(), two), ("3".to_owned(), three)]);

        sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
            .bind(starter)
            .execute(&pool)
            .await?;
        let quiet = requests();
        let unlinked = pushes(&state, fixture, org, project, starter, &[2, 3]).await?;
        assert_eq!(unlinked, answer(NotLinked, NotLinked));
        assert_eq!(requests(), quiet, "an unlinked starter costs no GitHub call");

        let cases = [
            ("reader", Denied, Denied),
            ("stranger", Denied, Denied),
            ("imposter", Denied, Denied),
            ("nobody", Denied, Denied),
            ("two-only", Write, Denied),
            ("writer", Write, Write),
            ("admin", Write, Write),
        ];
        for (login, two, three) in cases {
            link(&pool, starter, login).await?;
            let asked = requests();
            let answered = pushes(&state, fixture, org, project, starter, &[2, 3]).await?;
            assert_eq!(answered, answer(two, three), "{login}");
            if login == "writer" {
                // One metadata token, one permission read per repository, one revoke.
                assert_eq!(requests() - asked, 4, "{:?}", github.calls("GET", ""));
            }
        }
        // Only the repositories a list returns are asked about.
        let asked = requests();
        let only_two = pushes(&state, fixture, org, project, starter, &[2]).await?;
        assert_eq!(only_two, HashMap::from([("2".to_owned(), Write)]));
        assert_eq!(requests() - asked, 3, "{:?}", github.calls("GET", ""));

        let mut connection = pool.acquire().await?;
        let offered = project_selection(&mut connection, project, org).await?;
        let answered = starter_pushes(&state, fixture, org, project, starter, &offered).await;
        for entry in listed(&offered, &answered, &[], &serde_json::Map::new()) {
            assert_eq!(entry["push"], "write", "{entry}");
        }

        link(&pool, starter, "flaky").await?;
        assert!(matches!(
            pushes(&state, fixture, org, project, starter, &[2, 3]).await,
            Err(AppError::Unavailable(_))
        ));
        let unanswered = [
            starter_pushes(&state, fixture, org, project, starter, &offered).await,
            starter_pushes(
                &state,
                || async { Err::<Arc<GitHubApp>, _>(AppError::Unavailable("no App".into())) },
                org,
                project,
                starter,
                &offered,
            )
            .await,
        ];
        for pushes in unanswered {
            let entries = listed(&offered, &pushes, &[], &serde_json::Map::new());
            assert_eq!(entries.len(), 2);
            assert!(entries.iter().all(|entry| entry.get("push").is_none()), "{entries:?}");
        }
        assert_eq!(bound().await?, before, "checking records nothing");
        Ok(())
    })
    .await
}

/// A repository the thread checked out before `checkout_paths` existed (migration 0126) has
/// no recorded path: the list names its directory as Studio names that checkout, by its
/// short name, and a recorded path wins. One the thread never checked out has none.
#[test]
fn a_checkout_without_a_recorded_path_is_listed_by_its_short_name() {
    use super::super::bindings::listed;
    use crate::source::{Provider, RepositoryBinding};
    let binding = |id: &str, name: &str| RepositoryBinding {
        provider: Provider::Github,
        repository_id: id.into(),
        full_name: name.into(),
        base_branch: "main".into(),
        remote: None,
    };
    let (old, new, never) = (
        binding("1", "acme/old"),
        binding("2", "acme/new"),
        binding("3", "acme/never"),
    );
    let paths = serde_json::Map::from_iter([("2".to_owned(), json!("new-checkout"))]);
    let entries = listed(
        &[old.clone(), new.clone(), never],
        &HashMap::new(),
        &[old, new],
        &paths,
    );
    assert_eq!(entries[0]["directory"], "old", "{entries:?}");
    assert_eq!(entries[1]["directory"], "new-checkout", "{entries:?}");
    assert!(entries[2].get("directory").is_none(), "{entries:?}");
}

/// A running thread in `project` that `starter` started, with an active environment at
/// generation 1, and the context its delivery agent calls Studio with.
pub(in crate::source) async fn running_thread(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    starter: Uuid,
) -> anyhow::Result<(Uuid, crate::intelligence::ExecutionContext)> {
    let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Push answer',$5,now()+interval '1 hour')")
        .bind(grant).bind(starter).bind(org).bind(project).bind(grant.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(starter).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Push','Answer')")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,'minion-session','system-agent')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(starter).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(starter).bind(grant).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'tm-push')")
        .bind(thread).bind(thread.to_string()).execute(pool).await?;
    let context = crate::intelligence::ExecutionContext {
        organization_id: org,
        actor_id: starter,
        initiating_actor_id: starter,
        conversation_id: Some(conversation),
        audience: vec![starter],
        project_id: Some(project),
        resource_id: Some(thread),
        policy_revision: 0,
        external_grant_id: Some(grant),
        capabilities: Vec::new(),
    };
    Ok((thread, context))
}

/// What one `team.source.list` of a new thread in `project` did: its result, the
/// requests the fake GitHub saw, whether the GitHub App was learned, and the log.
struct Listed {
    result: Value,
    requests: Vec<String>,
    learned: bool,
    log: String,
}

async fn list_as_starter(
    state: &AppState,
    github: &GitHub,
    api: &str,
    project: Uuid,
    starter: Uuid,
) -> anyhow::Result<Listed> {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use tracing::instrument::WithSubscriber;

    let pool = state.pool.clone();
    let org = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_one(&pool)
        .await?;
    let (thread, context) = running_thread(&pool, org, project, starter).await?;
    // As in a follow-up thread, `acme/two` is already checked out, at `two`.
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories,checkout_paths) VALUES($1,$2,$3,$4)")
        .bind(thread).bind(project)
        .bind(json!([{"provider":"github","repositoryId":"2","fullName":"acme/two","defaultBranch":"main"}]))
        .bind(json!({"2":"two"})).execute(&pool).await?;
    let methods = ["POST", "GET", "DELETE"];
    let before = methods.map(|method| github.calls(method, "").len());
    let learned = Arc::new(AtomicBool::new(false));
    let app = {
        let (pool, learned, api) = (pool.clone(), learned.clone(), api.to_owned());
        move || async move {
            learned.store(true, Ordering::SeqCst);
            // The list's transaction is over: nothing holds the thread's environment.
            let mut probe = pool.begin().await?;
            sqlx::query(
                "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE NOWAIT",
            )
            .bind(thread)
            .execute(&mut *probe)
            .await?;
            probe.rollback().await?;
            Ok(Arc::new(GitHubApp::fixture(&api)))
        }
    };
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Sink(sink.clone()))
        .finish();
    let args = json!({});
    let list = super::super::bindings::thread_source_with(
        state,
        &context,
        1,
        thread,
        "team.source.list",
        &args,
        app,
    );
    let result = list.with_subscriber(subscriber).await?;
    let mut requests = Vec::new();
    for (method, seen) in methods.iter().zip(before) {
        for call in github.calls(method, "").into_iter().skip(seen) {
            requests.push(format!("{} {}", call.method, call.path));
        }
    }
    let log = String::from_utf8(log.lock().unwrap().clone())?;
    let learned = learned.load(Ordering::SeqCst);
    Ok(Listed {
        result,
        requests,
        learned,
        log,
    })
}

struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_thread_lists_its_repositories_with_the_starters_push_answer()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_push_list", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let starter: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = |slug: &'static str| {
            let pool = pool.clone();
            async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
                    .bind(id)
                    .bind(org)
                    .bind(slug)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                    .bind(id).bind(org).bind(starter).execute(&pool).await?;
                anyhow::Ok(id)
            }
        };
        let (ours, one, two) = (project("ours").await?, project("one").await?, project("two").await?);
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        let repository = Uuid::new_v4();
        let key = repository.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
            .bind(repository).bind(format!("source-{repository}")).bind(org).bind(starter)
            .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key))
            .bind(json!({"remote":"http://127.0.0.1:1/git/fixture/ours.git"})).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/ours','main',true)")
            .bind(repository).bind(ours).execute(&pool).await?;
        let (github, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        link(&pool, starter, "writer").await?;
        save_with(&state, &app, starter, org, one, pick()).await?;
        let both = [2, 3].map(|repository_id| Selected {
            installation_id: 1,
            repository_id,
            base_branch: None,
        });
        save_with(&state, &app, starter, org, two, Vec::from(both)).await?;
        // The repositories stand on no binder now, so only the starter can be asked.
        sqlx::query("UPDATE project_repositories SET added_by=NULL WHERE org_id=$1")
            .bind(org)
            .execute(&pool)
            .await?;
        link(&pool, starter, "reader").await?;

        // A project with no repository on GitHub never asks GitHub, nor says it did not answer.
        let listed = list_as_starter(&state, &github, &api, ours, starter).await?;
        assert!(!listed.learned, "the GitHub App was learned for a project with no GitHub repository");
        assert_eq!(listed.requests, Vec::<String>::new());
        assert!(!listed.log.contains("can push"), "{}", listed.log);
        for entry in listed.result["repositories"].as_array().unwrap() {
            assert!(entry.get("push").is_none(), "{entry}");
        }

        // The starter's own account is asked, once the list's transaction is over.
        let listed = list_as_starter(&state, &github, &api, one, starter).await?;
        assert!(listed.learned);
        assert_eq!(listed.result["repositories"][0]["push"], "denied", "{}", listed.result);
        assert_eq!(listed.result["repositories"][0]["directory"], "two", "{}", listed.result);
        assert_eq!(
            listed.requests,
            [
                "POST app/installations/1/access_tokens",
                "GET repos/acme/two/collaborators/reader/permission",
                "DELETE installation/token",
            ]
        );
        assert!(!listed.log.contains("can push"), "{}", listed.log);

        // Two repositories of one installation: one token, two permission reads, one revoke.
        let listed = list_as_starter(&state, &github, &api, two, starter).await?;
        let answers: Vec<&Value> = listed.result["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["push"])
            .collect();
        assert_eq!(answers, [&json!("denied"), &json!("denied")]);
        assert_eq!(listed.requests.len(), 4, "{:?}", listed.requests);

        // An unlinked starter is answered notLinked with no GitHub call.
        sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
            .bind(starter)
            .execute(&pool)
            .await?;
        let listed = list_as_starter(&state, &github, &api, two, starter).await?;
        assert!(!listed.learned);
        assert_eq!(listed.requests, Vec::<String>::new());
        for entry in listed.result["repositories"].as_array().unwrap() {
            assert_eq!(entry["push"], "notLinked", "{entry}");
        }
        Ok(())
    })
    .await
}

/// A GitHub that answers, but slower than the list waits, leaves `push` out and the list in
/// time: the delivery agent waits 75 seconds for Studio, and a timeout there fails the run.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_slow_github_leaves_push_out_and_the_list_in_time() -> anyhow::Result<()> {
    use super::super::bindings::PUSH_ANSWER_LIMIT;
    use std::time::{Duration, Instant};

    studio_db::test_util::isolated("github_push_slow", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let starter: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Slow','slow')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(starter).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        let (github, api) = GitHub::serve().await?;
        link(&pool, starter, "writer").await?;
        save_with(&state, &GitHubApp::fixture(&api), starter, org, project, pick()).await?;
        // Each request is answered inside its own 20 second timeout, but later than the list
        // waits for all of them: the list's own bound is what ends the wait.
        github.slow(PUSH_ANSWER_LIMIT + Duration::from_secs(1));

        let started = Instant::now();
        let listed = list_as_starter(&state, &github, &api, project, starter).await?;
        let took = started.elapsed();
        assert!(took < PUSH_ANSWER_LIMIT + Duration::from_secs(5), "{took:?}");
        let repositories = listed.result["repositories"].as_array().unwrap();
        assert_eq!(repositories.len(), 1, "{}", listed.result);
        assert!(repositories[0].get("push").is_none(), "{}", listed.result);
        assert!(
            listed
                .log
                .contains("GitHub did not answer whether the thread's starter can push"),
            "{}",
            listed.log
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_replace_whose_write_fails_changes_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_replace_atomic", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Atomic','atomic')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        link(&pool, actor, "writer").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        save_with(&state, &app, actor, org, project, pick()).await?;
        // The second repository's insert fails after the first one's delete ran.
        sqlx::query("CREATE FUNCTION refuse_three() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.repository_id = 3 THEN RAISE EXCEPTION 'refused'; END IF; RETURN NEW; END $$")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TRIGGER refuse_three BEFORE INSERT ON project_repositories FOR EACH ROW EXECUTE FUNCTION refuse_three()")
            .execute(&pool)
            .await?;
        let both = vec![
            Selected {
                installation_id: 1,
                repository_id: 2,
                base_branch: None,
            },
            Selected {
                installation_id: 1,
                repository_id: 3,
                base_branch: None,
            },
        ];
        assert!(save_with(&state, &app, actor, org, project, both).await.is_err());
        let rows: Vec<(i64, Option<Uuid>)> = sqlx::query_as(
            "SELECT repository_id,added_by FROM project_repositories WHERE project_id=$1",
        )
        .bind(project)
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows, vec![(2, Some(actor))]);
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='project.repositories'",
        )
        .bind(project)
        .fetch_one(&pool)
        .await?;
        assert_eq!(audited, 1);
        Ok(())
    })
    .await
}

fn choose(installation: i64, repositories: &[i64]) -> Vec<Selected> {
    repositories
        .iter()
        .map(|repository_id| Selected {
            installation_id: installation,
            repository_id: *repository_id,
            base_branch: None,
        })
        .collect()
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_member_lists_and_binds_only_what_they_reach() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_reach", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Reach','reach')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // As GitHub listed `two-only` when they linked: acme/two only.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'two-only','{\"1\":[2]}')")
            .bind(actor)
            .bind(fake::user_id("two-only") as i64)
            .execute(&pool)
            .await?;
        let listed = app.authority.repositories(&pool, 1, actor).await?;
        assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);
        let outside = save_with(&state, &app, actor, org, project, choose(1, &[3])).await;
        assert!(
            matches!(&outside, Err(AppError::SourceGitHubReach(message)) if message == "That repository isn't in your last recorded GitHub push-access snapshot."),
            "{outside:?}"
        );
        // Once they unlink, nothing they reached is listed or bound.
        sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
            .bind(actor)
            .execute(&pool)
            .await?;
        let gone = app.authority.repositories(&pool, 1, actor).await;
        assert!(matches!(&gone, Err(AppError::MustLinkGitHub)), "{gone:?}");
        assert!(save_with(&state, &app, actor, org, project, choose(1, &[2])).await.is_err());
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM project_repositories WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
        assert_eq!(rows, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_in_access_mode_only_a_member_linked_there_who_can_push_binds()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_bind_guard_access", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Access','access')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'owner-7','Organization')").bind(org).execute(&pool).await?;
        let (_, api) = GitHub::serve().await?;
        let stand_in = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
        // Another member's link connects 7.
        stand_in.link(Uuid::new_v4());
        let app = stand_in.app(&api);
        let rows = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM project_repositories WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(&pool)
            .await
        };
        // Linked in Studio, but never where the key is held.
        link(&pool, actor, "two-only").await?;
        let unlinked = save_with(&state, &app, actor, org, project, choose(7, &[2])).await;
        assert!(
            matches!(&unlinked, Err(AppError::SourceGitHubReach(message)) if message == "Your GitHub authorization is unavailable."),
            "{unlinked:?}"
        );
        assert_eq!(rows().await?, 0);
        // Linked there as `two-only`, who reached both when linking but can push to acme/two only now.
        stand_in.link_reaching(actor, "two-only", &[2, 3]);
        let refused = save_with(&state, &app, actor, org, project, choose(7, &[2, 3])).await;
        assert!(
            matches!(&refused, Err(AppError::Invalid(message)) if message.contains("write access to acme/three")),
            "{refused:?}"
        );
        assert_eq!(rows().await?, 0);
        save_with(&state, &app, actor, org, project, choose(7, &[2])).await?;
        assert_eq!(rows().await?, 1);
        Ok(())
    })
    .await
}

/// An organization's project with installation 1, the seeded manager, and
/// another member; answers (state, manager, other, org, project).
async fn two_members(
    pool: &PgPool,
    name: &str,
) -> anyhow::Result<(crate::AppState, Uuid, Uuid, Uuid, Uuid)> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let manager: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (other, project) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(other)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
        .bind(project)
        .bind(org)
        .bind(name)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(project).bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(pool).await?;
    Ok((state, manager, other, org, project))
}

async fn bind(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    repository: i64,
    binder: Option<Uuid>,
    base: Option<&str>,
) -> anyhow::Result<()> {
    let name = if repository == 2 {
        "acme/two"
    } else {
        "acme/three"
    };
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by,base_branch) VALUES($1,$2,1,$3,$4,'main',$5,$6)")
        .bind(project)
        .bind(org)
        .bind(repository)
        .bind(name)
        .bind(binder)
        .bind(base)
        .execute(pool)
        .await?;
    Ok(())
}

async fn binders(
    pool: &PgPool,
    project: Uuid,
) -> anyhow::Result<Vec<(i64, Option<Uuid>, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT repository_id,added_by,base_branch FROM project_repositories WHERE project_id=$1 ORDER BY repository_id",
    )
    .bind(project)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_save_changes_only_what_the_manager_changed() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_save_keeps_binders", |pool| async move {
        let (state, manager, other, org, project) = two_members(&pool, "keeps").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // The manager reaches only acme/two; acme/three is the other member's.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'two-only','{\"1\":[2]}')")
            .bind(manager)
            .bind(fake::user_id("two-only") as i64)
            .execute(&pool)
            .await?;
        bind(&pool, org, project, 2, Some(manager), Some("develop")).await?;
        bind(&pool, org, project, 3, Some(other), None).await?;
        // A base-branch change on acme/two, with acme/three submitted as it was.
        let mut picks = choose(1, &[2, 3]);
        picks[0].base_branch = Some("main".into());
        save_with(&state, &app, manager, org, project, picks).await?;
        assert_eq!(
            binders(&pool, project).await?,
            vec![
                (2, Some(manager), Some("main".into())),
                (3, Some(other), None),
            ]
        );
        // Leaving acme/three out removes it; managing the project is enough.
        save_with(&state, &app, manager, org, project, choose(1, &[2])).await?;
        assert_eq!(binders(&pool, project).await?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_kept_repository_moves_only_to_a_connected_installation_the_manager_reaches()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_kept_installation", |pool| async move {
        let (state, manager, other, org, project) = two_members(&pool, "oneaccount").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        bind(&pool, org, project, 2, Some(other), None).await?;
        // acme/two is stored under installation 1; naming it under 7, which this
        // organization did not connect, is refused.
        let refused = save_with(&state, &app, manager, org, project, choose(7, &[2])).await;
        assert!(matches!(&refused, Err(AppError::NotFound)), "{refused:?}");
        assert_eq!(binders(&pool, project).await?, vec![(2, Some(other), None)]);
        // The App was installed again on the account: GitHub gave it installation 7.
        // The manager, who can push there, names the repository and it moves to 7.
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'fixture','Organization')").bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'two-only','{\"7\":[2]}')")
            .bind(manager)
            .bind(fake::user_id("two-only") as i64)
            .execute(&pool)
            .await?;
        // A repository that stays under 1 cannot share the project with one under 7.
        bind(&pool, org, project, 3, Some(other), None).await?;
        let mixed = choose(7, &[2]).into_iter().chain(choose(1, &[3])).collect();
        let refused = save_with(&state, &app, manager, org, project, mixed).await;
        assert!(
            matches!(&refused, Err(AppError::Invalid(message)) if message.contains("one GitHub account per project")),
            "{refused:?}"
        );
        save_with(&state, &app, manager, org, project, choose(7, &[2])).await?;
        let moved: Vec<(i64, i64, Option<Uuid>)> = sqlx::query_as(
            "SELECT installation_id,repository_id,added_by FROM project_repositories WHERE project_id=$1",
        )
        .bind(project)
        .fetch_all(&pool)
        .await?;
        assert_eq!(moved, vec![(7, 2, Some(manager))]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_deleted_binder_is_replaced_by_naming_the_selected_repository()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_take_over", |pool| async move {
        let (state, manager, deleted, org, project) = two_members(&pool, "takeover").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        bind(&pool, org, project, 3, Some(deleted), Some("develop")).await?;
        sqlx::query("DELETE FROM users WHERE id=$1")
            .bind(deleted).execute(&pool).await?;
        let waiting = crate::github::repositories::selected(&pool, Some(&app), org, Some(project)).await?;
        assert_eq!(waiting.repositories.len(), 1);
        assert_eq!(waiting.repositories[0].waiting.map(|why| why.code()), Some("binder_gone"));
        assert_eq!(binders(&pool, project).await?, vec![(3, None, Some("develop".into()))]);

        // One save names the only selected repository, without discarding its branch.
        link(&pool, manager, "writer").await?;
        save_with(&state, &app, manager, org, project, choose(1, &[3])).await?;
        assert_eq!(binders(&pool, project).await?, vec![(3, Some(manager), Some("develop".into()))]);
        let ready = crate::github::repositories::selected(&pool, Some(&app), org, Some(project)).await?;
        assert!(!ready.unavailable);
        assert_eq!(ready.repositories.len(), 1);
        assert!(ready.repositories[0].waiting.is_none());

        // A manager without push access cannot claim even an already-selected row.
        sqlx::query("UPDATE project_repositories SET added_by=NULL WHERE project_id=$1")
            .bind(project).execute(&pool).await?;
        link(&pool, manager, "two-only").await?;
        let mut picks = choose(1, &[3]);
        picks[0].base_branch = Some("main".into());
        let refused = save_with(&state, &app, manager, org, project, picks).await;
        assert!(
            matches!(&refused, Err(AppError::Invalid(message)) if message.contains("write access to acme/three")),
            "{refused:?}"
        );
        assert_eq!(binders(&pool, project).await?, vec![(3, None, Some("develop".into()))]);

        // Naming a repository never replaces a living binder, even without actor push access.
        let survivor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Existing binder')")
            .bind(survivor).execute(&pool).await?;
        sqlx::query("UPDATE project_repositories SET added_by=$2 WHERE project_id=$1")
            .bind(project).bind(survivor).execute(&pool).await?;
        save_with(&state, &app, manager, org, project, choose(1, &[3])).await?;
        assert_eq!(binders(&pool, project).await?, vec![(3, Some(survivor), Some("develop".into()))]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_member_linked_before_reach_was_recorded_reconnects_to_list_and_still_mints()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_null_reach", |pool| async move {
        let (state, manager, _, org, project) = two_members(&pool, "nullreach").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // Linked as `writer` by an earlier build: no reach recorded.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')")
            .bind(manager)
            .bind(fake::USER_ID as i64)
            .execute(&pool)
            .await?;
        bind(&pool, org, project, 2, Some(manager), None).await?;
        // Without recorded authorization, nothing new is listed or chosen.
        let listed = app.authority.repositories(&pool, 1, manager).await;
        assert!(matches!(&listed, Err(AppError::MustLinkGitHub)), "{listed:?}");
        let refused = save_with(&state, &app, manager, org, project, choose(1, &[2, 3])).await;
        assert!(
            matches!(&refused, Err(AppError::SourceGitHubReach(message)) if message == "Your GitHub authorization is unavailable."),
            "{refused:?}"
        );
        // What they already chose keeps minting.
        assert!(matches!(
            crate::github::tokens::rotate(&pool, &app, org, project).await?,
            crate::github::tokens::Rotation::Token { .. }
        ));
        Ok(())
    })
    .await
}
