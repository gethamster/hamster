//! Coordination of checks-only Verdict work for one review.
//!
//! A running check cannot be cancelled safely: its evidence remains historical. Requests
//! received during it collapse into one desired head, which is reconsidered when it ends.
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub head: String,
    pub freeze: String,
}

/// Why a check whose thread has no sandbox left does not run, as people read it on the change
/// and as "Try again" answers it.
pub(crate) const NO_SANDBOX: &str =
    "The delivery sandbox was deleted, so this check cannot run again.";

/// Why a check that its sandbox began and did not end gave no result.
pub(crate) const INTERRUPTED: &str = "The Verdict check was interrupted. Try again.";

/// What a request to check the current head came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Queued {
    /// The check waits for the thread's sandbox, which is awake or was asked to wake. The wake
    /// may itself wait for a place; the check then waits with it.
    Waits,
    /// The thread's sandbox is deleted: the check failed with `NO_SANDBOX`.
    NoSandbox,
    /// The check has no trusted contract to run against, or Verdict is off.
    Refused,
    /// The check kept failing for one cause, so this merge of main does not start it.
    Rests,
}

/// What asks for a check of the current head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ask<'a> {
    /// A person who chose "Try again".
    Person,
    /// Studio merged main into the change, whose head was this one.
    Merge(&'a str),
    /// Anything else.
    Head,
}

/// After this many failures in a row for one cause, a merge of main starts the check again
/// only `REST` after the last one ended.
const REPEATS: i64 = 3;
const REST: &str = "6 hours";

/// Why a check gave no result, as people read it: the cause, and once it repeats, that the
/// check waits.
fn shown(count: i64, cause: &str) -> String {
    let text = if count < REPEATS {
        cause.to_owned()
    } else {
        format!(
            "This check failed {count} times for the same reason. Hamster tries again after a later merge into main. “Try again” starts it at once. {cause}"
        )
    };
    text.chars().take(500).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Ordinary Studio builds do not ship the delivery sandbox's optional executable.
    /// An explicit fixture path is authoritative, even if it is broken.
    pub(crate) fn test_binary() -> std::io::Result<Option<std::path::PathBuf>> {
        if let Some(binary) = std::env::var_os("OSS_VERDICT_TEST_BINARY") {
            return std::fs::canonicalize(binary).map(Some);
        }
        let bundled = std::path::PathBuf::from("/sandbox/.system-agent/bin/oss-verdict");
        Ok(bundled.try_exists()?.then_some(bundled))
    }

    /// A single successful obligation, in the agent's judgment and stored report formats.
    pub(crate) fn accepted_payload(head: &str, pin: &str) -> Value {
        let verdict = json!({"id":1,"decision":"accept","artifact_digest":head,
            "obligations":[{"obligation_id":"work","state":"supported","evidence_ids":[1]}]});
        let report = json!({"verdict":verdict,
            "contract":{"digest":pin,"version":1,"obligations":[{"id":"work",
                "claim":"The work exists.","falsifier":"The file is missing.","mandatory":true}]},
            "evidence":[{"id":1,"observation":{"result":"pass","exit_code":0,"output_tail":"PASS"}}]});
        json!({"verdicts":[verdict],"reports":[report]})
    }

    #[tokio::test]
    async fn verdict_coverage_refresh_without_receipt_retains_reason() -> anyhow::Result<()> {
        let server = crate::verdict_test_postgres::Server::start()?;
        claim_exercise(&server.url).await
    }

    #[tokio::test]
    #[ignore = "requires an isolated TEST_DATABASE_URL"]
    async fn postgres_refresh_claim_requires_the_original_receipt_and_pending_review()
    -> anyhow::Result<()> {
        let url = std::env::var("TEST_DATABASE_URL")?;
        claim_exercise(&url).await
    }

    async fn claim_exercise(url: &str) -> anyhow::Result<()> {
        let schema = studio_db::test_util::TestSchema::empty_at("verdict_claim", 2, url).await?;
        let pool = schema.pool();
        sqlx::raw_sql("CREATE TABLE source_submissions(id uuid PRIMARY KEY,thread_id uuid,project_id uuid,repository_id uuid,state text,head_sha text);
            CREATE TABLE team_work(thread_id uuid,scope_binding jsonb,state text);
            CREATE TABLE thread_source_bindings(thread_id uuid,checkout_paths jsonb,repositories jsonb);
            CREATE TABLE our_git_repositories(id uuid,full_name text);
            CREATE TABLE project_variables(project_id uuid,name text,environment text,kind text,value text);
            CREATE TABLE team_validation_runs(thread_id uuid,operation_id text,command jsonb,exit_code bigint,missing_toolchain text,environment jsonb);
            CREATE TABLE team_delivery_environments(thread_id uuid,phase text,sandbox_id text,sandbox_name text,route_url text,retire_reason text,lost_reason text,wake_requested_at timestamptz,updated_at timestamptz);")
            .execute(&pool).await?;
        jobs_table(&pool).await?;
        let (submission, thread, project, repo, binding) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let pin = "a".repeat(64);
        let freeze = format!("scope-freeze:{pin}");
        sqlx::query("INSERT INTO source_submissions VALUES($1,$2,$3,$4,'pending','head')")
            .bind(submission)
            .bind(thread)
            .bind(project)
            .bind(repo)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO team_work VALUES($1,$2,'completed')")
            .bind(thread)
            .bind(json!({"scope":{"contentSha256":pin},"revision":"original","verdictContract":{}}))
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO thread_source_bindings VALUES($1,'{}','[{}]')")
            .bind(thread)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories VALUES($1,'fixture/repo')")
            .bind(repo)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO project_variables VALUES($1,'VERDICT_MODE','','variable','report')",
        )
        .bind(project)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO team_validation_runs VALUES($1,$2,$3,0,NULL,$4)")
            .bind(thread).bind(&freeze).bind(json!(["/sandbox/.system-agent/bin/oss-verdict","freeze"]))
            .bind(json!({"verdictTrusted":true,"verdictScope":pin,"verdictRevision":"original","workingDirectory":"/sandbox/repos/repo","verdictStoreSha256":"b".repeat(64)})).execute(&pool).await?;
        let mut tx = pool.begin().await?;
        assert_eq!(
            queue_current(&mut tx, submission, false).await?,
            Queued::Waits
        );
        let (target, attempt) = claim(&mut tx, submission, binding).await?.expect("claim");
        assert_eq!(
            target,
            Target {
                head: "head".into(),
                freeze
            }
        );
        assert!(claim(&mut tx, submission, binding).await?.is_none());
        for head in ["middle", "latest", "latest"] {
            sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
                .bind(submission)
                .bind(head)
                .execute(&mut *tx)
                .await?;
            assert_eq!(
                queue_current(&mut tx, submission, true).await?,
                Queued::Waits
            );
        }
        assert!(finish_claim(&mut tx, submission, &target, attempt).await?);
        let (newest, newest_attempt) = claim(&mut tx, submission, binding)
            .await?
            .expect("newest claim");
        assert_eq!(newest.head, "latest");
        assert_eq!(newest.freeze, target.freeze);
        assert!(!finish_claim(&mut tx, submission, &target, attempt).await?);
        assert!(finish_claim(&mut tx, submission, &newest, newest_attempt).await?);
        sqlx::query("UPDATE source_submissions SET state='merged' WHERE id=$1")
            .bind(submission)
            .execute(&mut *tx)
            .await?;
        assert_eq!(
            queue_current(&mut tx, submission, false).await?,
            Queued::Refused
        );
        assert!(claim(&mut tx, submission, binding).await?.is_none());
        sqlx::query("UPDATE source_submissions SET state='pending' WHERE id=$1")
            .bind(submission)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE project_variables SET value='off'")
            .execute(&mut *tx)
            .await?;
        assert_eq!(
            queue_current(&mut tx, submission, false).await?,
            Queued::Refused
        );
        sqlx::query("UPDATE project_variables SET value='enforce'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE team_validation_runs SET environment=jsonb_set(environment,'{verdictRevision}', $1)")
            .bind(json!("different"))
            .execute(&mut *tx).await?;
        assert_eq!(
            queue_current(&mut tx, submission, false).await?,
            Queued::Refused
        );
        let mismatch: Option<String> =
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(submission)
                .fetch_one(&mut *tx)
                .await?;
        assert!(mismatch.unwrap().contains("receipt revision"));
        sqlx::query("DELETE FROM team_validation_runs")
            .execute(&mut *tx)
            .await?;
        assert_eq!(
            queue_current(&mut tx, submission, false).await?,
            Queued::Refused
        );
        let failure: Option<String> =
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(submission)
                .fetch_one(&mut *tx)
                .await?;
        assert!(failure.unwrap().contains("receipt is missing"));
        assert!(claim(&mut tx, submission, binding).await?.is_none());
        tx.commit().await?;
        pool.close().await;
        schema.drop().await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires an isolated TEST_DATABASE_URL"]
    async fn postgres_queue_coalesces_and_drops_finished_reviews() -> anyhow::Result<()> {
        let url = std::env::var("TEST_DATABASE_URL")?;
        queue_exercise(&url).await
    }

    async fn queue_exercise(url: &str) -> anyhow::Result<()> {
        let schema = studio_db::test_util::TestSchema::empty_at("verdict_refresh", 2, url).await?;
        let pool = schema.pool();
        sqlx::query("CREATE TABLE source_submissions (id uuid PRIMARY KEY, state text NOT NULL, head_sha text NOT NULL)")
            .execute(&pool).await?;
        jobs_table(&pool).await?;
        let id = uuid::Uuid::new_v4();
        let attempt = uuid::Uuid::new_v4();
        let binding = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO source_submissions VALUES($1,'pending','first')")
            .bind(id)
            .execute(&pool)
            .await?;
        let first = target("first");
        let mut tx = pool.begin().await?;
        queue(&mut tx, id, &first, Ask::Head).await?;
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=$2,running_freeze_id=$3,running_attempt=$4,running_binding=$5 WHERE submission_id=$1")
            .bind(id).bind(&first.head).bind(&first.freeze).bind(attempt).bind(binding)
            .execute(&mut *tx).await?;
        for head in ["middle", "latest", "latest"] {
            sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
                .bind(id)
                .bind(head)
                .execute(&mut *tx)
                .await?;
            queue(&mut tx, id, &target(head), Ask::Person).await?;
        }
        assert!(finish_claim(&mut tx, id, &first, attempt).await?);
        let row: (String, Option<String>, i64) = sqlx::query_as(
            "SELECT desired_head,running_head,(SELECT count(*) FROM verdict_refresh_jobs) FROM verdict_refresh_jobs WHERE submission_id=$1",
        ).bind(id).fetch_one(&mut *tx).await?;
        assert_eq!(row, ("latest".into(), None, 1));
        assert!(!finish_claim(&mut tx, id, &first, attempt).await?);
        let next = target("latest");
        let next_attempt = uuid::Uuid::new_v4();
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=$2,running_freeze_id=$3,running_attempt=$4,running_binding=$5 WHERE submission_id=$1")
            .bind(id).bind(&next.head).bind(&next.freeze).bind(next_attempt).bind(binding)
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE source_submissions SET state='merged' WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        assert!(finish_claim(&mut tx, id, &next, next_attempt).await?);
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM verdict_refresh_jobs")
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(remaining, 0);
        sqlx::query("UPDATE source_submissions SET state='pending' WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        queue(&mut tx, id, &next, Ask::Head).await?;
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=$2,running_freeze_id=$3,running_attempt=$4,running_binding=$5 WHERE submission_id=$1")
            .bind(id).bind(&next.head).bind(&next.freeze).bind(next_attempt).bind(binding)
            .execute(&mut *tx).await?;
        assert!(fail_claim(&mut tx, id, &next, next_attempt, &"x".repeat(600)).await?);
        queue(&mut tx, id, &next, Ask::Head).await?;
        let failure: Option<String> =
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(failure.unwrap().chars().count(), 500);
        queue(&mut tx, id, &next, Ask::Person).await?;
        let failure: Option<String> =
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(failure, None);
        tx.commit().await?;
        pool.close().await;
        schema.drop().await?;
        Ok(())
    }

    /// The job table alone, as its migrations make it.
    async fn jobs_table(pool: &sqlx::PgPool) -> anyhow::Result<()> {
        for migration in [
            include_str!(
                "../../../crates/studio-db/migrations/20261217234404_verdict_refresh_jobs.sql"
            ),
            include_str!(
                "../../../crates/studio-db/migrations/20261230005855_verdict_refresh_repeats.sql"
            ),
        ] {
            sqlx::query(migration).execute(pool).await?;
        }
        Ok(())
    }

    fn target(head: &str) -> Target {
        Target {
            head: head.into(),
            freeze: "original-freeze".into(),
        }
    }

    #[tokio::test]
    async fn verdict_refresh_same_cause_rests_after_three_failures() -> anyhow::Result<()> {
        let server = crate::verdict_test_postgres::Server::start()?;
        repeats_exercise(&server.url).await
    }

    #[tokio::test]
    #[ignore = "requires an isolated TEST_DATABASE_URL"]
    async fn postgres_a_check_failing_for_one_cause_rests() -> anyhow::Result<()> {
        repeats_exercise(&std::env::var("TEST_DATABASE_URL")?).await
    }

    /// Main moves the change again and again, and the check ends the same way each time.
    async fn repeats_exercise(url: &str) -> anyhow::Result<()> {
        let schema = studio_db::test_util::TestSchema::empty_at("verdict_repeats", 2, url).await?;
        let pool = schema.pool();
        sqlx::query("CREATE TABLE source_submissions (id uuid PRIMARY KEY, state text NOT NULL, head_sha text NOT NULL)")
            .execute(&pool).await?;
        jobs_table(&pool).await?;
        let mut tx = pool.begin().await?;

        let id = failed_three_times(&mut tx).await?;
        let failure = failure_of(&mut tx, id).await?.unwrap();
        assert_eq!(
            failure,
            "This check failed 3 times for the same reason. Hamster tries again after a later merge into main. “Try again” starts it at once. no access"
        );
        // Main moves twice more: the check rests at each new head and still says why.
        for (from, head) in [("m3", "m4"), ("m4", "m5")] {
            assert!(!queue(&mut tx, id, &target(head), Ask::Merge(from)).await?);
            assert_eq!(failure_of(&mut tx, id).await?.as_ref(), Some(&failure));
        }
        // Six hours after the last failure one merge starts it, and one failure more rests it.
        later(&mut tx, id).await?;
        assert!(queue(&mut tx, id, &target("m6"), Ask::Merge("m5")).await?);
        run(&mut tx, id, "m6", Some("no access")).await?;
        assert!(
            failure_of(&mut tx, id)
                .await?
                .unwrap()
                .contains("failed 4 times")
        );
        assert!(!queue(&mut tx, id, &target("m7"), Ask::Merge("m6")).await?);

        // Each of these starts the count again, so the next merge starts the check.
        let id = failed_three_times(&mut tx).await?;
        assert!(
            queue(&mut tx, id, &target("m3"), Ask::Person).await?,
            "try again"
        );
        assert_counts_again(&mut tx, id, "m3").await?;

        let id = failed_three_times(&mut tx).await?;
        assert!(
            queue(&mut tx, id, &target("m4"), Ask::Merge("pushed")).await?,
            "main was merged into a commit somebody pushed"
        );
        assert_counts_again(&mut tx, id, "m4").await?;

        let id = failed_three_times(&mut tx).await?;
        let contract = Target {
            freeze: "another-freeze".into(),
            ..target("m4")
        };
        assert!(
            queue(&mut tx, id, &contract, Ask::Merge("m3")).await?,
            "contract"
        );

        let id = failed_three_times(&mut tx).await?;
        later(&mut tx, id).await?;
        queue(&mut tx, id, &target("m4"), Ask::Merge("m3")).await?;
        run(&mut tx, id, "m4", Some("other cause")).await?;
        assert_eq!(failure_of(&mut tx, id).await?.unwrap(), "other cause");
        assert!(
            queue(&mut tx, id, &target("m5"), Ask::Merge("m4")).await?,
            "cause"
        );

        let id = failed_three_times(&mut tx).await?;
        later(&mut tx, id).await?;
        queue(&mut tx, id, &target("m4"), Ask::Merge("m3")).await?;
        // Main moves while the check runs, and the check gives a result.
        begin(&mut tx, id, "m4").await?;
        queue(&mut tx, id, &target("m5"), Ask::Merge("m4")).await?;
        end(&mut tx, id, "m4", None).await?;
        assert_eq!(failure_of(&mut tx, id).await?, None, "result");
        assert_counts_again(&mut tx, id, "m5").await?;

        // Main moves while the third attempt runs: its failure rests the newer head too.
        let id = failed(&mut tx, 2).await?;
        queue(&mut tx, id, &target("m3"), Ask::Merge("m2")).await?;
        begin(&mut tx, id, "m3").await?;
        queue(&mut tx, id, &target("m4"), Ask::Merge("m3")).await?;
        end(&mut tx, id, "m3", Some("no access")).await?;
        assert!(
            failure_of(&mut tx, id)
                .await?
                .unwrap()
                .contains("failed 3 times")
        );

        tx.commit().await?;
        pool.close().await;
        schema.drop().await?;
        Ok(())
    }

    type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

    async fn failed_three_times(tx: &mut Tx<'_>) -> anyhow::Result<uuid::Uuid> {
        failed(tx, 3).await
    }

    /// A review whose check failed at `m1` to `m<times>`, each the last one plus main.
    async fn failed(tx: &mut Tx<'_>, times: u32) -> anyhow::Result<uuid::Uuid> {
        let id = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO source_submissions VALUES($1,'pending','m0')")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        for time in 1..=times {
            let from = format!("m{}", time - 1);
            let head = format!("m{time}");
            assert!(
                queue(tx, id, &target(&head), Ask::Merge(&from)).await?,
                "{head}"
            );
            run(tx, id, &head, Some("no access")).await?;
            let repeats = failure_of(tx, id).await?.unwrap() != "no access";
            assert_eq!(repeats, time >= 3, "{head}");
        }
        Ok(id)
    }

    /// The count began again: two more failures at merges of main do not rest the check.
    async fn assert_counts_again(
        tx: &mut Tx<'_>,
        id: uuid::Uuid,
        head: &str,
    ) -> anyhow::Result<()> {
        run(tx, id, head, Some("no access")).await?;
        assert!(queue(tx, id, &target("n1"), Ask::Merge(head)).await?);
        run(tx, id, "n1", Some("no access")).await?;
        assert!(queue(tx, id, &target("n2"), Ask::Merge("n1")).await?);
        Ok(())
    }

    async fn failure_of(tx: &mut Tx<'_>, id: uuid::Uuid) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?,
        )
    }

    /// The last failure was more than six hours ago.
    async fn later(tx: &mut Tx<'_>, id: uuid::Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE verdict_refresh_jobs SET repeated_at=now()-interval '361 minutes' WHERE submission_id=$1")
            .bind(id).execute(&mut **tx).await?;
        Ok(())
    }

    /// One attempt at `head`: with a cause it fails, else it gives a result.
    async fn run(
        tx: &mut Tx<'_>,
        id: uuid::Uuid,
        head: &str,
        cause: Option<&str>,
    ) -> anyhow::Result<()> {
        begin(tx, id, head).await?;
        end(tx, id, head, cause).await
    }

    async fn begin(tx: &mut Tx<'_>, id: uuid::Uuid, head: &str) -> anyhow::Result<()> {
        sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
            .bind(id)
            .bind(head)
            .execute(&mut **tx)
            .await?;
        let begun = sqlx::query("UPDATE verdict_refresh_jobs SET running_head=desired_head,running_freeze_id=freeze_id,running_attempt=$2,running_binding=$2 WHERE submission_id=$1 AND desired_head=$3 AND failure IS NULL")
            .bind(id).bind(id).bind(head).execute(&mut **tx).await?;
        anyhow::ensure!(begun.rows_affected() == 1, "no check waits at {head}");
        Ok(())
    }

    async fn end(
        tx: &mut Tx<'_>,
        id: uuid::Uuid,
        head: &str,
        cause: Option<&str>,
    ) -> anyhow::Result<()> {
        // The change is at the newest head Studio asked for.
        sqlx::query("UPDATE source_submissions s SET head_sha=j.desired_head FROM verdict_refresh_jobs j WHERE j.submission_id=s.id AND s.id=$1")
            .bind(id).execute(&mut **tx).await?;
        let ended = match cause {
            Some(cause) => fail_claim(tx, id, &target(head), id, cause).await?,
            None => finish_claim(tx, id, &target(head), id).await?,
        };
        anyhow::ensure!(ended, "the attempt at {head} was not running");
        Ok(())
    }

    #[tokio::test]
    async fn verdict_refresh_slow_two_advances() -> anyhow::Result<()> {
        let server = crate::verdict_test_postgres::Server::start()?;
        queue_exercise(&server.url).await?;
        claim_exercise(&server.url).await
    }

    #[tokio::test]
    async fn verdict_refresh_review_ended() -> anyhow::Result<()> {
        let server = crate::verdict_test_postgres::Server::start()?;
        queue_exercise(&server.url).await?;
        claim_exercise(&server.url).await
    }

    #[tokio::test]
    async fn verdict_refresh_unavailable_and_bounded() -> anyhow::Result<()> {
        let server = crate::verdict_test_postgres::Server::start()?;
        queue_exercise(&server.url).await?;
        claim_exercise(&server.url).await
    }

    #[tokio::test]
    async fn verdict_refresh_checks_only() -> anyhow::Result<()> {
        let binary = test_binary()?;
        let server = crate::verdict_test_postgres::Server::start()?;
        let schema =
            studio_db::test_util::TestSchema::create_at("checks_only", 1, &server.url).await?;
        let result = crate::team_work::check_refresh_completion(schema.pool()).await;
        schema.drop().await?;
        drop(server);
        result?;

        // In a delivery sandbox also exercise the worker's checkout, replay and
        // real contract freeze in the agent's own test target.
        if let Some(binary) = binary {
            check_delivery_worker(&binary)?;
        }
        Ok(())
    }

    fn check_delivery_worker(binary: &std::path::Path) -> anyhow::Result<()> {
        let manifest =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../agent/Cargo.toml");
        let run = |filter: &str, ignored: bool| -> anyhow::Result<()> {
            let mut command = std::process::Command::new("cargo");
            command
                .args(["test", "--locked", "--manifest-path"])
                .arg(&manifest)
                .args(["--lib", filter, "--"]);
            if ignored {
                command.arg("--ignored");
            }
            command
                .arg("--test-threads=1")
                .env("OSS_VERDICT_TEST_BINARY", binary);
            let output = command.output()?;
            anyhow::ensure!(
                output.status.success(),
                "delivery worker fixture failed: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout)?;
            anyhow::ensure!(
                stdout.contains("test result: ok.") && !stdout.contains("0 passed"),
                "delivery worker fixture did not run: {stdout}"
            );
            Ok(())
        };
        let result = run("validation::review::tests", false).and_then(|()| {
            run(
                "real_scope_contract_freezes_once_and_detects_changed_inputs",
                true,
            )
        });
        if let Err(error) = &result {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "checks-only fixture failed: {error:#}");
        }
        result
    }
}

/// Keep the latest requested head for a submission, without changing a check already running.
/// The submission row is locked by the caller, so the requested head is the current review head.
/// Returns whether the check is to run; it is not when this head already failed, or when main
/// moved and the check rests (`REPEATS`).
///
/// The count goes on only while main alone moves the change. A person, a new contract, or a
/// head that is not the last checked one plus main starts it again.
pub(super) async fn queue(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    ask: Ask<'_>,
) -> Result<bool, sqlx::Error> {
    type Before = (String, String, Option<String>, Option<String>, i64, bool);
    let before: Option<Before> = sqlx::query_as(&format!(
        "SELECT desired_head,freeze_id,failure,repeated_failure,repeated_count, \
         COALESCE(repeated_at>now()-interval '{REST}',false) \
         FROM verdict_refresh_jobs WHERE submission_id=$1 FOR UPDATE"
    ))
    .bind(submission)
    .fetch_optional(&mut **tx)
    .await?;
    let before = before.filter(|(_, freeze, ..)| ask != Ask::Person && *freeze == target.freeze);
    let (goes_on, failure) = match before {
        Some((head, _, failure, ..)) if head == target.head => (true, failure),
        Some((head, _, _, Some(cause), count, recent)) if ask == Ask::Merge(&head) => {
            let rests = recent && count >= REPEATS;
            (true, rests.then(|| shown(count, &cause)))
        }
        _ => (false, None),
    };
    sqlx::query(
        "INSERT INTO verdict_refresh_jobs(submission_id,desired_head,freeze_id) VALUES($1,$2,$3) \
         ON CONFLICT (submission_id) DO UPDATE SET desired_head=EXCLUDED.desired_head, \
         freeze_id=EXCLUDED.freeze_id,failure=$4, \
         repeated_failure=CASE WHEN $5 THEN verdict_refresh_jobs.repeated_failure END, \
         repeated_count=CASE WHEN $5 THEN verdict_refresh_jobs.repeated_count ELSE 0 END, \
         repeated_at=CASE WHEN $5 THEN verdict_refresh_jobs.repeated_at END,updated_at=now()",
    )
    .bind(submission)
    .bind(&target.head)
    .bind(&target.freeze)
    .bind(&failure)
    .bind(goes_on)
    .execute(&mut **tx)
    .await?;
    Ok(failure.is_none())
}

/// Queue the actual pending head against the original trusted pre-coding freeze. This is
/// called while the submission update is locked, so an older request cannot overwrite a
/// newer head. No new freeze is created here.
pub(super) async fn queue_current(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    retry: bool,
) -> Result<Queued, sqlx::Error> {
    let ask = if retry { Ask::Person } else { Ask::Head };
    queue_asked(tx, submission, ask).await
}

/// `queue_current` after Studio merged main into the change, whose head was `from`.
pub(super) async fn queue_merge(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    from: &str,
) -> Result<Queued, sqlx::Error> {
    queue_asked(tx, submission, Ask::Merge(from)).await
}

async fn queue_asked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    ask: Ask<'_>,
) -> Result<Queued, sqlx::Error> {
    let target: Option<(String, String, uuid::Uuid)> = sqlx::query_as(
        "SELECT s.head_sha, f.operation_id, s.thread_id FROM source_submissions s \
         JOIN team_work w ON w.thread_id=s.thread_id \
         JOIN thread_source_bindings b ON b.thread_id=s.thread_id \
         JOIN our_git_repositories r ON r.id=s.repository_id \
         JOIN project_variables v ON v.project_id=s.project_id AND v.name='VERDICT_MODE' \
           AND v.environment='' AND v.kind='variable' AND v.value IN ('report','enforce') \
         JOIN team_validation_runs f ON f.thread_id=s.thread_id \
           AND f.operation_id='scope-freeze:' || NULLIF(w.scope_binding->'scope'->>'contentSha256','') \
           AND f.command->>0='/sandbox/.system-agent/bin/oss-verdict' \
           AND f.command->>1='freeze' AND f.exit_code=0 AND f.missing_toolchain IS NULL \
           AND f.environment->'verdictTrusted'='true'::jsonb \
           AND f.environment->>'verdictScope'=w.scope_binding->'scope'->>'contentSha256' \
           AND f.environment->>'verdictRevision'=w.scope_binding->>'revision' \
           AND f.environment->>'workingDirectory' = '/sandbox/repos/' || \
             COALESCE(b.checkout_paths->>s.repository_id::text, \
               CASE WHEN jsonb_array_length(b.repositories)=1 THEN regexp_replace(r.full_name, '^.*/', '') END) \
           AND length(f.environment->>'verdictStoreSha256')=64 \
         WHERE s.id=$1 AND s.state='pending' AND w.state='completed' \
           AND jsonb_typeof(w.scope_binding->'verdictContract')='object' FOR UPDATE OF s",
    )
    .bind(submission)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((head, freeze, thread)) = target {
        let target = Target { head, freeze };
        if crate::team_work::check_has_no_sandbox(tx, thread).await? {
            refuse(tx, submission, &target, ask, NO_SANDBOX).await?;
            return Ok(Queued::NoSandbox);
        }
        if !queue(tx, submission, &target, ask).await? && matches!(ask, Ask::Merge(_)) {
            return Ok(Queued::Rests);
        }
        crate::team_work::wake_verdict_refresh(tx, thread).await?;
        Ok(Queued::Waits)
    } else {
        // Only enabled, pending reviews can request a refresh. Preserve the first
        // unresolved prerequisite without creating a trusted freeze.
        let missing: Option<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT s.head_sha, NULLIF(w.scope_binding->'scope'->>'contentSha256',''), \
             CASE WHEN w.thread_id IS NULL OR w.state <> 'completed' THEN 'The thread work has not completed. Finish the work before trying again.' \
              WHEN jsonb_typeof(w.scope_binding->'verdictContract') IS DISTINCT FROM 'object' \
                OR NULLIF(w.scope_binding->'scope'->>'contentSha256','') IS NULL THEN 'No frozen contract is bound to this change. Bind a contract before trying again.' \
              WHEN f.operation_id IS NULL THEN 'The original frozen contract receipt is missing. Check the delivery sandbox before trying again.' \
              WHEN f.environment->>'workingDirectory' IS DISTINCT FROM '/sandbox/repos/' || \
                 COALESCE(b.checkout_paths->>s.repository_id::text, CASE WHEN jsonb_array_length(b.repositories)=1 THEN regexp_replace(r.full_name, '^.*/', '') END) \
                THEN 'The receipt checkout does not match this repository. Check the delivery sandbox before trying again.' \
              WHEN f.environment->>'verdictScope' IS DISTINCT FROM w.scope_binding->'scope'->>'contentSha256' \
                THEN 'The receipt scope does not match the frozen contract. Check the delivery sandbox before trying again.' \
              WHEN f.environment->>'verdictRevision' IS DISTINCT FROM w.scope_binding->>'revision' \
                THEN 'The receipt revision does not match the frozen contract. Check the delivery sandbox before trying again.' \
              WHEN length(f.environment->>'verdictStoreSha256') IS DISTINCT FROM 64 \
                THEN 'The receipt store hash is missing or invalid. Check the delivery sandbox before trying again.' \
              ELSE 'The frozen contract receipt is not trusted. Check the delivery sandbox before trying again.' END \
             FROM source_submissions s LEFT JOIN team_work w ON w.thread_id=s.thread_id \
             LEFT JOIN thread_source_bindings b ON b.thread_id=s.thread_id \
             LEFT JOIN our_git_repositories r ON r.id=s.repository_id \
             LEFT JOIN team_validation_runs f ON f.thread_id=s.thread_id \
               AND f.operation_id='scope-freeze:' || NULLIF(w.scope_binding->'scope'->>'contentSha256','') \
             JOIN project_variables v ON v.project_id=s.project_id AND v.name='VERDICT_MODE' \
               AND v.environment='' AND v.kind='variable' AND v.value IN ('report','enforce') \
             WHERE s.id=$1 AND s.state='pending' FOR UPDATE OF s",
        ).bind(submission).fetch_optional(&mut **tx).await?;
        if let Some((head, pin, reason)) = missing {
            let freeze = pin
                .map(|pin| format!("scope-freeze:{pin}"))
                .unwrap_or_else(|| "unresolved".to_owned());
            refuse(tx, submission, &Target { head, freeze }, ask, &reason).await?;
        }
        Ok(Queued::Refused)
    }
}

/// Record a request that cannot run, with its reason, so the change never reads "running".
async fn refuse(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    ask: Ask<'_>,
    reason: &str,
) -> Result<(), sqlx::Error> {
    queue(tx, submission, target, ask).await?;
    sqlx::query("UPDATE verdict_refresh_jobs SET failure=$2 WHERE submission_id=$1")
        .bind(submission)
        .bind(reason)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Claim a queued check only while its target is still the open review head.
/// The caller commits before dispatching; a second caller cannot claim the same job.
pub(crate) async fn claim(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    binding: uuid::Uuid,
) -> Result<Option<(Target, uuid::Uuid)>, sqlx::Error> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT j.desired_head,j.freeze_id FROM verdict_refresh_jobs j \
         JOIN source_submissions s ON s.id=j.submission_id \
         JOIN team_work w ON w.thread_id=s.thread_id \
         JOIN thread_source_bindings b ON b.thread_id=s.thread_id \
         JOIN our_git_repositories r ON r.id=s.repository_id \
         JOIN project_variables v ON v.project_id=s.project_id AND v.name='VERDICT_MODE' \
           AND v.environment='' AND v.kind='variable' AND v.value IN ('report','enforce') \
         JOIN team_validation_runs f ON f.thread_id=s.thread_id AND f.operation_id=j.freeze_id \
           AND f.operation_id='scope-freeze:' || NULLIF(w.scope_binding->'scope'->>'contentSha256','') \
           AND f.command->>0='/sandbox/.system-agent/bin/oss-verdict' AND f.command->>1='freeze' \
           AND f.exit_code=0 AND f.missing_toolchain IS NULL \
           AND f.environment->'verdictTrusted'='true'::jsonb \
           AND f.environment->>'verdictRevision'=w.scope_binding->>'revision' \
           AND f.environment->>'workingDirectory' = '/sandbox/repos/' || \
             COALESCE(b.checkout_paths->>s.repository_id::text, \
               CASE WHEN jsonb_array_length(b.repositories)=1 THEN regexp_replace(r.full_name, '^.*/', '') END) \
           AND f.environment->>'verdictScope'=w.scope_binding->'scope'->>'contentSha256' \
         WHERE j.submission_id=$1 AND j.running_head IS NULL AND j.failure IS NULL \
           AND s.state='pending' AND s.head_sha=j.desired_head AND w.state='completed' \
         FOR UPDATE OF s,j SKIP LOCKED",
    )
    .bind(submission)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((head, freeze)) = row else {
        return Ok(None);
    };
    let attempt = uuid::Uuid::new_v4();
    sqlx::query("UPDATE verdict_refresh_jobs SET running_head=$2,running_freeze_id=$3,running_attempt=$4,running_binding=$5,updated_at=now() WHERE submission_id=$1")
        .bind(submission).bind(&head).bind(&freeze).bind(attempt).bind(binding).execute(&mut **tx).await?;
    Ok(Some((Target { head, freeze }, attempt)))
}

/// Release precisely the claimed check. A late completion cannot release a newer claim;
/// a newer desired head stays queued, while an ended review retains no queued work.
pub(crate) async fn finish_claim(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    attempt: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let row: Option<(String, String, String, String)> = sqlx::query_as(
        "SELECT j.desired_head,j.freeze_id,s.state,s.head_sha FROM verdict_refresh_jobs j \
         JOIN source_submissions s ON s.id=j.submission_id WHERE j.submission_id=$1 \
           AND j.running_head=$2 AND j.running_freeze_id=$3 AND j.running_attempt=$4 FOR UPDATE OF s,j",
    )
    .bind(submission)
    .bind(&target.head)
    .bind(&target.freeze)
    .bind(attempt)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((desired, freeze, state, current)) = row else {
        return Ok(false);
    };
    if state != "pending"
        || desired != current
        || (desired == target.head && freeze == target.freeze)
    {
        sqlx::query("DELETE FROM verdict_refresh_jobs WHERE submission_id=$1")
            .bind(submission)
            .execute(&mut **tx)
            .await?;
    } else {
        // The check gave a result, so no cause repeats and the newer head runs at once.
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=NULL,running_freeze_id=NULL,running_attempt=NULL,running_binding=NULL,failure=NULL,repeated_failure=NULL,repeated_count=0,repeated_at=NULL,updated_at=now() WHERE submission_id=$1")
            .bind(submission).execute(&mut **tx).await?;
    }
    Ok(true)
}

/// Retain a failed automatic attempt as an actionable blocker, without retrying it in a loop.
/// A newer desired head remains eligible until the cause repeats (`REPEATS`); a person can
/// explicitly retry a failed target.
pub(crate) async fn fail_claim(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    attempt: uuid::Uuid,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    let reason: String = reason.chars().take(500).collect();
    let failed: Option<(i64, bool)> = sqlx::query_as(
        "UPDATE verdict_refresh_jobs SET \
         repeated_count=CASE WHEN repeated_failure=$5 THEN repeated_count+1 ELSE 1 END, \
         repeated_failure=$5,repeated_at=now(), \
         running_head=NULL,running_freeze_id=NULL,running_attempt=NULL,running_binding=NULL,updated_at=now() \
         WHERE submission_id=$1 AND running_head=$2 AND running_freeze_id=$3 AND running_attempt=$4 \
         RETURNING repeated_count,desired_head=$2 AND freeze_id=$3",
    )
    .bind(submission)
    .bind(&target.head)
    .bind(&target.freeze)
    .bind(attempt)
    .bind(&reason)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((count, current)) = failed else {
        return Ok(false);
    };
    let failure = (current || count >= REPEATS).then(|| shown(count, &reason));
    sqlx::query("UPDATE verdict_refresh_jobs SET failure=$2 WHERE submission_id=$1")
        .bind(submission)
        .bind(failure)
        .execute(&mut **tx)
        .await?;
    Ok(true)
}

/// Fail the checks of `thread` that a sandbox before `binding` began and cannot end any more.
/// A replaced sandbox cannot safely repeat an interrupted check.
pub(crate) async fn fail_interrupted(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: uuid::Uuid,
    binding: uuid::Uuid,
) -> Result<(), sqlx::Error> {
    let lost: Vec<(uuid::Uuid, String, String, uuid::Uuid)> = sqlx::query_as(
        "SELECT j.submission_id,j.running_head,j.running_freeze_id,j.running_attempt \
         FROM verdict_refresh_jobs j JOIN source_submissions s ON s.id=j.submission_id \
         WHERE s.thread_id=$1 AND j.running_binding IS NOT NULL AND j.running_binding<>$2 \
           AND NOT EXISTS(SELECT 1 FROM team_delivery_bindings old WHERE old.id=j.running_binding AND old.state='active') \
         ORDER BY j.submission_id FOR UPDATE OF j",
    )
    .bind(thread)
    .bind(binding)
    .fetch_all(&mut **tx)
    .await?;
    for (submission, head, freeze, attempt) in lost {
        let target = Target { head, freeze };
        fail_claim(tx, submission, &target, attempt, INTERRUPTED).await?;
    }
    Ok(())
}

/// Show a blocker only for the exact current head and bound freeze.
pub(super) fn apply_job(check: &mut Value, failure: Option<&str>) {
    check["verdictStatus"] = json!(if failure.is_some() {
        "unavailable"
    } else {
        "running"
    });
    check["refreshFailure"] = json!(failure);
    // No later attempt can run on this thread, so readers get a way on instead of a retry.
    check["sandboxDeleted"] = json!(failure == Some(NO_SANDBOX));
    check["state"] = json!("pending");
    check["verdictPayload"] = Value::Null;
}
