use super::*;
use crate::{authz::Authorization, config::Config, github::app::install_test_webhook_secret};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;

#[test]
fn verify_signature_accepts_github_documented_example_and_generated_digest() {
    // GitHub's official webhook signature test vector.
    let secret = b"It's a Secret to Everybody";
    let body = b"Hello, World!";
    let expected = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
    assert_eq!(sign_payload(secret, body), expected);
    assert_eq!(verify_signature(Some(secret), Some(expected), body), Ok(()));
    // Uppercase hex is also valid hex for the same digest.
    let upper = format!("sha256={}", expected.strip_prefix("sha256=").unwrap().to_uppercase());
    assert_eq!(verify_signature(Some(secret), Some(&upper), body), Ok(()));
}

#[test]
fn verify_signature_fails_closed_on_missing_bad_malformed_or_unconfigured() {
    let secret = b"top-secret-key";
    let body = br#"{"action":"closed"}"#;
    let good = sign_payload(secret, body);

    assert_eq!(
        verify_signature(None, Some(&good), body),
        Err(VerifyError::Unconfigured)
    );
    assert_eq!(
        verify_signature(Some(b""), Some(&good), body),
        Err(VerifyError::Unconfigured)
    );
    assert_eq!(
        verify_signature(Some(secret), None, body),
        Err(VerifyError::MissingSignature)
    );
    assert_eq!(
        verify_signature(Some(b"wrong-secret"), Some(&good), body),
        Err(VerifyError::InvalidSignature)
    );
    assert_eq!(
        verify_signature(Some(secret), Some(&good), br#"{"action":"tampered"}"#),
        Err(VerifyError::InvalidSignature)
    );
    assert_eq!(
        verify_signature(Some(secret), Some(good.strip_prefix("sha256=").unwrap()), body),
        Err(VerifyError::InvalidSignature)
    );
    assert_eq!(
        verify_signature(Some(secret), Some("sha256=not-valid-hex"), body),
        Err(VerifyError::InvalidSignature)
    );
    assert_eq!(
        verify_signature(Some(secret), Some("sha256=deadbeef"), body),
        Err(VerifyError::InvalidSignature)
    );
}

async fn test_state(pool: &PgPool) -> anyhow::Result<AppState> {
    Ok(AppState {
        pool: pool.clone(),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: std::path::PathBuf::from("/nonexistent"),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "webhook-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    })
}

async fn seed_github_project_and_adopted_pr(
    pool: &PgPool,
    state: &AppState,
    installation_id: i64,
    repository_id: i64,
    pr_number: u64,
    slug: &str,
) -> anyhow::Result<(Uuid, Uuid, Uuid, Uuid)> {
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name,google_subject) VALUES($1,$2,$3)")
        .bind(actor)
        .bind(format!("Member {slug}"))
        .bind(format!("sub:{actor}"))
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
        .bind(project)
        .bind(org)
        .bind(slug)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by)
         VALUES($1,$2,'owner','Organization',$3)",
    )
    .bind(org)
    .bind(installation_id)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by)
         VALUES($1,$2,$3,$4,'owner/repo','main',$5)",
    )
    .bind(project)
    .bind(org)
    .bind(installation_id)
    .bind(repository_id)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,kind,creator_id,data)
         VALUES($1,$2,$3,'thread',$4,$5)",
    )
    .bind(thread)
    .bind(org)
    .bind(project)
    .bind(actor)
    .bind(json!({"title": format!("Thread {slug}")}))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO thread_external_changes(project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,description,operation_id)
         VALUES($1,$2,'github',$3,$4,$5,'Adopted PR',$6)",
    )
    .bind(project)
    .bind(thread)
    .bind(repository_id.to_string())
    .bind(pr_number.to_string())
    .bind(actor)
    .bind(Uuid::new_v4())
    .execute(&mut *tx)
    .await?;
    // Seed a joined activity so the thread counts as active when no change is pending.
    sqlx::query(
        "INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,data,operation_id)
         VALUES($1,$2,$3,$4,'joined',$5,$6)",
    )
    .bind(org)
    .bind(project)
    .bind(thread)
    .bind(actor)
    .bind(json!({"repository":"owner/repo","branch":"feat/webhook"}))
    .bind(format!("join:{thread}"))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((actor, org, project, thread))
}

async fn send_webhook(
    router: &axum::Router,
    event: &str,
    signature: Option<&str>,
    body: Vec<u8>,
) -> StatusCode {
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/v1/github/webhook")
        .header("content-type", "application/json")
        .header("x-github-event", event);
    if let Some(sig) = signature {
        req = req.header("x-hub-signature-256", sig);
    }
    let response = router
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    response.status()
}

async fn thread_attention(pool: &PgPool, thread: Uuid, viewer: Uuid) -> anyhow::Result<Option<Value>> {
    let mut conn = pool.acquire().await?;
    let (mut attention, _) =
        crate::team_work::attention::projections_in_tx(&mut conn, &[thread], viewer).await?;
    Ok(attention.remove(&thread))
}

static WEBHOOK_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_github_webhook_auth_wrong_event_and_unlinked_pr() -> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    studio_db::test_util::isolated("github_webhook_auth", |pool| async move {
        let state = test_state(&pool).await?;
        let (_actor, _org, _project, thread) =
            seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 7, "auth-proj").await?;
        let router = crate::router(state.clone());

        let payload = serde_json::to_vec(&json!({
            "action": "closed",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Test PR",
                "merged": true,
                "merged_at": "2026-12-07T10:00:00Z",
                "head": { "sha": "a".repeat(40) }
            }
        }))?;

        // 1. Unconfigured secret fails closed with 401.
        {
            let _guard = install_test_webhook_secret(None);
            let sig = sign_payload(b"any-secret", &payload);
            assert_eq!(
                send_webhook(&router, "pull_request", Some(&sig), payload.clone()).await,
                StatusCode::UNAUTHORIZED
            );
        }

        // 2. Configured secret: missing and bad signatures fail closed with 401.
        let secret = "webhook-test-secret";
        let _guard = install_test_webhook_secret(Some(secret.into()));
        assert_eq!(
            send_webhook(&router, "pull_request", None, payload.clone()).await,
            StatusCode::UNAUTHORIZED
        );
        let bad_sig = sign_payload(b"wrong-secret", &payload);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&bad_sig), payload.clone()).await,
            StatusCode::UNAUTHORIZED
        );

        // 3. Valid signature on ping and non-pull_request events returns 200 no-op.
        let ping_body = br#"{"zen":"Keep it logically awesome."}"#.to_vec();
        let ping_sig = sign_payload(secret.as_bytes(), &ping_body);
        assert_eq!(
            send_webhook(&router, "ping", Some(&ping_sig), ping_body).await,
            StatusCode::OK
        );
        let issues_sig = sign_payload(secret.as_bytes(), &payload);
        assert_eq!(
            send_webhook(&router, "issues", Some(&issues_sig), payload.clone()).await,
            StatusCode::OK
        );

        // 4. Valid signature for an unlinked PR returns 200 no-op (no info leak).
        let unlinked = serde_json::to_vec(&json!({
            "action": "closed",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 999,
                "title": "Unlinked PR",
                "merged": true,
                "head": { "sha": "b".repeat(40) }
            }
        }))?;
        let unlinked_sig = sign_payload(secret.as_bytes(), &unlinked);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&unlinked_sig), unlinked).await,
            StatusCode::OK
        );

        // 5. Valid signature with missing installation id fails closed as 200 no-op.
        let no_install = serde_json::to_vec(&json!({
            "action": "closed",
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Test PR",
                "merged": true,
                "head": { "sha": "c".repeat(40) },
                "base": { "ref": "main" }
            }
        }))?;
        let no_install_sig = sign_payload(secret.as_bytes(), &no_install);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&no_install_sig), no_install).await,
            StatusCode::OK
        );

        // Nothing touched our adopted PR.
        let merged_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT merged_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(merged_at.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_github_webhook_syncs_adopted_pr_lifecycle_and_isolates_installations()
-> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    studio_db::test_util::isolated("github_webhook_lifecycle", |pool| async move {
        let state = test_state(&pool).await?;
        let (actor, _org, _project, thread) =
            seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 7, "primary").await?;
        // Second tenant/installation referencing the same repo/PR number to prove isolation.
        let (_other_actor, _other_org, _other_project, other_thread) =
            seed_github_project_and_adopted_pr(&pool, &state, 99, 9, 7, "other-tenant").await?;

        let secret = "lifecycle-webhook-secret";
        let _guard = install_test_webhook_secret(Some(secret.into()));
        let router = crate::router(state.clone());

        // Initially pending -> waitingFor change_review.
        let initial = thread_attention(&pool, thread, actor).await?.unwrap();
        assert_eq!(initial["waitingFor"]["kind"], "change_review", "{initial}");

        // 1. synchronize -> records one change/updated entry per head (idempotent on replay).
        let head_v2 = "2".repeat(40);
        let head_v1 = "1".repeat(40);
        let sync_body = serde_json::to_vec(&json!({
            "action": "synchronize",
            "before": head_v1,
            "after": head_v2,
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Add webhook sync",
                "head": { "sha": head_v2 }
            }
        }))?;
        let sync_sig = sign_payload(secret.as_bytes(), &sync_body);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&sync_sig), sync_body.clone()).await,
            StatusCode::OK
        );
        // Replay exact same synchronize payload.
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&sync_sig), sync_body).await,
            StatusCode::OK
        );
        let updated_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='updated'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(updated_count, 1);
        let other_activity: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change'",
        )
        .bind(other_thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(other_activity, 0);

        // 2. closed (merged == false) -> clears pending/waiting WITHOUT marking Done/Merged.
        let close_body = serde_json::to_vec(&json!({
            "action": "closed",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Add webhook sync",
                "merged": false,
                "closed_at": "2026-12-07T10:05:00Z",
                "head": { "sha": head_v2 }
            }
        }))?;
        let close_sig = sign_payload(secret.as_bytes(), &close_body);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&close_sig), close_body).await,
            StatusCode::OK
        );
        let (merged_at, closed_at): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT merged_at, closed_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(merged_at.is_none());
        assert!(closed_at.is_some());
        let after_close = thread_attention(&pool, thread, actor).await?.unwrap();
        assert_ne!(after_close["state"], "Done", "{after_close}");
        assert_ne!(after_close["stage"], "Merged", "{after_close}");
        assert!(after_close["waitingFor"].is_null(), "{after_close}");
        assert!(
            !crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "closed-without-merge PR must never mark thread done"
        );

        // Other tenant was not affected.
        let other_closed: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT closed_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(other_thread)
                .fetch_one(&pool)
                .await?;
        assert!(other_closed.is_none());

        // 3. reopened -> clears closed_at and restores pending/change_review.
        let reopen_body = serde_json::to_vec(&json!({
            "action": "reopened",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Add webhook sync",
                "merged": false,
                "head": { "sha": head_v2 }
            }
        }))?;
        let reopen_sig = sign_payload(secret.as_bytes(), &reopen_body);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&reopen_sig), reopen_body).await,
            StatusCode::OK
        );
        let closed_after_reopen: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT closed_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(closed_after_reopen.is_none());
        let after_reopen = thread_attention(&pool, thread, actor).await?.unwrap();
        assert_eq!(after_reopen["waitingFor"]["kind"], "change_review", "{after_reopen}");

        // 4. closed (merged == true) into project base branch -> completes thread idempotently.
        let merged_at = (Utc::now() + chrono::Duration::seconds(5)).to_rfc3339();
        let merge_body = serde_json::to_vec(&json!({
            "action": "closed",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Add webhook sync",
                "merged": true,
                "merged_at": merged_at,
                "head": { "sha": head_v2 },
                "base": { "ref": "main" }
            }
        }))?;
        let merge_sig = sign_payload(secret.as_bytes(), &merge_body);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&merge_sig), merge_body.clone()).await,
            StatusCode::OK
        );
        // Replay exact same merge webhook.
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&merge_sig), merge_body).await,
            StatusCode::OK
        );
        let merged_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='merged'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(merged_count, 1);
        let after_merge = thread_attention(&pool, thread, actor).await?.unwrap();
        assert_eq!(after_merge["stage"], "Merged", "{after_merge}");
        assert_eq!(after_merge["state"], "Done", "{after_merge}");
        assert!(after_merge["waitingFor"].is_null(), "{after_merge}");
        assert!(
            crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "merged PR must mark thread done"
        );

        // Late out-of-order closed-unmerged event never overwrites merged state.
        let late_close = serde_json::to_vec(&json!({
            "action": "closed",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 7,
                "title": "Add webhook sync",
                "merged": false,
                "closed_at": "2026-12-07T10:11:00Z",
                "head": { "sha": head_v2 }
            }
        }))?;
        let late_close_sig = sign_payload(secret.as_bytes(), &late_close);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&late_close_sig), late_close).await,
            StatusCode::OK
        );
        let (final_merged, final_closed): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT merged_at, closed_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(final_merged.is_some());
        assert!(final_closed.is_none());

        // Other tenant still untouched.
        let other_merged: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT merged_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(other_thread)
                .fetch_one(&pool)
                .await?;
        assert!(other_merged.is_none());

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_github_webhook_merges_stacked_pr_and_rejects_fork_or_cross_repo()
-> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    studio_db::test_util::isolated("github_webhook_stacked_pr", |pool| async move {
        let state = test_state(&pool).await?;
        // Project default/base branch is "main", repository_id is 9.
        let (actor, _org, _project, thread) =
            seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 17, "stacked-proj").await?;

        let secret = "stacked-webhook-secret";
        let _guard = install_test_webhook_secret(Some(secret.into()));
        let router = crate::router(state.clone());
        let head_sha = "3".repeat(40);

        // 1. Fork PR (head.repo.id != repository.id), deleted-fork PR (head.repo == null),
        //    and cross-repo base (base.repo.id != repository.id) are ignored as 200 no-ops.
        for bad_payload in [
            json!({
                "action": "closed",
                "installation": { "id": 42 },
                "repository": { "id": 9 },
                "pull_request": {
                    "number": 17,
                    "title": "Fork PR",
                    "merged": true,
                    "merged_at": "2026-12-07T10:15:00Z",
                    "head": { "sha": head_sha, "repo": { "id": 999 } },
                    "base": { "ref": "feat/parent", "repo": { "id": 9 } }
                }
            }),
            json!({
                "action": "closed",
                "installation": { "id": 42 },
                "repository": { "id": 9 },
                "pull_request": {
                    "number": 17,
                    "title": "Deleted fork PR",
                    "merged": true,
                    "merged_at": "2026-12-07T10:15:00Z",
                    "head": { "sha": head_sha, "repo": null },
                    "base": { "ref": "feat/parent", "repo": { "id": 9 } }
                }
            }),
            json!({
                "action": "closed",
                "installation": { "id": 42 },
                "repository": { "id": 9 },
                "pull_request": {
                    "number": 17,
                    "title": "Cross-repo base PR",
                    "merged": true,
                    "merged_at": "2026-12-07T10:15:00Z",
                    "head": { "sha": head_sha, "repo": { "id": 9 } },
                    "base": { "ref": "feat/parent", "repo": { "id": 888 } }
                }
            }),
        ] {
            let body = serde_json::to_vec(&bad_payload)?;
            let sig = sign_payload(secret.as_bytes(), &body);
            assert_eq!(
                send_webhook(&router, "pull_request", Some(&sig), body).await,
                StatusCode::OK
            );
        }
        let (merged_before, closed_before): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT merged_at, closed_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(merged_before.is_none());
        assert!(closed_before.is_none());

        // 2. Same-repository stacked PR (base.ref = "feat/parent" != project base "main")
        //    merged on GitHub sets merged_at, records change/merged, and marks thread Done.
        let merged_at = (Utc::now() + chrono::Duration::seconds(5)).to_rfc3339();
        let stacked_merge = serde_json::to_vec(&json!({
            "action": "closed",
            "installation": { "id": 42 },
            "repository": { "id": 9 },
            "pull_request": {
                "number": 17,
                "title": "Stacked child PR",
                "merged": true,
                "merged_at": merged_at,
                "head": { "sha": head_sha, "repo": { "id": 9 } },
                "base": { "ref": "feat/parent", "repo": { "id": 9 } }
            }
        }))?;
        let stacked_sig = sign_payload(secret.as_bytes(), &stacked_merge);
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&stacked_sig), stacked_merge.clone()).await,
            StatusCode::OK
        );
        // Idempotent on replay.
        assert_eq!(
            send_webhook(&router, "pull_request", Some(&stacked_sig), stacked_merge).await,
            StatusCode::OK
        );

        let (merged_at, closed_at): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT merged_at, closed_at FROM thread_external_changes WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(merged_at.is_some(), "stacked PR merge must set merged_at");
        assert!(closed_at.is_none(), "stacked PR merge must not record closed_at");

        let merged_activity: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='merged'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(merged_activity, 1);

        let attention = thread_attention(&pool, thread, actor).await?.unwrap();
        assert_eq!(attention["stage"], "Merged", "{attention}");
        assert_eq!(attention["state"], "Done", "{attention}");
        assert!(attention["waitingFor"].is_null(), "{attention}");
        assert!(
            crate::team_work::status::is_thread_done(&pool, thread, "discovery", None).await?,
            "stacked PR merge must transition thread to Done"
        );

        Ok(())
    })
    .await
}
