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
    let upper = format!(
        "sha256={}",
        expected.strip_prefix("sha256=").unwrap().to_uppercase()
    );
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
        verify_signature(
            Some(secret),
            Some(good.strip_prefix("sha256=").unwrap()),
            body
        ),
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

async fn thread_attention(
    pool: &PgPool,
    thread: Uuid,
    viewer: Uuid,
) -> anyhow::Result<Option<Value>> {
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

mod hosted_jwt_tests {
    use super::*;
    use crate::auth::federation::config::{FederationConfig, Mode};
    use crate::github::jwks::{
        FRESH, JwksCache, JwksError, MAX_STALE, UNKNOWN_KID_THROTTLE, parse_es384_keys,
    };
    use axum::{Router, http::StatusCode, routing::get};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use ring::signature::{
        ECDSA_P256_SHA256_FIXED_SIGNING, ECDSA_P384_SHA384_FIXED_SIGNING, EcdsaKeyPair, KeyPair,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    struct TestEcKey {
        kid: String,
        alg: Algorithm,
        encoding: EncodingKey,
        jwk: Value,
    }

    impl TestEcKey {
        fn generate(kid: &str) -> Self {
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, &rng)
                .expect("generate P-384 key");
            let pair =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P384_SHA384_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("parse P-384 key");
            let pub_bytes = pair.public_key().as_ref();
            assert_eq!(pub_bytes.len(), 97);
            assert_eq!(pub_bytes[0], 0x04);
            let x = URL_SAFE_NO_PAD.encode(&pub_bytes[1..49]);
            let y = URL_SAFE_NO_PAD.encode(&pub_bytes[49..97]);
            let jwk = json!({
                "kty": "EC",
                "crv": "P-384",
                "use": "sig",
                "alg": "ES384",
                "kid": kid,
                "x": x,
                "y": y,
            });
            Self {
                kid: kid.to_owned(),
                alg: Algorithm::ES384,
                encoding: EncodingKey::from_ec_der(pkcs8.as_ref()),
                jwk,
            }
        }

        fn generate_p256(kid: &str) -> Self {
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                .expect("generate P-256 key");
            let pair =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("parse P-256 key");
            let pub_bytes = pair.public_key().as_ref();
            assert_eq!(pub_bytes.len(), 65);
            assert_eq!(pub_bytes[0], 0x04);
            let x = URL_SAFE_NO_PAD.encode(&pub_bytes[1..33]);
            let y = URL_SAFE_NO_PAD.encode(&pub_bytes[33..65]);
            let jwk = json!({
                "kty": "EC",
                "crv": "P-256",
                "use": "sig",
                "alg": "ES256",
                "kid": kid,
                "x": x,
                "y": y,
            });
            Self {
                kid: kid.to_owned(),
                alg: Algorithm::ES256,
                encoding: EncodingKey::from_ec_der(pkcs8.as_ref()),
                jwk,
            }
        }

        fn jwks_bytes(&self) -> Vec<u8> {
            serde_json::to_vec(&json!({ "keys": [self.jwk] })).unwrap()
        }

        fn sign_event(&self, claims: &Value) -> String {
            let mut header = Header::new(self.alg);
            header.typ = Some(EVENT_TOKEN_TYP.to_owned());
            header.kid = Some(self.kid.clone());
            encode(&header, claims, &self.encoding).expect("sign event token")
        }
    }

    fn sample_event_claims(origin: &str, tenant_id: &str, now: i64, jti: &str) -> Value {
        json!({
            "iss": origin,
            "aud": format!("hamster-tenant:{tenant_id}"),
            "iat": now,
            "exp": now + 90,
            "jti": jti,
            "event": {
                "type": "pull_request",
                "action": "synchronize",
                "installation_id": 42,
                "repository_id": 9,
                "number": 7,
                "head_sha": "a".repeat(40),
                "before": "b".repeat(40),
                "merged": false,
                "merged_at": null,
                "closed_at": null
            }
        })
    }

    async fn spawn_jwks_server(
        body: Arc<tokio::sync::RwLock<(StatusCode, Vec<u8>)>>,
        hits: Arc<AtomicUsize>,
    ) -> String {
        let app = Router::new().route(
            "/.well-known/jwks.json",
            get(move || {
                let body = body.clone();
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let (status, bytes) = body.read().await.clone();
                    (status, bytes)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[test]
    fn resolve_hosted_config_handles_tenant_zitadel_standalone_and_invalid_inputs() {
        let empty_env = |_: &str| None;

        // 1. Mode::Tenant via FederationConfig (trims single trailing slash).
        let tenant_cfg = FederationConfig {
            mode: Mode::Tenant,
            dashboard_origin: Some("https://tryhamster.dev/".into()),
            tenant_id: Some("tenant-1".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_hosted_config(&tenant_cfg, empty_env),
            Some(HostedWebhookConfig {
                origin: "https://tryhamster.dev".into(),
                tenant_id: "tenant-1".into(),
            })
        );

        // 2. Zitadel identity environment: FederationConfig::default() (Mode::Off), vars only in env.
        let zitadel_env = |name: &str| match name {
            "STUDIO_FEDERATION_DASHBOARD_ORIGIN" => Some("https://tryhamster.dev".into()),
            "STUDIO_FEDERATION_TENANT_ID" => Some("z-tenant-42".into()),
            _ => None,
        };
        assert_eq!(
            resolve_hosted_config(&FederationConfig::default(), zitadel_env),
            Some(HostedWebhookConfig {
                origin: "https://tryhamster.dev".into(),
                tenant_id: "z-tenant-42".into(),
            })
        );

        // 3. Standalone (neither config nor env) -> None (fail closed).
        assert_eq!(
            resolve_hosted_config(&FederationConfig::default(), empty_env),
            None
        );

        // 4. Invalid origins and tenant ids are rejected.
        for bad_origin in [
            "http://tryhamster.dev",
            "https://tryhamster.dev/path",
            "https://tryhamster.dev?x=1",
            "https://user:pass@tryhamster.dev",
            "https://tryhamster.dev//",
        ] {
            let env = |name: &str| match name {
                "STUDIO_FEDERATION_DASHBOARD_ORIGIN" => Some(bad_origin.into()),
                "STUDIO_FEDERATION_TENANT_ID" => Some("tenant-1".into()),
                _ => None,
            };
            assert_eq!(
                resolve_hosted_config(&FederationConfig::default(), env),
                None,
                "expected origin {bad_origin} to be rejected"
            );
        }
        for bad_tenant in ["", "../other", "Tenant-Upper", "-leading", "trailing-"] {
            let env = |name: &str| match name {
                "STUDIO_FEDERATION_DASHBOARD_ORIGIN" => Some("https://tryhamster.dev".into()),
                "STUDIO_FEDERATION_TENANT_ID" => Some(bad_tenant.into()),
                _ => None,
            };
            assert_eq!(
                resolve_hosted_config(&FederationConfig::default(), env),
                None,
                "expected tenant {bad_tenant} to be rejected"
            );
        }
    }

    #[test]
    fn parse_es384_keys_accepts_only_p384_signing_keys() {
        let p384 = TestEcKey::generate("kid-p384");
        let p384_no_alg_base = TestEcKey::generate("kid-p384-no-alg");
        let mut p384_no_alg = p384_no_alg_base.jwk.clone();
        p384_no_alg.as_object_mut().unwrap().remove("alg");
        p384_no_alg.as_object_mut().unwrap().remove("use");

        let p384_wrong_alg_base = TestEcKey::generate("kid-p384-es256");
        let mut p384_wrong_alg = p384_wrong_alg_base.jwk.clone();
        p384_wrong_alg["alg"] = json!("ES256");

        let p384_enc_base = TestEcKey::generate("kid-p384-enc");
        let mut p384_enc = p384_enc_base.jwk.clone();
        p384_enc["use"] = json!("enc");

        let p256 = TestEcKey::generate_p256("kid-p256");
        let p256_no_alg_base = TestEcKey::generate_p256("kid-p256-no-alg");
        let mut p256_no_alg = p256_no_alg_base.jwk.clone();
        p256_no_alg.as_object_mut().unwrap().remove("alg");

        let ed25519 = json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "use": "sig",
            "alg": "EdDSA",
            "kid": "kid-ed25519",
            "x": URL_SAFE_NO_PAD.encode([7u8; 32]),
        });
        let rsa = json!({
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": "kid-rsa",
            "n": URL_SAFE_NO_PAD.encode([9u8; 256]),
            "e": "AQAB",
        });

        let jwks = serde_json::to_vec(&json!({
            "keys": [
                p384.jwk,
                p384_no_alg,
                p384_wrong_alg,
                p384_enc,
                p256.jwk,
                p256_no_alg,
                ed25519,
                rsa,
            ]
        }))
        .unwrap();

        let keys = parse_es384_keys(&jwks).expect("parse mixed JWKS");
        assert!(keys.contains_key("kid-p384"));
        assert!(keys.contains_key("kid-p384-no-alg"));
        assert_eq!(keys.len(), 2);
        assert!(!keys.contains_key("kid-p384-es256"));
        assert!(!keys.contains_key("kid-p384-enc"));
        assert!(!keys.contains_key("kid-p256"));
        assert!(!keys.contains_key("kid-p256-no-alg"));
        assert!(!keys.contains_key("kid-ed25519"));
        assert!(!keys.contains_key("kid-rsa"));
    }

    #[tokio::test]
    async fn jwks_cache_replaces_throttles_unknown_kids_and_caps_stale_reuse() {
        let key1 = TestEcKey::generate("kid-1");
        let key2 = TestEcKey::generate("kid-2");
        let cache = JwksCache::new();
        let origin = "https://tryhamster.dev";
        let t0 = Instant::now();
        let fetches = Arc::new(AtomicUsize::new(0));

        let k1_map = parse_es384_keys(&key1.jwks_bytes()).unwrap();
        let k2_map = parse_es384_keys(&key2.jwks_bytes()).unwrap();

        // 1. Cold fetch loads kid-1.
        let res = cache
            .key_with(origin, "kid-1", t0, || {
                let fetches = fetches.clone();
                let m = k1_map.clone();
                async move {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    Ok(m)
                }
            })
            .await;
        assert!(res.is_ok());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // 2. Within 1h fresh window, known kid-1 hits cache without fetching.
        let t1 = t0 + Duration::from_secs(120);
        assert!(
            cache
                .key_with(origin, "kid-1", t1, || async {
                    panic!("should not fetch for fresh known kid");
                })
                .await
                .is_ok()
        );

        // 3. Unknown-kid flood performs at most 1 fetch per 60s.
        let t_flood = t0 + UNKNOWN_KID_THROTTLE + Duration::from_secs(1);
        for i in 0..25 {
            let unknown_kid = format!("random-kid-{i}");
            let err = cache
                .key_with(
                    origin,
                    &unknown_kid,
                    t_flood + Duration::from_millis(i),
                    || {
                        let fetches = fetches.clone();
                        let m = k1_map.clone();
                        async move {
                            fetches.fetch_add(1, Ordering::SeqCst);
                            Ok(m)
                        }
                    },
                )
                .await
                .err()
                .expect("unknown kid must fail");
            assert_eq!(err, JwksError::UnknownKey);
        }
        // Only 1 fetch for the entire 25-request flood (total 2 including cold start).
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        // 4. Rotation: after 60s throttle, fetching a JWKS with only kid-2 REPLACES kid-1.
        let t_rot = t_flood + UNKNOWN_KID_THROTTLE + Duration::from_secs(5);
        assert!(
            cache
                .key_with(origin, "kid-2", t_rot, || {
                    let fetches = fetches.clone();
                    let m = k2_map.clone();
                    async move {
                        fetches.fetch_add(1, Ordering::SeqCst);
                        Ok(m)
                    }
                })
                .await
                .is_ok()
        );
        assert_eq!(fetches.load(Ordering::SeqCst), 3);
        // Old kid-1 is gone (replaced, not merged).
        let old_err = cache
            .key_with(origin, "kid-1", t_rot + Duration::from_secs(1), || async {
                panic!("throttled right after rotation fetch");
            })
            .await
            .err()
            .expect("replaced kid must fail");
        assert_eq!(old_err, JwksError::UnknownKey);

        // 5. After 1h fresh window, fetch fails -> stale kid-2 is still served within 24h.
        let t_stale = t_rot + FRESH + Duration::from_secs(10);
        assert!(
            cache
                .key_with(origin, "kid-2", t_stale, || async {
                    Err(JwksError::FetchFailed)
                })
                .await
                .is_ok()
        );

        // 6. After 24h stale cap, fetch fails -> stale kid-2 is dropped (fail closed).
        let t_expired = t_rot + MAX_STALE + Duration::from_secs(1);
        let expired_err = cache
            .key_with(origin, "kid-2", t_expired, || async {
                Err(JwksError::FetchFailed)
            })
            .await
            .err()
            .expect("expired stale cache must fail closed");
        assert_eq!(expired_err, JwksError::FetchFailed);
    }

    #[tokio::test]
    async fn hosted_finding_requires_signed_metadata_and_delivery() {
        let key = TestEcKey::generate("github");
        let jwks = serde_json::to_vec(&json!({"keys":[key.jwk]})).unwrap();
        let origin = spawn_jwks_server(
            Arc::new(tokio::sync::RwLock::new((StatusCode::OK, jwks))),
            Arc::new(AtomicUsize::new(0)),
        )
        .await;
        let hosted = HostedWebhookConfig {
            origin: origin.clone(),
            tenant_id: "team".into(),
        };
        let now = Utc::now().timestamp();
        let mut claims = sample_event_claims(&origin, "team", now, "token-1");
        claims["event"] = json!({
            "type":"issues","action":"opened","installation_id":42,"repository_id":9,
            "number":42,"delivery_id":"delivery-1","finding":{"title":"Parser",
            "author":"octo","url":"https://github.com/owner/repo/issues/42","state":"open"}
        });
        let keys = JwksCache::new();
        let replays = ReplayCache::new();
        let token = key.sign_event(&claims);
        let (_, verified) = verify_event_token(&hosted, &keys, &replays, now, token.as_bytes())
            .await
            .unwrap();
        assert!(!verified.sync);
        assert_eq!(verified.delivery.unwrap().id, "delivery-1");
        claims["jti"] = json!("token-2");
        claims["event"]["finding"]["body"] = json!("raw body");
        let token = key.sign_event(&claims);
        assert_eq!(
            verify_event_token(&hosted, &keys, &replays, now, token.as_bytes())
                .await
                .err(),
            Some(EventTokenError::InvalidToken)
        );
    }

    #[tokio::test]
    async fn verify_event_token_enforces_claims_typ_aud_exp_replay_and_jwks() {
        let key = TestEcKey::generate("kid-main");
        let wrong_key = TestEcKey::generate("kid-main");
        let p256_key = TestEcKey::generate_p256("kid-p256");
        let hits = Arc::new(AtomicUsize::new(0));
        let mixed_jwks = serde_json::to_vec(&json!({ "keys": [key.jwk, p256_key.jwk] })).unwrap();
        let jwks_state = Arc::new(tokio::sync::RwLock::new((StatusCode::OK, mixed_jwks)));
        let origin = spawn_jwks_server(jwks_state.clone(), hits.clone()).await;

        let hosted = HostedWebhookConfig {
            origin: origin.clone(),
            tenant_id: "tenant-alpha".into(),
        };
        let jwks = JwksCache::new();
        let replays = ReplayCache::new();
        let now = Utc::now().timestamp();

        // 1. Valid ES384 event token succeeds.
        let valid_claims = sample_event_claims(&origin, "tenant-alpha", now, "delivery-1");
        let valid_token = key.sign_event(&valid_claims);
        let (jti, sync) = verify_event_token(&hosted, &jwks, &replays, now, valid_token.as_bytes())
            .await
            .expect("valid event token");
        assert_eq!(jti, "delivery-1");
        assert_eq!(sync.repository_id, 9);
        assert_eq!(sync.number, 7);
        assert!(sync.title.is_none());

        // 2. Replayed jti is rejected; releasing after a transient error allows a retry.
        let replay_err = verify_event_token(&hosted, &jwks, &replays, now, valid_token.as_bytes())
            .await
            .err()
            .expect("replayed jti must fail");
        assert_eq!(replay_err, EventTokenError::ReplayedJti);
        replays.release("delivery-1");
        assert!(
            verify_event_token(&hosted, &jwks, &replays, now, valid_token.as_bytes())
                .await
                .is_ok()
        );
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, valid_token.as_bytes())
                .await
                .err(),
            Some(EventTokenError::ReplayedJti)
        );

        // 3. Wrong aud (other tenant) is rejected.
        let other_aud = key.sign_event(&sample_event_claims(
            &origin,
            "tenant-beta",
            now,
            "delivery-2",
        ));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, other_aud.as_bytes())
                .await
                .err(),
            Some(EventTokenError::InvalidToken)
        );

        // 4. Wrong typ (including real-shaped Dashboard agent identity assertion) is rejected.
        let mut agent_header = Header::new(Algorithm::ES384);
        agent_header.kid = Some(key.kid.clone());
        let agent_assertion = encode(
            &agent_header,
            &json!({
                "iss": origin,
                "sub": "agent:reg-123",
                "aud": format!("{origin}/api"),
                "iat": now,
                "exp": now + 3600,
                "jti": "agent-jti-1"
            }),
            &key.encoding,
        )
        .unwrap();
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, agent_assertion.as_bytes())
                .await
                .err(),
            Some(EventTokenError::WrongType)
        );

        // 5. Wrong iss is rejected.
        let wrong_iss = key.sign_event(&sample_event_claims(
            "https://evil.example",
            "tenant-alpha",
            now,
            "delivery-3",
        ));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, wrong_iss.as_bytes())
                .await
                .err(),
            Some(EventTokenError::InvalidToken)
        );

        // 6. Expired exp (past 30s leeway) is rejected.
        let expired = key.sign_event(&json!({
            "iss": origin,
            "aud": "hamster-tenant:tenant-alpha",
            "iat": now - 150,
            "exp": now - 60,
            "jti": "delivery-4",
            "event": valid_claims["event"]
        }));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, expired.as_bytes())
                .await
                .err(),
            Some(EventTokenError::InvalidToken)
        );

        // 7. Future iat (> now + 30s) is rejected.
        let future_iat = key.sign_event(&json!({
            "iss": origin,
            "aud": "hamster-tenant:tenant-alpha",
            "iat": now + 60,
            "exp": now + 150,
            "jti": "delivery-5",
            "event": valid_claims["event"]
        }));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, future_iat.as_bytes())
                .await
                .err(),
            Some(EventTokenError::FutureIssuedAt)
        );

        // 8. Lifetime > 300s is rejected.
        let long_lived = key.sign_event(&json!({
            "iss": origin,
            "aud": "hamster-tenant:tenant-alpha",
            "iat": now,
            "exp": now + 600,
            "jti": "delivery-6",
            "event": valid_claims["event"]
        }));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, long_lived.as_bytes())
                .await
                .err(),
            Some(EventTokenError::LifetimeTooLong)
        );

        // 9. Invalid signature (different key with same kid) is rejected.
        let bad_sig = wrong_key.sign_event(&sample_event_claims(
            &origin,
            "tenant-alpha",
            now,
            "delivery-7",
        ));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, bad_sig.as_bytes())
                .await
                .err(),
            Some(EventTokenError::InvalidToken)
        );

        // 10. Non-ES384 algs (HS256 and ES256) and P-256 JWKS keys are rejected.
        let mut hs_header = Header::new(Algorithm::HS256);
        hs_header.typ = Some(EVENT_TOKEN_TYP.to_owned());
        hs_header.kid = Some(key.kid.clone());
        let hs_token = encode(
            &hs_header,
            &sample_event_claims(&origin, "tenant-alpha", now, "delivery-8"),
            &EncodingKey::from_secret(b"symmetric-secret"),
        )
        .unwrap();
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, hs_token.as_bytes())
                .await
                .err(),
            Some(EventTokenError::WrongAlgorithm)
        );

        let es256_token = p256_key.sign_event(&sample_event_claims(
            &origin,
            "tenant-alpha",
            now,
            "delivery-8-es256",
        ));
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, es256_token.as_bytes())
                .await
                .err(),
            Some(EventTokenError::WrongAlgorithm)
        );

        // Token claiming alg=ES384 for a P-256 JWKS kid fails closed as UnknownKey because
        // parse_es384_keys ignores P-256 keys.
        let mut p256_kid_es384_header = Header::new(Algorithm::ES384);
        p256_kid_es384_header.typ = Some(EVENT_TOKEN_TYP.to_owned());
        p256_kid_es384_header.kid = Some(p256_key.kid.clone());
        let p256_kid_token = encode(
            &p256_kid_es384_header,
            &sample_event_claims(&origin, "tenant-alpha", now, "delivery-8-p256-kid"),
            &key.encoding,
        )
        .unwrap();
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, p256_kid_token.as_bytes())
                .await
                .err(),
            Some(EventTokenError::Jwks(JwksError::UnknownKey))
        );

        // 11. Oversized body (> 4 KiB) is rejected.
        let big = vec![b'a'; MAX_EVENT_TOKEN_BYTES + 1];
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, &big)
                .await
                .err(),
            Some(EventTokenError::TooLarge)
        );

        // 12. Unknown field in `event` is rejected (`deny_unknown_fields`).
        let mut extra_field = sample_event_claims(&origin, "tenant-alpha", now, "delivery-9");
        extra_field["event"]["title"] = json!("leaked title");
        let extra_tok = key.sign_event(&extra_field);
        assert_eq!(
            verify_event_token(&hosted, &jwks, &replays, now, extra_tok.as_bytes())
                .await
                .err(),
            Some(EventTokenError::InvalidToken)
        );

        // 13. Missing JWKS (404) on a fresh cache fails closed.
        *jwks_state.write().await = (StatusCode::NOT_FOUND, Vec::new());
        let fresh_jwks = JwksCache::new();
        let fresh_tok = key.sign_event(&sample_event_claims(
            &origin,
            "tenant-alpha",
            now,
            "delivery-10",
        ));
        assert_eq!(
            verify_event_token(&hosted, &fresh_jwks, &replays, now, fresh_tok.as_bytes())
                .await
                .err(),
            Some(EventTokenError::Jwks(JwksError::FetchFailed))
        );
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_hosted_webhook_jwt_reconciles_pr_preserves_title_and_enforces_mode_separation()
    -> anyhow::Result<()> {
        let _serial = WEBHOOK_TEST_LOCK.lock().await;
        studio_db::test_util::isolated("hosted_github_webhook_jwt", |pool| async move {
            let key = TestEcKey::generate("kid-live");
            let p256_key = TestEcKey::generate_p256("kid-live-p256");
            let hits = Arc::new(AtomicUsize::new(0));
            let live_jwks =
                serde_json::to_vec(&json!({ "keys": [key.jwk, p256_key.jwk] })).unwrap();
            let jwks_state = Arc::new(tokio::sync::RwLock::new((StatusCode::OK, live_jwks)));
            let origin = spawn_jwks_server(jwks_state.clone(), hits.clone()).await;

            let mut state = test_state(&pool).await?;
            let mut config = (*state.config).clone();
            config.federation = FederationConfig {
                mode: Mode::Tenant,
                dashboard_origin: Some(origin.clone()),
                tenant_id: Some("tenant-live".into()),
                allow_loopback: true,
                ..Default::default()
            };
            state.config = Arc::new(config);

            let (actor, org, project, thread) =
                seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 7, "hosted-proj").await?;
            // Seed an initial `raised` activity entry with a real PR title to verify hosted
            // events (which carry no title) preserve it instead of overwriting with empty/fallback.
            sqlx::query(
                "INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,data,operation_id)
                 VALUES($1,$2,$3,$4,'change','change','github:9:7',$5,$6)",
            )
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .bind(json!({"state": "raised", "title": "Preserve my real PR title", "headSha": "1".repeat(40)}))
            .bind(format!("change:raised:{project}:github:9:7:{}", "1".repeat(40)))
            .execute(&pool)
            .await?;

            let router = crate::router(state.clone());
            let now = Utc::now().timestamp();

            // Hosted mode: no local webhook secret configured.
            {
                let _no_secret = install_test_webhook_secret(None);

                // 1. Raw GitHub HMAC is rejected (401) in hosted mode.
                let raw_body = serde_json::to_vec(&json!({
                    "action": "synchronize",
                    "installation": { "id": 42 },
                    "repository": { "id": 9 },
                    "pull_request": {
                        "number": 7,
                        "title": "HMAC attempt",
                        "head": { "sha": "2".repeat(40) }
                    }
                }))?;
                let raw_sig = sign_payload(b"some-secret", &raw_body);
                assert_eq!(
                    send_webhook(&router, "pull_request", Some(&raw_sig), raw_body).await,
                    StatusCode::UNAUTHORIZED
                );

                // 2. Valid ES384 token for ANOTHER tenant is rejected (401), and ES256 token is rejected (401).
                let wrong_tenant_tok = key.sign_event(&sample_event_claims(
                    &origin,
                    "other-tenant",
                    now,
                    "live-jti-wrong-aud",
                ));
                let resp = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/github/webhook")
                            .header("content-type", "application/jwt")
                            .body(Body::from(wrong_tenant_tok))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

                let es256_tok = p256_key.sign_event(&sample_event_claims(
                    &origin,
                    "tenant-live",
                    now,
                    "live-jti-es256-reject",
                ));
                let resp = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/github/webhook")
                            .header("content-type", "application/jwt")
                            .body(Body::from(es256_tok))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

                // 3. Valid ES384 synchronize token reconciles PR and preserves stored title.
                let head_v2 = "2".repeat(40);
                let sync_tok = key.sign_event(&json!({
                    "iss": origin,
                    "aud": "hamster-tenant:tenant-live",
                    "iat": now,
                    "exp": now + 90,
                    "jti": "live-jti-sync-1",
                    "event": {
                        "type": "pull_request",
                        "action": "synchronize",
                        "installation_id": 42,
                        "repository_id": 9,
                        "number": 7,
                        "head_sha": head_v2,
                        "before": "1".repeat(40),
                        "merged": false,
                        "merged_at": null,
                        "closed_at": null
                    }
                }));
                let resp = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/github/webhook")
                            .header("content-type", "application/jwt")
                            .body(Body::from(sync_tok.clone()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK);

                // Replaying the same jti is rejected (401).
                let replay = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/github/webhook")
                            .header("content-type", "application/jwt")
                            .body(Body::from(sync_tok))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

                let updated_title: String = sqlx::query_scalar(
                    "SELECT data->>'title' FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='updated'",
                )
                .bind(thread)
                .fetch_one(&pool)
                .await?;
                assert_eq!(updated_title, "Preserve my real PR title");

                // 4. Valid ES384 merged token marks PR merged, preserves title, and completes thread.
                let merged_at = (Utc::now() + chrono::Duration::seconds(5)).to_rfc3339();
                let merge_tok = key.sign_event(&json!({
                    "iss": origin,
                    "aud": "hamster-tenant:tenant-live",
                    "iat": now,
                    "exp": now + 90,
                    "jti": "live-jti-merge-1",
                    "event": {
                        "type": "pull_request",
                        "action": "closed",
                        "installation_id": 42,
                        "repository_id": 9,
                        "number": 7,
                        "head_sha": head_v2,
                        "before": null,
                        "merged": true,
                        "merged_at": merged_at,
                        "closed_at": merged_at
                    }
                }));
                let resp = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/github/webhook")
                            .header("content-type", "application/jwt")
                            .body(Body::from(merge_tok))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK);

                let merged_title: String = sqlx::query_scalar(
                    "SELECT data->>'title' FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='merged'",
                )
                .bind(thread)
                .fetch_one(&pool)
                .await?;
                assert_eq!(merged_title, "Preserve my real PR title");
                assert!(
                    crate::team_work::status::is_thread_done(&pool, thread, "discovery", None)
                        .await?,
                    "hosted merged event must mark thread Done"
                );
            }

            // 5. Self-hosted mode (local webhook secret set) rejects valid JWT and accepts HMAC.
            {
                let secret = "self-hosted-secret";
                let _with_secret = install_test_webhook_secret(Some(secret.into()));
                let valid_tok = key.sign_event(&sample_event_claims(
                    &origin,
                    "tenant-live",
                    now,
                    "live-jti-self-hosted-reject",
                ));
                let resp = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri("/api/v1/github/webhook")
                            .header("content-type", "application/jwt")
                            .body(Body::from(valid_tok))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

                let ping = br#"{"zen":"self-hosted"}"#.to_vec();
                let sig = sign_payload(secret.as_bytes(), &ping);
                assert_eq!(
                    send_webhook(&router, "ping", Some(&sig), ping).await,
                    StatusCode::OK
                );
            }

            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_hosted_repository_renamed_updates_once_and_fails_closed() -> anyhow::Result<()>
    {
        let _serial = WEBHOOK_TEST_LOCK.lock().await;
        studio_db::test_util::isolated("hosted_github_renamed", |pool| async move {
            let key = TestEcKey::generate("kid-rename");
            let jwks = Arc::new(tokio::sync::RwLock::new((StatusCode::OK, key.jwks_bytes())));
            let origin = spawn_jwks_server(jwks, Arc::default()).await;
            let hosted = HostedWebhookConfig {
                origin: origin.clone(),
                tenant_id: "tenant-live".into(),
            };
            let state = test_state(&pool).await?;
            let (_, _, project, _) =
                seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 7, "hosted").await?;
            let (cache, replays) = (JwksCache::new(), ReplayCache::new());
            let now = Utc::now().timestamp();
            let token = |jti: &str, event: Value| {
                let mut claims = sample_event_claims(&origin, "tenant-live", now, jti);
                claims["event"] = event;
                key.sign_event(&claims)
            };
            let event = |action: &str, name: Value| {
                json!({
                    "type": "repository", "action": action, "installation_id": 42,
                    "repository_id": 9, "full_name": name, "default_branch": "trunk",
                })
            };
            let send = |token: String| {
                let (state, hosted, cache, replays) = (&state, &hosted, &cache, &replays);
                async move {
                    handle_hosted(state, hosted, cache, replays, now, token.as_bytes())
                        .await
                        .status()
                }
            };
            let stored = || async {
                sqlx::query_as::<_, (String, String)>(
                    "SELECT full_name,default_branch FROM project_repositories WHERE project_id=$1",
                )
                .bind(project)
                .fetch_one(&pool)
                .await
            };

            let renamed = token("rename-1", event("renamed", json!("owner/renamed")));
            assert_eq!(send(renamed.clone()).await, StatusCode::OK);
            let now_named = ("owner/renamed".to_owned(), "trunk".to_owned());
            assert_eq!(stored().await?, now_named);
            // A replay of an accepted token changes nothing, even after the name moved on.
            sqlx::query("UPDATE project_repositories SET full_name='owner/later'")
                .execute(&pool)
                .await?;
            assert_eq!(send(renamed).await, StatusCode::UNAUTHORIZED);
            assert_eq!(stored().await?.0, "owner/later");
            let transferred = token("rename-2", event("transferred", json!("new-owner/renamed")));
            assert_eq!(send(transferred).await, StatusCode::OK);
            assert_eq!(stored().await?.0, "new-owner/renamed");

            let mut with_finding = event("renamed", json!("owner/other"));
            with_finding["delivery_id"] = json!("delivery-1");
            for (index, refused) in [
                event("renamed", json!("owner/..")),
                event("renamed", json!("../repo")),
                event("renamed", json!("owner/repo/pulls")),
                event("renamed", Value::Null),
                event("edited", json!("owner/other")),
                event("deleted", json!("owner/other")),
                with_finding,
            ]
            .into_iter()
            .enumerate()
            {
                let refused = token(&format!("refused-{index}"), refused);
                assert_eq!(send(refused).await, StatusCode::UNAUTHORIZED, "{index}");
                assert_eq!(stored().await?.0, "new-owner/renamed", "{index}");
            }

            // Another installation's event is accepted and matches nothing here.
            let mut foreign = event("renamed", json!("owner/foreign"));
            foreign["installation_id"] = json!(43);
            assert_eq!(send(token("foreign", foreign)).await, StatusCode::OK);
            assert_eq!(stored().await?.0, "new-owner/renamed");

            // A failed write releases the token, so the Dashboard's retry is not a replay.
            let retried = token("retried", event("renamed", json!("owner/retried")));
            sqlx::query("ALTER TABLE project_repositories RENAME TO away")
                .execute(&pool)
                .await?;
            assert_eq!(send(retried.clone()).await, StatusCode::SERVICE_UNAVAILABLE);
            sqlx::query("ALTER TABLE away RENAME TO project_repositories")
                .execute(&pool)
                .await?;
            assert_eq!(send(retried).await, StatusCode::OK);
            assert_eq!(stored().await?.0, "owner/retried");
            Ok(())
        })
        .await
    }
}

#[path = "webhook/intake_tests.rs"]
mod intake_tests;

#[path = "webhook/rename_tests.rs"]
mod rename_tests;
