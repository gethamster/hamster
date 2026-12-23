//! A member links a pull request that already merged on GitHub to its thread.
use super::*;
use crate::{agent_access::Grant, github::repositories::Reach, team_work::status::is_thread_done};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const BRANCH: &str = "edwin/topic";

struct Setup {
    state: AppState,
    pool: sqlx::PgPool,
    /// Creates the threads, so links without joining.
    admin: Uuid,
    writer: Uuid,
    org: Uuid,
    project: Uuid,
    fixture: Arc<Mutex<AdoptFixture>>,
    _app: crate::github::app::TestAppGuard,
}

impl Setup {
    /// A project on `owner/repo`, where every pull request changes a screen without evidence.
    async fn new(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,42,'binder','{\"1\":[9]}')")
            .bind(admin).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;
        let writer = add_member(&pool, org, "Writer", &["read", "git_read", "git_write"]).await?;
        crate::source::changes::cache::set_reach(admin, 9, Reach::Write);
        crate::source::changes::cache::set_reach(writer, 9, Reach::Read);
        let mut open = AdoptFixture::open(HEAD, BRANCH);
        open.body = String::new();
        open.files = vec![
            json!({"filename":"web/src/Banner.tsx","status":"modified","additions":1,"deletions":1,"patch":"@@ -1 +1 @@\n-old\n+new"}),
        ];
        let fixture = Arc::new(Mutex::new(open));
        let (_server, _app) = start_adopt_fixture(fixture.clone()).await?;
        Ok(Self {
            state,
            pool,
            admin,
            writer,
            org,
            project,
            fixture,
            _app,
        })
    }

    async fn thread(&self, title: &str) -> anyhow::Result<Uuid> {
        setup_adopt_thread(
            &self.state,
            &self.pool,
            self.org,
            self.project,
            self.admin,
            title,
            false,
        )
        .await
    }

    /// A new thread the writer joined now, after the fixture's merge time.
    async fn joined(&self, title: &str) -> anyhow::Result<Uuid> {
        let thread = self.thread(title).await?;
        record_join(&self.pool, self.org, self.project, thread, self.writer).await?;
        Ok(thread)
    }

    /// The one pull request GitHub holds now.
    fn pull(&self, number: u64, merged: bool) {
        let mut fixture = self.fixture.lock().unwrap();
        fixture.number = number;
        fixture.merged = merged;
    }

    fn grant(&self, actor: Uuid) -> Grant {
        test_grant(actor, self.org, self.project)
    }

    async fn raise(
        &self,
        actor: Uuid,
        thread: Uuid,
        repository: &str,
        (branch, head): (&str, &str),
        number: Option<u64>,
    ) -> AppResult<Value> {
        crate::source::raise_as_member(
            &self.state,
            &self.grant(actor),
            thread,
            repository.into(),
            branch.into(),
            None,
            head.into(),
            None,
            number.map(|number| number.to_string()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await
    }

    async fn link(&self, actor: Uuid, thread: Uuid, number: u64) -> AppResult<Value> {
        self.raise(actor, thread, "9", (BRANCH, HEAD), Some(number))
            .await
    }

    async fn done(&self, thread: Uuid) -> AppResult<bool> {
        is_thread_done(&self.pool, thread, "discovery", None).await
    }

    async fn links(&self) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM thread_external_changes")
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// The states of the thread's timeline entries about changes, oldest first.
    async fn news(&self, thread: Uuid) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT data->>'state' FROM thread_activity WHERE thread_id=$1 AND kind='change' ORDER BY created_at,id",
        )
        .bind(thread)
        .fetch_all(&self.pool)
        .await?)
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_merged_pull_request_links_and_completes_its_thread() -> anyhow::Result<()> {
    studio_db::test_util::isolated("merged_link_done", |pool| async move {
        let s = Setup::new(pool).await?;
        let thread = s.joined("Merged before the join").await?;
        assert!(!s.done(thread).await?);

        // The facts come from GitHub, a missing screenshot does not refuse landed work, and
        // the join made after the merge no longer holds the thread open.
        s.pull(186, true);
        let linked = s.link(s.writer, thread, 186).await?;
        assert_eq!(linked["changeId"], "github:9:186");
        assert_eq!(linked["state"], "merged");
        assert_eq!(linked["action"], "linked");
        assert_eq!(linked["mergeSha"], MERGE);
        assert_eq!(linked["baseBranch"], "main");
        let merged_at: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT merged_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&s.pool)
                .await?;
        assert_eq!(merged_at.to_rfc3339(), "2026-12-07T00:00:00+00:00");
        assert!(s.done(thread).await?);
        assert!(s.news(thread).await?.is_empty(), "an old merge is no news");
        let read =
            crate::source::change_as_member(&s.state, &s.grant(s.writer), "github:9:186").await?;
        assert_eq!(read["state"], "merged");
        assert_eq!(read["mergeSha"], MERGE);

        // A second person repeats it: one link, still the first linker's, still Done.
        s.link(s.admin, thread, 186).await?;
        let raised_by: Uuid =
            sqlx::query_scalar("SELECT raised_by FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&s.pool)
                .await?;
        assert_eq!(raised_by, s.writer);
        assert!(s.done(thread).await?);
        assert!(s.news(thread).await?.is_empty());

        // An open one beside it holds the thread open, and still needs its evidence.
        s.pull(187, false);
        assert!(matches!(
            s.link(s.writer, thread, 187).await,
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("no evidence")
        ));
        s.fixture.lock().unwrap().body = "Not checked here: fixture.".into();
        assert_eq!(s.link(s.writer, thread, 187).await?["action"], "adopted");
        assert!(!s.done(thread).await?);

        // It merges, and another person's repeat is the first to see it: one entry, the first
        // linker kept, and the thread is Done.
        s.pull(187, true);
        assert_eq!(s.link(s.admin, thread, 187).await?["state"], "merged");
        s.link(s.admin, thread, 187).await?;
        assert_eq!(s.news(thread).await?, ["raised", "merged"]);
        assert!(s.done(thread).await?);

        // A later join is new work.
        record_join(&s.pool, s.org, s.project, thread, s.writer).await?;
        assert!(!s.done(thread).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_merged_link_leaves_closed_and_reopened_threads_as_they_are()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("merged_link_closure", |pool| async move {
        let s = Setup::new(pool).await?;
        s.pull(186, true);

        let closed = s.thread("Closed").await?;
        sqlx::query("INSERT INTO thread_closures(thread_id,state,reason,note,set_by) VALUES($1,'closed','finished','All merged',$2)")
            .bind(closed).bind(s.admin).execute(&s.pool).await?;
        let closure = "SELECT to_jsonb(k) FROM thread_closures k WHERE thread_id=$1";
        let entries = "SELECT count(*) FROM thread_activity WHERE thread_id=$1";
        let before: Value = sqlx::query_scalar(closure).bind(closed).fetch_one(&s.pool).await?;
        let entries_before: i64 =
            sqlx::query_scalar(entries).bind(closed).fetch_one(&s.pool).await?;
        s.link(s.admin, closed, 186).await?;
        let after: Value = sqlx::query_scalar(closure).bind(closed).fetch_one(&s.pool).await?;
        let entries_after: i64 =
            sqlx::query_scalar(entries).bind(closed).fetch_one(&s.pool).await?;
        assert_eq!(after, before);
        assert_eq!(entries_after, entries_before);
        let read = crate::team_work::status(&s.state, s.admin, s.org, closed).await?;
        assert_eq!(read["attention"]["status"]["key"], "closed", "{read}");
        assert_eq!(read["attention"]["status"]["closed"]["reason"], "finished");

        // Reopened after the merge: linking that old merge does not end the new work.
        let reopened = s.thread("Reopened").await?;
        sqlx::query("INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id) VALUES($1,$2,$3,$4,$5,'outcome','{\"state\":\"reopened\"}','reopen')")
            .bind(Uuid::new_v4()).bind(s.org).bind(s.project).bind(reopened).bind(s.admin)
            .execute(&s.pool).await?;
        s.pull(189, true);
        s.link(s.admin, reopened, 189).await?;
        assert!(!s.done(reopened).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_merged_links_race_to_one_row_and_one_thread() -> anyhow::Result<()> {
    studio_db::test_util::isolated("merged_link_race", |pool| async move {
        let s = Setup::new(pool).await?;
        let (one, two) = (s.joined("One").await?, s.joined("Two").await?);

        s.pull(186, true);
        let (a, b) = tokio::join!(s.link(s.writer, one, 186), s.link(s.admin, one, 186));
        assert_eq!(a?["changeId"], b?["changeId"]);
        assert_eq!(s.links().await?, 1);
        assert!(s.news(one).await?.is_empty());

        s.pull(187, true);
        let (a, b) = tokio::join!(s.link(s.writer, one, 187), s.link(s.writer, two, 187));
        let refused = match (a, b) {
            (Ok(_), Err(refused)) | (Err(refused), Ok(_)) => refused,
            other => panic!("one thread takes it and the other is refused: {other:?}"),
        };
        assert!(matches!(
            refused,
            AppError::ConflictWithRecovery { message, .. } if message.contains("already a change on the thread")
        ));
        assert_eq!(s.links().await?, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_merged_link_keeps_every_check_of_a_raise() -> anyhow::Result<()> {
    studio_db::test_util::isolated("merged_link_guards", |pool| async move {
        let s = Setup::new(pool).await?;
        let thread = s.joined("Guarded").await?;
        s.pull(186, true);
        let refusal = |result: AppResult<Value>| match result {
            Err(AppError::ConflictWithRecovery { message, .. }) => message,
            other => panic!("expected a refusal: {other:?}"),
        };

        // The branch and head must be the pull request's own.
        let (moved, writer) = ("f".repeat(40), s.writer);
        let head = s.raise(writer, thread, "9", (BRANCH, &moved), Some(186)).await;
        assert!(refusal(head).contains("is now at"));
        let branch = s.raise(writer, thread, "9", ("edwin/other", HEAD), Some(186)).await;
        assert!(refusal(branch).contains("is not from branch"));
        // Without its number only open pull requests are looked for.
        let unnamed = s.raise(writer, thread, "9", (BRANCH, HEAD), None).await;
        assert!(refusal(unnamed).contains("no open pull request"));

        // A repository of another project, and a fork.
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other).bind(s.org).execute(&s.pool).await?;
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,1,77,'owner/other','main',$3)")
            .bind(other).bind(s.org).bind(s.admin).execute(&s.pool).await?;
        let foreign = s.raise(writer, thread, "77", (BRANCH, HEAD), Some(186)).await;
        assert!(refusal(foreign).contains("no repository"));
        s.fixture.lock().unwrap().head_repo_id = 999;
        assert!(refusal(s.link(writer, thread, 186).await).contains("not between branches"));
        s.fixture.lock().unwrap().head_repo_id = 9;

        // No Write Git, no GitHub access, not joined.
        let reader = add_member(&s.pool, s.org, "Reader", &["read", "git_read"]).await?;
        record_join(&s.pool, s.org, s.project, thread, reader).await?;
        crate::source::changes::cache::set_reach(reader, 9, Reach::Write);
        assert!(matches!(s.link(reader, thread, 186).await, Err(AppError::Forbidden)));
        let stranger = add_member(&s.pool, s.org, "Stranger", &["read", "git_read", "git_write"]).await?;
        assert!(refusal(s.link(stranger, thread, 186).await).contains("not joined"));
        record_join(&s.pool, s.org, s.project, thread, stranger).await?;
        assert!(refusal(s.link(stranger, thread, 186).await).contains("no access"));

        // A delivery sandbox raises new work only.
        let delivery = crate::source::changes::external::adopt_as_delivery(
            &s.state,
            s.admin,
            s.org,
            s.project,
            Adopt {
                operation_id: Uuid::new_v4(),
                thread_id: thread,
                repository_id: "9".into(),
                number: Some("186".into()),
                branch: BRANCH.into(),
                base_branch: None,
                head_sha: HEAD.into(),
                title: None,
                description: None,
                media: Vec::new(),
            },
            false,
        )
        .await;
        assert!(refusal(delivery).contains("already merged"));

        assert_eq!(s.links().await?, 0);
        Ok(())
    })
    .await
}
