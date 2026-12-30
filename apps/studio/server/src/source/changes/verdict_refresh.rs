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
        sqlx::query(include_str!(
            "../../../crates/studio-db/migrations/20261217234404_verdict_refresh_jobs.sql"
        ))
        .execute(&pool)
        .await?;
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
        sqlx::query(include_str!(
            "../../../crates/studio-db/migrations/20261217234404_verdict_refresh_jobs.sql"
        ))
        .execute(&pool)
        .await?;
        let id = uuid::Uuid::new_v4();
        let attempt = uuid::Uuid::new_v4();
        let binding = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO source_submissions VALUES($1,'pending','first')")
            .bind(id)
            .execute(&pool)
            .await?;
        let first = target("first");
        let mut tx = pool.begin().await?;
        queue(&mut tx, id, &first, false).await?;
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=$2,running_freeze_id=$3,running_attempt=$4,running_binding=$5 WHERE submission_id=$1")
            .bind(id).bind(&first.head).bind(&first.freeze).bind(attempt).bind(binding)
            .execute(&mut *tx).await?;
        for head in ["middle", "latest", "latest"] {
            sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
                .bind(id)
                .bind(head)
                .execute(&mut *tx)
                .await?;
            queue(&mut tx, id, &target(head), true).await?;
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
        queue(&mut tx, id, &next, false).await?;
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=$2,running_freeze_id=$3,running_attempt=$4,running_binding=$5 WHERE submission_id=$1")
            .bind(id).bind(&next.head).bind(&next.freeze).bind(next_attempt).bind(binding)
            .execute(&mut *tx).await?;
        assert!(fail_claim(&mut tx, id, &next, next_attempt, &"x".repeat(600)).await?);
        queue(&mut tx, id, &next, false).await?;
        let failure: Option<String> =
            sqlx::query_scalar("SELECT failure FROM verdict_refresh_jobs WHERE submission_id=$1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        assert_eq!(failure.unwrap().chars().count(), 500);
        queue(&mut tx, id, &next, true).await?;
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

    fn target(head: &str) -> Target {
        Target {
            head: head.into(),
            freeze: "original-freeze".into(),
        }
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
pub(super) async fn queue(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    retry: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO verdict_refresh_jobs(submission_id,desired_head,freeze_id) VALUES($1,$2,$3) \
         ON CONFLICT (submission_id) DO UPDATE SET desired_head=EXCLUDED.desired_head, \
         failure=CASE WHEN $4 OR verdict_refresh_jobs.desired_head<>EXCLUDED.desired_head \
           OR verdict_refresh_jobs.freeze_id<>EXCLUDED.freeze_id THEN NULL ELSE verdict_refresh_jobs.failure END, \
         freeze_id=EXCLUDED.freeze_id,updated_at=now()",
    )
    .bind(submission)
    .bind(&target.head)
    .bind(&target.freeze)
    .bind(retry)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Queue the actual pending head against the original trusted pre-coding freeze. This is
/// called while the submission update is locked, so an older request cannot overwrite a
/// newer head. No new freeze is created here.
pub(super) async fn queue_current(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    retry: bool,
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
            refuse(tx, submission, &target, NO_SANDBOX).await?;
            return Ok(Queued::NoSandbox);
        }
        queue(tx, submission, &target, retry).await?;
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
            refuse(tx, submission, &Target { head, freeze }, &reason).await?;
        }
        Ok(Queued::Refused)
    }
}

/// Record a request that cannot run, with its reason, so the change never reads "running".
async fn refuse(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    reason: &str,
) -> Result<(), sqlx::Error> {
    queue(tx, submission, target, false).await?;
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
        sqlx::query("UPDATE verdict_refresh_jobs SET running_head=NULL,running_freeze_id=NULL,running_attempt=NULL,running_binding=NULL,updated_at=now() WHERE submission_id=$1")
            .bind(submission).execute(&mut **tx).await?;
    }
    Ok(true)
}

/// Retain a failed automatic attempt as an actionable blocker, without retrying it in a loop.
/// A newer desired head remains eligible; a person can explicitly retry a failed target.
pub(crate) async fn fail_claim(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    submission: uuid::Uuid,
    target: &Target,
    attempt: uuid::Uuid,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    let reason: String = reason.chars().take(500).collect();
    let affected = sqlx::query(
        "UPDATE verdict_refresh_jobs SET failure=CASE WHEN desired_head=$2 AND freeze_id=$3 \
         THEN $5 ELSE NULL END,running_head=NULL,running_freeze_id=NULL,running_attempt=NULL,running_binding=NULL,updated_at=now() \
         WHERE submission_id=$1 AND running_head=$2 AND running_freeze_id=$3 AND running_attempt=$4",
    )
    .bind(submission)
    .bind(&target.head)
    .bind(&target.freeze)
    .bind(attempt)
    .bind(reason)
    .execute(&mut **tx)
    .await?;
    Ok(affected.rows_affected() == 1)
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
