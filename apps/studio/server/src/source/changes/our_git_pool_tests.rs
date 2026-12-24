//! Studio's Git work holds no database connection. A merge worker and a pass that brings
//! threads up to date run on a pool of one connection, and a change decided while its
//! thread was pushed ends as it was decided.
use super::integration_tests::{commit, git, http_fixture};
use super::reconcile::{self, Pushed};
use crate::AppState;
use crate::error::AppError;
use crate::source::changes::verdict_blocks_merge;
use crate::source::git::Checkout;
use crate::source::merge::{self, Inputs, Write};
use crate::source::submissions::{Approval, approve_as};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

#[path = "approval_turn_tests.rs"]
mod approval_turn_tests;
#[path = "verdict_claim_tests.rs"]
mod verdict_claim_tests;

#[path = "verdict_sandbox_tests.rs"]
mod verdict_sandbox_tests;

/// Commit `path` with its name as content, so commits of different paths merge cleanly.
fn change(root: &std::path::Path, path: &str) -> anyhow::Result<String> {
    std::fs::write(root.join(path), path)?;
    git(root, &["add", "."])?;
    git(root, &["commit", "--quiet", "-m", path])?;
    git(root, &["rev-parse", "HEAD"])
}

struct Fixture {
    state: AppState,
    pool: sqlx::PgPool,
    repo: PathBuf,
    remote: String,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
    actor: Uuid,
    _root: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_main_update_queues_the_frozen_review() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_refresh_main", main_update_exercise).await
}

async fn main_update_exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, head) = fixture.thread("refresh.md").await?;
    let submission = fixture.submit(thread, &head, "pending").await?;
    let pin = "a".repeat(64);
    let freeze = fixture.frozen(thread, &pin).await?;
    change(&fixture.repo, "new-main.md")?;
    let base = git(&fixture.repo, &["rev-parse", "main"])?;
    let branch = format!("threads/{thread}");
    git(&fixture.repo, &["checkout", "-q", &branch])?;
    git(
        &fixture.repo,
        &["merge", "--quiet", "-m", "Merge main", "main"],
    )?;
    git(&fixture.repo, &["checkout", "-q", "main"])?;
    let merged = fixture.head(thread)?;
    let tree = git(&fixture.repo, &["rev-parse", &format!("{merged}^{{tree}}")])?;
    let checkout = Checkout::fetch(&fixture.remote, "main", &branch).await?;
    let result = reconcile::record_pushed(
        &fixture.state,
        (fixture.project, thread, fixture.repository),
        &checkout,
        (&base, &head),
        (&merged, &tree),
    )
    .await
    .map_err(|e| anyhow::anyhow!("record pushed: {e}"))?;
    assert!(matches!(result, Pushed::Frozen(_)));
    let queued: (String, String) = sqlx::query_as(
        "SELECT desired_head,freeze_id FROM verdict_refresh_jobs WHERE submission_id=$1",
    )
    .bind(submission)
    .fetch_one(&pool)
    .await?;
    assert_eq!(queued, (merged.clone(), freeze));
    // The reviewer's existing Try again action reaches the same queue at the
    // displayed head. Repeated requests share the already queued target.
    for _ in 0..2 {
        let result = super::super::refresh_verdict(
            axum::extract::State(fixture.state.clone()),
            crate::auth::CurrentUser {
                user_id: fixture.actor,
                session_id: Uuid::new_v4(),
            },
            axum::extract::Path((
                fixture.org,
                fixture.project,
                format!("submission:{submission}"),
            )),
            axum::Json(super::super::RefreshInput {
                head_sha: merged.clone(),
            }),
        )
        .await
        .map_err(|error| anyhow::anyhow!("retry request: {error}"))?;
        assert_eq!(result.0["headSha"], merged);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM verdict_refresh_jobs WHERE submission_id=$1")
            .bind(submission)
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 1);
    let old = super::super::refresh_verdict(
        axum::extract::State(fixture.state.clone()),
        crate::auth::CurrentUser {
            user_id: fixture.actor,
            session_id: Uuid::new_v4(),
        },
        axum::extract::Path((
            fixture.org,
            fixture.project,
            format!("submission:{submission}"),
        )),
        axum::Json(super::super::RefreshInput { head_sha: head }),
    )
    .await;
    assert!(old.is_err(), "a retry at an old head must be refused");
    fixture.server.abort();
    Ok(())
}

async fn isolated_main_update() -> anyhow::Result<()> {
    let server = crate::verdict_test_postgres::Server::start()?;
    let schema =
        studio_db::test_util::TestSchema::create_at("verdict_refresh_main", 10, &server.url)
            .await?;
    let result = main_update_exercise(schema.pool()).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
async fn verdict_refresh_finished_delivery_main_update() -> anyhow::Result<()> {
    isolated_main_update().await
}

#[tokio::test]
async fn verdict_refresh_repeated_try_again() -> anyhow::Result<()> {
    isolated_main_update().await
}

impl Fixture {
    async fn new(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        unsafe {
            std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
        }
        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo)?;
        git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
        // Like Our Git, which protects every branch against force-pushes.
        git(&repo, &["config", "receive.denyNonFastForwards", "true"])?;
        commit(&repo, "original")?;
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let (project, repository) = (Uuid::new_v4(), Uuid::new_v4());
        let (remote, server, _) =
            http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Pool','pool')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&pool).await?;
        let git_role = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git fixture',ARRAY['git_read','git_write','git_merge'])")
            .bind(git_role).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(git_role).execute(&pool).await?;
        let key = repository.simple().to_string();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
            .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
            .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
        Ok(Self {
            state,
            pool,
            repo,
            remote,
            org,
            project,
            repository,
            actor,
            _root: root,
            server,
        })
    }

    /// A thread with its own commit on `threads/<id>` from main, and its head.
    async fn thread(&self, name: &str) -> anyhow::Result<(Uuid, String)> {
        let thread = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
            .bind(thread).bind(self.org).bind(self.project).bind(self.actor).bind(json!({"title":name})).execute(&self.pool).await?;
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(self.project)
            .bind(json!([{"provider":"our_git","repositoryId":self.repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":self.remote}])).execute(&self.pool).await?;
        git(
            &self.repo,
            &["checkout", "-q", "-b", &format!("threads/{thread}"), "main"],
        )?;
        let head = change(&self.repo, name)?;
        git(&self.repo, &["checkout", "-q", "main"])?;
        Ok((thread, head))
    }

    /// Record a submission of `thread` at `head` in `state`.
    async fn submit(&self, thread: Uuid, head: &str, state: &str) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        let base = git(&self.repo, &["rev-parse", "main"])?;
        let tree = git(&self.repo, &["rev-parse", &format!("{head}^{{tree}}")])?;
        let approved = state == "approved";
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,approved_by,approved_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,CASE WHEN $10 THEN $8 END,CASE WHEN $10 THEN now() END)")
            .bind(id).bind(self.project).bind(thread).bind(self.repository).bind(base).bind(head).bind(tree).bind(self.actor).bind(state).bind(approved).execute(&self.pool).await?;
        Ok(id)
    }

    async fn row(&self, id: Uuid) -> anyhow::Result<(String, String)> {
        Ok(
            sqlx::query_as("SELECT state,head_sha FROM source_submissions WHERE id=$1")
                .bind(id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    fn head(&self, thread: Uuid) -> anyhow::Result<String> {
        git(&self.repo, &["rev-parse", &format!("threads/{thread}")])
    }

    async fn refs_version(&self) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COALESCE((SELECT version FROM source_repository_refs WHERE full_name='fixture/repo'),0)",
        )
        .fetch_one(&self.pool)
        .await?)
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_git_work_holds_no_database_connection() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_pool_of_one", one_connection).await
}

/// With one connection in the pool, any query made while another is held waits out the
/// acquire timeout: the bump of the refs version is then lost, and a merge fails.
async fn one_connection(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (behind, behind_head) = fixture.thread("behind.md").await?;
    let accepted = fixture.submit(behind, &behind_head, "pending").await?;
    let (approved_thread, approved_head) = fixture.thread("approved.md").await?;
    change(&fixture.repo, "main.md")?;
    let approved = fixture
        .submit(approved_thread, &approved_head, "approved")
        .await?;
    let one = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(pool.connect_options().as_ref().clone())
        .await?;
    let state = AppState {
        pool: one,
        ..fixture.state.clone()
    };

    let version = fixture.refs_version().await?;
    reconcile::pass(&state)
        .await
        .map_err(|e| anyhow::anyhow!("pass: {e}"))?;
    let brought = fixture.head(behind)?;
    let main = git(&fixture.repo, &["rev-parse", "main"])?;
    assert_eq!(
        git(&fixture.repo, &["rev-parse", &format!("{brought}^2")])?,
        main,
        "the thread was brought up to date with main"
    );
    assert_eq!(
        fixture.row(accepted).await?,
        ("pending".to_owned(), brought.clone())
    );
    assert!(
        fixture.refs_version().await? > version,
        "the refs version moved: no query waited behind a held connection"
    );

    // The fixture serves its working copy: main must not be checked out to take a push.
    git(&fixture.repo, &["checkout", "-q", "--detach"])?;
    merge::reconcile(&state)
        .await
        .map_err(|e| anyhow::anyhow!("merge 1: {e}"))?;
    merge::reconcile(&state)
        .await
        .map_err(|e| anyhow::anyhow!("merge 2: {e}"))?;
    assert_eq!(fixture.row(approved).await?.0, "merged");
    let landed = git(&fixture.repo, &["rev-parse", "main"])?;
    assert_eq!(
        git(&fixture.repo, &["rev-parse", &format!("{landed}^2")])?,
        approved_head
    );
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_approval_needs_only_the_connection_it_holds() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_approval", approval_on_one_connection).await
}

/// The approval holds the organization's row, and every other connection may wait for that row.
/// So it must finish with the one connection it has: a thread's own change, and one raised from
/// a member's branch on a thread that checked nothing out.
async fn approval_on_one_connection(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let one = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(3))
        .connect_with(pool.connect_options().as_ref().clone())
        .await?;
    let state = AppState {
        pool: one.clone(),
        authz: std::sync::Arc::new(crate::authz::Authorization::new(one).await?),
        ..fixture.state.clone()
    };
    for (name, raised) in [("own.md", false), ("raised.md", true)] {
        let (thread, head) = fixture.thread(name).await?;
        let submission = fixture.submit(thread, &head, "pending").await?;
        if raised {
            // A member's own branch: names under `threads/` belong to the threads themselves.
            let branch = "member/raised";
            git(&fixture.repo, &["branch", branch, &head])?;
            sqlx::query("UPDATE source_submissions SET source_branch=$2 WHERE id=$1")
                .bind(submission)
                .bind(branch)
                .execute(&pool)
                .await?;
            sqlx::query("DELETE FROM thread_source_bindings WHERE thread_id=$1")
                .bind(thread)
                .execute(&pool)
                .await?;
        }
        let approve = |head_sha: String| {
            approve_as(
                &state,
                fixture.actor,
                fixture.org,
                fixture.project,
                submission,
                Approval { head_sha },
            )
        };
        // As strict as before: only the exact head is approved.
        anyhow::ensure!(
            matches!(
                approve("0".repeat(40)).await,
                Err(AppError::Conflict(_) | AppError::ConflictWithRecovery { .. })
            ),
            "{name}: another head was approved"
        );
        anyhow::ensure!(fixture.row(submission).await?.0 == "pending");
        approve(head.clone())
            .await
            .map_err(|error| anyhow::anyhow!("{name}: {error}"))?;
        anyhow::ensure!(fixture.row(submission).await? == ("approved".to_owned(), head));
        // The next change to the organization gets its row right after.
        let mut next = pool.begin().await?;
        tokio::time::timeout(
            Duration::from_secs(1),
            fixture.state.authz.check_in_tx(
                &mut next,
                fixture.actor,
                fixture.org,
                fixture.project,
                "git_merge",
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("{name}: the approval kept the organization's row"))??;
    }
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_change_decided_during_its_push_ends_as_decided() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_pushed_race", decided_during_push).await
}

/// The pass read the thread's submission, then pushed the thread's merge with main. What
/// it writes after the push follows the row as it is then.
async fn decided_during_push(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, head) = fixture.thread("change.md").await?;
    change(&fixture.repo, "main.md")?;
    let base = git(&fixture.repo, &["rev-parse", "main"])?;
    let branch = format!("threads/{thread}");
    // The push: the thread moves to its merge with main.
    git(&fixture.repo, &["checkout", "-q", &branch])?;
    let subject = format!("Merge main into threads/{thread}");
    git(&fixture.repo, &["merge", "--quiet", "-m", &subject, "main"])?;
    git(&fixture.repo, &["checkout", "-q", "main"])?;
    let merged = fixture.head(thread)?;
    let tree = git(&fixture.repo, &["rev-parse", &format!("{merged}^{{tree}}")])?;
    let record = || async {
        let checkout = Checkout::fetch(&fixture.remote, "main", &branch).await?;
        reconcile::record_pushed(
            &fixture.state,
            (fixture.project, thread, fixture.repository),
            &checkout,
            (&base, &head),
            (&merged, &tree),
        )
        .await
    };

    // Approved at the old head during the push: Our Git refuses to move the thread back, so
    // it keeps the merge, and the merge worker still lands the approved head.
    let approved = fixture.submit(thread, &head, "approved").await?;
    assert_eq!(
        record()
            .await
            .map_err(|e| anyhow::anyhow!("record approved: {e}"))?,
        Pushed::Decided
    );
    assert_eq!(fixture.head(thread)?, merged);
    assert_eq!(
        fixture.row(approved).await?,
        ("approved".into(), head.clone())
    );
    git(&fixture.repo, &["checkout", "-q", "--detach"])?;
    for _ in 0..2 {
        merge::reconcile(&fixture.state)
            .await
            .map_err(|e| anyhow::anyhow!("merge approved: {e}"))?;
    }
    git(&fixture.repo, &["checkout", "-q", "main"])?;
    assert_eq!(fixture.row(approved).await?.0, "merged");
    assert_eq!(git(&fixture.repo, &["rev-parse", "main^2"])?, head);

    // Rejected at the old head: the branch stays in Our Git at the merge commit and the
    // rejection follows it there, so that head stays rejected.
    let rejected = fixture.submit(thread, &head, "rejected").await?;
    assert_eq!(
        record()
            .await
            .map_err(|e| anyhow::anyhow!("record rejected: {e}"))?,
        Pushed::Decided
    );
    assert_eq!(fixture.head(thread)?, merged);
    assert_eq!(
        fixture.row(rejected).await?,
        ("rejected".into(), merged.clone())
    );

    // Accepted again at the old head: it is frozen at the merge, as if it had been
    // accepted before the push.
    git(&fixture.repo, &["branch", "-f", &branch, &merged])?;
    let accepted = fixture.submit(thread, &head, "pending").await?;
    assert_eq!(
        record()
            .await
            .map_err(|e| anyhow::anyhow!("record accepted: {e}"))?,
        Pushed::Frozen(head.clone())
    );
    assert_eq!(
        fixture.row(accepted).await?,
        ("pending".into(), merged.clone())
    );
    assert_eq!(fixture.head(thread)?, merged);

    // A merge worker that lost the row to another writes nothing.
    let (other, other_head) = fixture.thread("other.md").await?;
    let id = fixture.submit(other, &other_head, "approved").await?;
    let read = Inputs {
        head: other_head.clone(),
        merge: None,
    };
    sqlx::query("UPDATE source_submissions SET merge_sha='first' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    merge::apply(&fixture.state, id, &read, Write::Keep("second".into()))
        .await
        .map_err(|e| anyhow::anyhow!("apply: {e}"))?;
    let kept: Option<String> =
        sqlx::query_scalar("SELECT merge_sha FROM source_submissions WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(kept.as_deref(), Some("first"));

    // Two passes at once bring the thread up to date once.
    let (twice, twice_head) = fixture.thread("twice.md").await?;
    change(&fixture.repo, "main-again.md")?;
    let submitted = fixture.submit(twice, &twice_head, "pending").await?;
    let (first, second) = tokio::join!(
        reconcile::pass(&fixture.state),
        reconcile::pass(&fixture.state)
    );
    first.map_err(|e| anyhow::anyhow!("first pass: {e}"))?;
    second.map_err(|e| anyhow::anyhow!("second pass: {e}"))?;
    let brought = fixture.head(twice)?;
    assert_eq!(
        git(&fixture.repo, &["rev-parse", &format!("{brought}^1")])?,
        twice_head,
        "one merge commit on the thread's own head"
    );
    assert_eq!(
        git(&fixture.repo, &["rev-parse", &format!("{brought}^2")])?,
        git(&fixture.repo, &["rev-parse", "main"])?
    );
    assert_eq!(fixture.row(submitted).await?, ("pending".into(), brought));
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_enforce_merges_only_a_change_with_a_clean_verdict() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_enforce", enforced).await
}

impl Fixture {
    /// The delivery behind `thread`, completed, with its contract bound at `pin`.
    async fn delivered(&self, thread: Uuid, pin: &str) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Refresh','Refresh fixture')",
        )
        .bind(thread)
        .execute(&self.pool)
        .await?;
        let (conversation, grant) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conversation).bind(self.org).bind(self.project).bind(thread).bind(self.actor).execute(&self.pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(self.org).bind(thread).bind(self.project).bind(self.actor).bind(thread.to_string()).execute(&self.pool).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'fixture','Refresh',now()+interval '1 hour')")
            .bind(grant).bind(self.actor).bind(self.org).bind(self.project).execute(&self.pool).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,scope_binding) VALUES($1,$2,$3,$4,$5,$6,'refresh-start',repeat('a',64),'completed',$7)")
            .bind(thread).bind(self.org).bind(self.project).bind(conversation).bind(self.actor).bind(grant)
            .bind(json!({"scope":{"contentSha256":pin,"fileId":Uuid::new_v4()},"revision":"original","verdictContract":{}})).execute(&self.pool).await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'refresh')")
            .bind(thread).bind(thread.to_string()).execute(&self.pool).await?;
        Ok(())
    }

    /// `delivered`, with the trusted freeze its Verdict checks run against, and its id.
    async fn frozen(&self, thread: Uuid, pin: &str) -> anyhow::Result<String> {
        self.delivered(thread, pin).await?;
        self.verdict_mode("report").await?;
        let freeze = format!("scope-freeze:{pin}");
        sqlx::query("INSERT INTO team_validation_runs(thread_id,operation_id,generation,member_id,command,exit_code,revisions,environment,started_at,finished_at) VALUES($1,$2,1,$3,$4,0,'{}',$5,now(),now())")
            .bind(thread).bind(&freeze).bind(self.actor)
            .bind(json!(["/sandbox/.system-agent/bin/oss-verdict","freeze"]))
            .bind(json!({"verdictTrusted":true,"verdictScope":pin,"verdictRevision":"original","workingDirectory":"/sandbox/repos/repo","verdictStoreSha256":"b".repeat(64)})).execute(&self.pool).await?;
        Ok(freeze)
    }

    async fn verdict_mode(&self, mode: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM project_variables WHERE project_id=$1 AND name='VERDICT_MODE'")
            .bind(self.project)
            .execute(&self.pool)
            .await?;
        sqlx::query("INSERT INTO project_variables(project_id,name,kind,value) VALUES($1,'VERDICT_MODE','variable',$2)")
            .bind(self.project).bind(mode).execute(&self.pool).await?;
        Ok(())
    }

    /// Record the thread's one trusted Verdict run, at `commit` against its contract now: 0
    /// passes and 1 fails.
    async fn verdict(&self, thread: Uuid, commit: &str, exit: i32) -> anyhow::Result<()> {
        let decision = if exit == 0 { "accept" } else { "reject" };
        let pin = self.contract(thread).await?;
        sqlx::query("DELETE FROM team_validation_runs WHERE thread_id=$1")
            .bind(thread)
            .execute(&self.pool)
            .await?;
        sqlx::query("INSERT INTO team_validation_runs(thread_id,operation_id,generation,member_id,command,exit_code,revisions,environment,started_at,finished_at) VALUES($1,'verdict',1,$2,$3,$4,$5,$6,now(),now())")
            .bind(thread).bind(self.actor).bind(json!(["/sandbox/.system-agent/bin/oss-verdict","run","--contract","contract.json"])).bind(exit)
            .bind(json!({"/sandbox/repos/repo":{"commit":commit,"dirty":false}}))
            .bind(json!({"workingDirectory":"/sandbox/repos/repo","verdictMode":"enforce","verdictTrusted":true,"verdictScope":pin,"verdictRevision":"original","verdictFreeze":format!("scope-freeze:{pin}"),"verdictPayload":{"verdicts":[{"decision":decision}]}}))
            .execute(&self.pool).await?;
        Ok(())
    }

    async fn contract(&self, thread: Uuid) -> anyhow::Result<String> {
        Ok(sqlx::query_scalar(
            "SELECT scope_binding->'scope'->>'contentSha256' FROM team_work WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Change the thread's contract, so a result from before is out of date.
    async fn revise_contract(&self, thread: Uuid, pin: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE team_work SET scope_binding=jsonb_set(scope_binding,'{scope,contentSha256}',to_jsonb($2::text)) WHERE thread_id=$1")
            .bind(thread).bind(pin).execute(&self.pool).await?;
        Ok(())
    }

    async fn approve(&self, id: Uuid, head: &str) -> crate::error::AppResult<serde_json::Value> {
        let input = Approval {
            head_sha: head.into(),
        };
        approve_as(&self.state, self.actor, self.org, self.project, id, input).await
    }

    /// Run the merge worker twice: it keeps the merge commit, then pushes or refuses it.
    async fn merge(&self) -> anyhow::Result<()> {
        for _ in 0..2 {
            merge::reconcile(&self.state)
                .await
                .map_err(|e| anyhow::anyhow!("merge: {e}"))?;
        }
        Ok(())
    }
}

/// Where the project enforces Verdict, an approval is refused unless the change's Verdict is
/// clean, and an approved change whose Verdict stops being clean returns for approval, not
/// merged. A project that only reports merges either way.
async fn enforced(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    fixture.verdict_mode("enforce").await?;
    let (thread, head) = fixture.thread("change.md").await?;
    fixture.delivered(thread, &"a".repeat(64)).await?;
    let id = fixture.submit(thread, &head, "pending").await?;
    // The fixture serves its working copy: main must not be checked out to take a push.
    git(&fixture.repo, &["checkout", "-q", "--detach"])?;
    let main = git(&fixture.repo, &["rev-parse", "main"])?;
    let refused = |case: &'static str| {
        let (fixture, head) = (&fixture, head.as_str());
        async move {
            match fixture.approve(id, head).await {
                Err(AppError::ConflictWithRecovery { message, recovery }) => {
                    assert_eq!(message, "Merge waits for the contract to pass.", "{case}");
                    assert_eq!(recovery, "Review the evidence in Hamster.", "{case}");
                }
                other => panic!("{case}: expected a refusal, got {other:?}"),
            }
            assert_eq!(fixture.row(id).await?.0, "pending", "{case}");
            anyhow::Ok(())
        }
    };
    refused("not run").await?;
    fixture.verdict(thread, &head, 1).await?;
    refused("failed").await?;
    fixture.verdict(thread, &main, 0).await?;
    refused("out of date").await?;

    // A caller without merge access learns nothing of which changes exist.
    let stranger = Uuid::new_v4();
    for id in [id, Uuid::new_v4()] {
        let input = Approval {
            head_sha: head.clone(),
        };
        let refused = approve_as(
            &fixture.state,
            stranger,
            fixture.org,
            fixture.project,
            id,
            input,
        )
        .await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
    }

    // Approved while clean, then out of date before the merge worker reaches it.
    fixture.verdict(thread, &head, 0).await?;
    for (at, blocked) in [(&head, false), (&main, true)] {
        let (state, actor, org) = (&fixture.state, fixture.actor, fixture.org);
        assert_eq!(
            verdict_blocks_merge(state, actor, org, fixture.project, id, at)
                .await
                .map_err(|e| anyhow::anyhow!("read: {e}"))?,
            blocked,
            "a clean Verdict counts only for its own head"
        );
    }
    // The merge worker reads as the approver. One who has since lost access changes what the
    // read links to, not its answer, so the read never fails for them.
    let removed = verdict_blocks_merge(
        &fixture.state,
        stranger,
        fixture.org,
        fixture.project,
        id,
        &head,
    )
    .await;
    assert!(matches!(removed, Ok(false)), "{removed:?}");
    fixture
        .approve(id, &head)
        .await
        .map_err(|e| anyhow::anyhow!("approve: {e}"))?;
    assert_eq!(fixture.row(id).await?.0, "approved");
    fixture.revise_contract(thread, &"b".repeat(64)).await?;
    fixture.merge().await?;
    let cleared: bool = sqlx::query_scalar(
        "SELECT approved_by IS NULL AND approved_at IS NULL AND merge_sha IS NULL FROM source_submissions WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    assert!(cleared, "the approval and its unpushed merge are gone");
    let told: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT data FROM thread_activity WHERE thread_id=$1 AND subject_id=$2 AND actor_id IS NULL",
    )
    .bind(thread)
    .bind(format!("submission:{id}"))
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        told.len(),
        1,
        "the thread says the change returned: {told:?}"
    );
    assert_eq!(told[0]["state"], "updated");
    assert_eq!(told[0]["returned"], true);
    assert_eq!(told[0]["headSha"], head);
    assert_eq!(git(&fixture.repo, &["rev-parse", "main"])?, main);
    refused("returned for approval").await?;

    fixture.verdict(thread, &head, 0).await?;
    fixture
        .approve(id, &head)
        .await
        .map_err(|e| anyhow::anyhow!("approve clean: {e}"))?;
    fixture.merge().await?;
    assert_eq!(fixture.row(id).await?.0, "merged");
    assert_eq!(git(&fixture.repo, &["rev-parse", "main^2"])?, head);

    fixture.verdict_mode("report").await?;
    git(&fixture.repo, &["checkout", "-q", "main"])?;
    let (thread, head) = fixture.thread("reported.md").await?;
    fixture.delivered(thread, &"a".repeat(64)).await?;
    let id = fixture.submit(thread, &head, "pending").await?;
    git(&fixture.repo, &["checkout", "-q", "--detach"])?;
    fixture.verdict(thread, &head, 1).await?;
    fixture
        .approve(id, &head)
        .await
        .map_err(|e| anyhow::anyhow!("approve reported: {e}"))?;
    fixture.merge().await?;
    assert_eq!(fixture.row(id).await?.0, "merged");
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_change_emptied_by_its_bring_up_closes_itself() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_emptied", emptied_by_bring_up).await
}

/// Run `record_pushed` for `thread`, whose branch was moved from `head` to its latest commit
/// after `base` was merged into it.
async fn record_bring_up(
    fixture: &Fixture,
    thread: Uuid,
    (base, head): (&str, &str),
) -> anyhow::Result<Pushed> {
    let merged = fixture.head(thread)?;
    let tree = git(&fixture.repo, &["rev-parse", &format!("{merged}^{{tree}}")])?;
    let branch = format!("threads/{thread}");
    let checkout = Checkout::fetch(&fixture.remote, "main", &branch)
        .await
        .map_err(|e| anyhow::anyhow!("fetch: {e}"))?;
    reconcile::record_pushed(
        &fixture.state,
        (fixture.project, thread, fixture.repository),
        &checkout,
        (base, head),
        (&merged, &tree),
    )
    .await
    .map_err(|e| anyhow::anyhow!("record: {e}"))
}

/// The note on the thread's "merged" entry for a change, when one was recorded.
async fn merged_entry(
    pool: &sqlx::PgPool,
    submission: Uuid,
) -> anyhow::Result<Option<Option<String>>> {
    Ok(sqlx::query_scalar("SELECT data->>'note' FROM thread_activity WHERE subject_kind='change' AND subject_id=$1 AND data->>'state'='merged'")
        .bind(format!("submission:{submission}"))
        .fetch_optional(pool)
        .await?)
}

/// A thread's change whose content reached main through another change: bringing it up to
/// date leaves an empty diff, so it is recorded merged, with a note that names no change,
/// instead of coming back for approval.
async fn emptied_by_bring_up(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, head) = fixture.thread("same.md").await?;
    let submitted = fixture.submit(thread, &head, "pending").await?;
    // The same content lands on main through another change.
    let (other, other_head) = fixture.thread("same.md").await?;
    fixture.submit(other, &other_head, "merged").await?;
    git(
        &fixture.repo,
        &["merge", "--quiet", "--ff-only", &other_head],
    )?;
    let base = git(&fixture.repo, &["rev-parse", "main"])?;
    let branch = format!("threads/{thread}");
    git(&fixture.repo, &["checkout", "-q", &branch])?;
    let subject = format!("Merge main into threads/{thread}");
    git(&fixture.repo, &["merge", "--quiet", "-m", &subject, "main"])?;
    git(&fixture.repo, &["checkout", "-q", "main"])?;
    let pushed = record_bring_up(&fixture, thread, (&base, &head)).await?;
    assert_eq!(pushed, Pushed::Emptied(head.clone()));
    assert_eq!(fixture.row(submitted).await?.0, "merged");
    let note = merged_entry(&pool, submitted).await?.flatten();
    assert_eq!(
        note.as_deref(),
        Some("Nothing left to merge: the base branch already has this change's content.")
    );
    assert!(
        !note.is_some_and(|note| note.contains("submission:")),
        "the note names no change"
    );
    fixture.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_that_deletes_its_own_work_is_not_recorded_merged() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("our_git_deleted_own_work", deleted_own_work).await
}

/// A thread adds a file, an unrelated change merges, and the thread merges main and deletes
/// its own file: its tree equals main's although its work never landed, so the change stays
/// pending and no merged entry is recorded.
async fn deleted_own_work(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, head) = fixture.thread("mine.md").await?;
    let submitted = fixture.submit(thread, &head, "pending").await?;
    let (other, other_head) = fixture.thread("other.md").await?;
    fixture.submit(other, &other_head, "merged").await?;
    git(
        &fixture.repo,
        &["merge", "--quiet", "--ff-only", &other_head],
    )?;
    let base = git(&fixture.repo, &["rev-parse", "main"])?;
    let branch = format!("threads/{thread}");
    git(&fixture.repo, &["checkout", "-q", &branch])?;
    let subject = format!("Merge main into threads/{thread}");
    git(&fixture.repo, &["merge", "--quiet", "-m", &subject, "main"])?;
    git(&fixture.repo, &["rm", "--quiet", "mine.md"])?;
    git(
        &fixture.repo,
        &["commit", "--quiet", "-m", "Remove mine.md"],
    )?;
    git(&fixture.repo, &["checkout", "-q", "main"])?;
    let merged = fixture.head(thread)?;
    let tree = git(&fixture.repo, &["rev-parse", &format!("{merged}^{{tree}}")])?;
    assert_eq!(
        tree,
        git(&fixture.repo, &["rev-parse", "main^{tree}"])?,
        "the thread's tree equals main's"
    );
    let pushed = record_bring_up(&fixture, thread, (&base, &head)).await?;
    assert_eq!(pushed, Pushed::Frozen(head.clone()));
    assert_ne!(fixture.row(submitted).await?.0, "merged");
    assert_eq!(merged_entry(&pool, submitted).await?, None);
    fixture.server.abort();
    Ok(())
}
