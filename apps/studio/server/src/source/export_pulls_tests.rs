use super::*;

#[test]
fn remote_branch_names_are_unambiguous_and_safe() {
    let thread = Uuid::parse_str("9fc53e4d-9179-4c2c-bae0-948dd99c9c9b").unwrap();
    assert_eq!(
        remote_branch_name(thread, ""),
        "threads/9fc53e4d-9179-4c2c-bae0-948dd99c9c9b"
    );
    let a = remote_branch_name(thread, "alice/fix-a");
    let b = remote_branch_name(thread, "alice/fix_a");
    let c = remote_branch_name(thread, "alice/fix-a/sub");
    assert!(a.starts_with(&format!("hamster/{thread}/alice-fix-a-")));
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert!(!a.starts_with("threads/"));
    assert!(is_safe_mirrored_branch(&a, "main"));
    assert!(is_safe_mirrored_branch("threads/123", "main"));
    assert!(!is_safe_mirrored_branch("main", "main"));
    assert!(!is_safe_mirrored_branch("alice/fix-a", "main"));
    assert!(!is_safe_mirrored_branch("", "main"));
    assert!(!is_safe_mirrored_branch("hamster/x", "hamster/x"));
}

#[test]
fn pr_title_prefers_change_title_then_thread_title_then_default() {
    assert_eq!(
        pr_title(Some("Add export diagnostics"), Some("Wave 1 thread")),
        "Add export diagnostics"
    );
    assert_eq!(
        pr_title(Some("   "), Some("Wave 1 thread")),
        "Wave 1 thread"
    );
    assert_eq!(pr_title(None, None), format!("Change from {PRODUCT_NAME}"));
    let long = "x".repeat(250);
    assert_eq!(pr_title(Some(&long), None).chars().count(), 200);
}

#[test]
fn pr_body_includes_description_links_evidence_and_notice() {
    let change_url = "https://foundry.example/#releases?project=p&change=submission%3A1";
    let thread_url = "https://foundry.example/#thread=t";
    let body = pr_body(
        Some("Adds actionable error diagnostics to remote exports."),
        change_url,
        thread_url,
        2,
        SyncMode::MirrorOnly,
    );
    assert!(body.contains("Adds actionable error diagnostics"));
    assert!(body.contains("---"));
    assert!(body.contains(change_url));
    assert!(body.contains(thread_url));
    assert!(body.contains("Evidence: 2 items attached"));
    assert!(body.contains("Do not merge it here."));
    assert!(!body.contains("Studio"));
    assert!(!body.contains("Supabuild"));

    let no_desc = pr_body(None, change_url, thread_url, 0, SyncMode::MirrorOnly);
    assert!(!no_desc.contains("---"));
    assert!(!no_desc.contains("Evidence:"));

    let huge = "a".repeat(DESCRIPTION_BODY_MAX + 50);
    let truncated = pr_body(Some(&huge), change_url, thread_url, 1, SyncMode::MirrorOnly);
    assert!(truncated.contains('…'));
    assert!(truncated.contains("Evidence: 1 item attached"));
}

#[test]
fn the_body_matches_the_sync_mode() {
    let change_url = "https://foundry.example/#releases?project=p&change=submission%3A1";
    let thread_url = "https://foundry.example/#thread=t";
    let mirror = pr_body(None, change_url, thread_url, 0, SyncMode::MirrorOnly);
    assert!(mirror.contains("Do not merge it here."));
    assert!(!mirror.contains("skips review"));

    let two_way = pr_body(None, change_url, thread_url, 0, SyncMode::TwoWay);
    assert!(two_way.contains("You can merge here or in"));
    assert!(two_way.contains("skips review"));
    assert!(!two_way.contains("Do not merge it here."));
}

#[cfg(unix)]
mod db_tests {
    use super::*;
    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path, Request, State},
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::{any, get, patch, post},
    };
    use serde_json::{Value, json};
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path as FsPath, PathBuf},
        process::Command as StdCommand,
        sync::{Arc, Mutex},
    };

    #[derive(Default)]
    struct MockHost {
        next_pr: u64,
        pulls: Vec<Value>,
        comments: Vec<(String, String)>,
        force_api_status: Option<(StatusCode, String)>,
    }

    #[derive(Clone)]
    struct LoopbackServer {
        git_root: PathBuf,
        origin: String,
        host: Arc<Mutex<MockHost>>,
    }

    fn run_git(dir: &FsPath, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    async fn git_http(State(srv): State<LoopbackServer>, req: Request) -> impl IntoResponse {
        let method = req.method().as_str().to_owned();
        let path = req.uri().path().to_owned();
        let query = req.uri().query().unwrap_or_default().to_owned();
        let content_type = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap_or_default();

        let exec_path = StdCommand::new("git")
            .arg("--exec-path")
            .output()
            .expect("git --exec-path");
        let backend = PathBuf::from(String::from_utf8_lossy(&exec_path.stdout).trim())
            .join("git-http-backend");

        let mut child = tokio::process::Command::new(backend)
            .env("GIT_PROJECT_ROOT", &srv.git_root)
            .env("GIT_HTTP_EXPORT_ALL", "1")
            .env("REQUEST_METHOD", method)
            .env("PATH_INFO", path)
            .env("QUERY_STRING", query)
            .env("CONTENT_TYPE", content_type)
            .env("CONTENT_LENGTH", body.len().to_string())
            .env("REMOTE_USER", "test")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn git-http-backend");

        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(&body).await;
        }
        let out = child
            .wait_with_output()
            .await
            .expect("wait git-http-backend");
        let raw = out.stdout;
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4))
            .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)));
        let (head_bytes, payload) = match split {
            Some((pos, sep)) => (&raw[..pos], raw[pos + sep..].to_vec()),
            None => (&[][..], raw),
        };
        let mut status = StatusCode::OK;
        let mut headers = HeaderMap::new();
        for line in String::from_utf8_lossy(head_bytes).lines() {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("status") {
                    if let Some(code) = v.split_whitespace().next().and_then(|s| s.parse().ok())
                        && let Ok(parsed) = StatusCode::from_u16(code)
                    {
                        status = parsed;
                    }
                } else if let (Ok(name), Ok(val)) = (
                    axum::http::header::HeaderName::from_bytes(k.as_bytes()),
                    axum::http::header::HeaderValue::from_str(v),
                ) {
                    headers.append(name, val);
                }
            }
        }
        (status, headers, Bytes::from(payload))
    }

    async fn list_pulls(State(srv): State<LoopbackServer>) -> impl IntoResponse {
        let state = srv.host.lock().unwrap();
        if let Some((code, msg)) = &state.force_api_status {
            return (*code, msg.clone()).into_response();
        }
        let open: Vec<Value> = state
            .pulls
            .iter()
            .filter(|p| p["state"] == "open")
            .cloned()
            .collect();
        (StatusCode::OK, Json(Value::Array(open))).into_response()
    }

    async fn open_pull(
        State(srv): State<LoopbackServer>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let mut state = srv.host.lock().unwrap();
        if let Some((code, msg)) = &state.force_api_status {
            return (*code, msg.clone()).into_response();
        }
        state.next_pr += 1;
        let num = state.next_pr;
        let pr = json!({
            "number": num,
            "state": "open",
            "title": body["title"],
            "body": body["body"],
            "html_url": format!("{}/remote/app/pulls/{num}", srv.origin),
            "head": {"ref": body["head"], "repo": {"id": 1}},
            "base": {"ref": body["base"], "repo": {"id": 1}},
        });
        state.pulls.push(pr.clone());
        (StatusCode::CREATED, Json(pr)).into_response()
    }

    async fn patch_pull(
        State(srv): State<LoopbackServer>,
        Path(number): Path<u64>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let mut state = srv.host.lock().unwrap();
        if let Some((code, msg)) = &state.force_api_status {
            return (*code, msg.clone()).into_response();
        }
        let Some(pr) = state.pulls.iter_mut().find(|p| p["number"] == number) else {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        };
        if let Some(title) = body.get("title") {
            pr["title"] = title.clone();
        }
        if let Some(text) = body.get("body") {
            pr["body"] = text.clone();
        }
        if let Some(st) = body.get("state") {
            pr["state"] = st.clone();
        }
        (StatusCode::OK, Json(pr.clone())).into_response()
    }

    async fn comment_issue(
        State(srv): State<LoopbackServer>,
        Path(number): Path<String>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let mut state = srv.host.lock().unwrap();
        if let Some((code, msg)) = &state.force_api_status {
            return (*code, msg.clone()).into_response();
        }
        state
            .comments
            .push((number, body["body"].as_str().unwrap_or_default().to_owned()));
        (StatusCode::CREATED, Json(json!({"id": 1}))).into_response()
    }

    /// End-to-end DB + loopback Git HTTP + PR API validation of all 4 Wave 1 improvements:
    /// 1. Local-session raised changes mirror as PRs (multiple changes on one thread, re-submission update).
    /// 2. Rich PR title/body with change description, Hamster change & thread links, and evidence count.
    /// 3. Remote mirrored branch deletion after rejection and after Gitea merge (+ merge comment).
    /// 4. Sanitized actionable error diagnostics persisted and projected in `pullRequestDetail`.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn local_session_changes_mirror_update_clean_up_and_report_diagnostics()
    -> anyhow::Result<()> {
        use crate::system_mcp::events::tests::{member, state_for};
        studio_db::test_util::isolated("wave1_export_pulls", |pool| async move {
            let tmp = tempfile::tempdir()?;
            let git_root = tmp.path().join("git");
            let ours_bare = git_root.join("ours/app.git");
            let remote_bare = git_root.join("remote/app.git");
            let work = tmp.path().join("work");
            std::fs::create_dir_all(&ours_bare)?;
            std::fs::create_dir_all(&remote_bare)?;
            std::fs::create_dir_all(&work)?;

            run_git(&ours_bare, &["init", "--bare", "-b", "main"]);
            run_git(&remote_bare, &["init", "--bare", "-b", "main"]);
            run_git(&ours_bare, &["config", "http.receivepack", "true"]);
            run_git(&remote_bare, &["config", "http.receivepack", "true"]);

            // Populate Our Git with main + two local-session branches (alice/feat, bob/fix).
            run_git(&work, &["init", "-b", "main"]);
            std::fs::write(work.join("README.md"), "base\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "init"]);
            let base_sha = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(
                &work,
                &["remote", "add", "ours", ours_bare.to_str().unwrap()],
            );
            run_git(&work, &["push", "ours", "main"]);

            run_git(&work, &["checkout", "-b", "alice/feat"]);
            std::fs::write(work.join("alice.txt"), "v1\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "feat: alice v1"]);
            let alice_v1 = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(&work, &["push", "ours", "alice/feat"]);

            run_git(&work, &["checkout", "main"]);
            run_git(&work, &["checkout", "-b", "bob/fix"]);
            std::fs::write(work.join("bob.txt"), "bob\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "fix: bob"]);
            let bob_sha = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(&work, &["push", "ours", "bob/fix"]);

            // Fake gcloud secret store binary for local testing.
            let gcloud = tmp.path().join("fake-gcloud.sh");
            std::fs::write(
                &gcloud,
                "#!/bin/sh\nprintf 'test-export-secret-token'\n",
            )?;
            std::fs::set_permissions(&gcloud, std::fs::Permissions::from_mode(0o755))?;
            unsafe {
                std::env::set_var("STUDIO_DEV_SOURCE_EXPORT", "loopback");
                std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "our-git-test-token");
                std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &gcloud);
                std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-test");
                std::env::remove_var("STUDIO_PROJECT_SECRETS_SECRET");
            }

            // Start loopback Git HTTP + Gitea PR API server.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            let origin = format!("http://127.0.0.1:{}", addr.port());
            let host_state = Arc::new(Mutex::new(MockHost::default()));
            let srv = LoopbackServer {
                git_root: git_root.clone(),
                origin: origin.clone(),
                host: host_state.clone(),
            };
            let app = Router::new()
                .route("/api/v1/repos/remote/app/pulls", get(list_pulls).post(open_pull))
                .route("/api/v1/repos/remote/app/pulls/{number}", patch(patch_pull))
                .route(
                    "/api/v1/repos/remote/app/issues/{number}/comments",
                    post(comment_issue),
                )
                .fallback(any(git_http))
                .with_state(srv);
            let server_task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });

            let state = state_for(pool.clone()).await?;
            let admin = member(&state, "Admin").await?;
            let repo_id = Uuid::new_v4();
            let thread_id = Uuid::new_v4();
            let secret_ref = format!("system-project-{}-{}", admin.project_id, Uuid::new_v4());
            let our_remote_url = format!("{origin}/ours/app.git");
            let export_remote_url = format!("{origin}/remote/app.git");

            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'test','our-git','token','w1','organization',$2,'w1','w1','w1','active',$3)")
                .bind(repo_id).bind(admin.org_id).bind(json!({"remote": our_remote_url})).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/app','main',true)")
                .bind(repo_id).bind(admin.project_id).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
                .bind(thread_id).bind(admin.org_id).bind(admin.project_id).bind(admin.actor_id).bind(json!({"title":"Wave 1 Thread"})).execute(&pool).await?;
            sqlx::query("INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by) VALUES($1,$2,'gitea',$3,$4,$5)")
                .bind(repo_id).bind(admin.project_id).bind(&export_remote_url).bind(&secret_ref).bind(admin.actor_id).execute(&pool).await?;

            // 1. Base-branch export pushes main.
            crate::source::export::reconcile(&state).await?;
            assert_eq!(run_git(&remote_bare, &["rev-parse", "refs/heads/main"]), base_sha);

            // 2. Insert two local-session raised changes on the SAME thread, plus 1 evidence item on alice's change.
            let alice_sub = Uuid::new_v4();
            let bob_sub = Uuid::new_v4();
            let tree = run_git(&work, &["rev-parse", "HEAD^{tree}"]);
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description,file_stats) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,'alice/feat','Alice feature summary.',$9)")
                .bind(alice_sub).bind(admin.project_id).bind(thread_id).bind(repo_id)
                .bind(&base_sha).bind(&alice_v1).bind(&tree).bind(admin.actor_id)
                .bind(json!({"subject":"Alice custom title","subjectFrom":"raiser"}))
                .execute(&pool).await?;
            let media_id = Uuid::new_v4();
            sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',10,repeat('a',64),'shot','{}','ready',now())")
                .bind(media_id).bind(admin.org_id).bind(admin.project_id).bind(admin.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'change',$3,'upload',$4)")
                .bind(Uuid::new_v4()).bind(media_id).bind(format!("submission:{alice_sub}")).bind(admin.actor_id).execute(&pool).await?;

            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,'bob/fix','Bob bugfix.')")
                .bind(bob_sub).bind(admin.project_id).bind(thread_id).bind(repo_id)
                .bind(&base_sha).bind(&bob_sha).bind(&tree).bind(admin.actor_id)
                .execute(&pool).await?;

            // Reconcile both local-session PRs.
            reconcile(&state).await?;
            reconcile(&state).await?;
            {
                let h = host_state.lock().unwrap();
                assert_eq!(h.pulls.len(), 2, "both local-session changes opened distinct PRs");
                let alice_pr = h.pulls.iter().find(|p| p["title"] == "Alice custom title").expect("alice PR");
                let body = alice_pr["body"].as_str().unwrap();
                assert!(body.contains("Alice feature summary."), "{body}");
                assert!(body.contains("Evidence: 1 item attached"), "{body}");
                assert!(body.contains(&format!("/projects/{}/changes/submission:{alice_sub}", admin.project_id)), "{body}");
                assert!(body.contains(&format!("/threads/{thread_id}")), "{body}");
                assert!(body.contains("Do not merge it here."), "{body}");
                let bob_pr = h.pulls.iter().find(|p| p["title"] == "Wave 1 Thread").expect("bob PR fell back to thread title");
                assert_ne!(alice_pr["head"]["ref"], bob_pr["head"]["ref"]);
            }

            // 3. Re-submit alice/feat with a new commit + updated title/description -> updates PR!
            run_git(&work, &["checkout", "alice/feat"]);
            std::fs::write(work.join("alice.txt"), "v2\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "feat: alice v2"]);
            let alice_v2 = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(&work, &["push", "ours", "alice/feat"]);
            sqlx::query("UPDATE source_submissions SET head_sha=$2,description='Alice updated summary.',file_stats=$3 WHERE id=$1")
                .bind(alice_sub).bind(&alice_v2)
                .bind(json!({"subject":"Alice updated title","subjectFrom":"raiser"}))
                .execute(&pool).await?;
            reconcile(&state).await?;
            {
                let h = host_state.lock().unwrap();
                assert_eq!(h.pulls.len(), 2, "re-submission updates existing PR instead of opening a duplicate");
                let alice_pr = h.pulls.iter().find(|p| p["title"] == "Alice updated title").expect("updated alice PR");
                assert!(alice_pr["body"].as_str().unwrap().contains("Alice updated summary."));
            }

            // 4. Reject bob/fix -> closes PR AND deletes remote mirrored branch (leaving main intact).
            let bob_remote_branch = remote_branch_name(thread_id, "bob/fix");
            assert!(run_git(&remote_bare, &["show-ref"]).contains(&bob_remote_branch));
            sqlx::query("UPDATE source_submissions SET state='rejected' WHERE id=$1")
                .bind(bob_sub).execute(&pool).await?;
            reconcile(&state).await?;
            assert!(!run_git(&remote_bare, &["show-ref"]).contains(&bob_remote_branch), "bob remote branch deleted");
            assert!(run_git(&remote_bare, &["show-ref"]).contains("refs/heads/main"), "base branch untouched");

            // 5. Simulate 403 missing PR scope on alice merge -> sanitized actionable diagnostic stored & projected!
            let alice_remote_branch = remote_branch_name(thread_id, "alice/feat");
            sqlx::query("UPDATE source_submissions SET state='merged',merge_sha=$2 WHERE id=$1")
                .bind(alice_sub).bind(&alice_v2).execute(&pool).await?;
            {
                let mut h = host_state.lock().unwrap();
                h.force_api_status = Some((
                    StatusCode::FORBIDDEN,
                    r#"{"message":"Resource not accessible","token":"test-export-secret-token"}"#.into(),
                ));
            }
            assert!(reconcile(&state).await.is_err());
            let targets = crate::source::export::targets(&mut *pool.acquire().await?, admin.project_id).await?;
            let pr_detail = targets[0]["pullRequestDetail"].as_str().expect("pullRequestDetail set");
            assert!(pr_detail.contains("cannot manage pull requests"), "{pr_detail}");
            assert!(!pr_detail.contains("test-export-secret-token"), "token must never leak");
            assert!(!pr_detail.contains("Studio"), "never say Studio");

            // 6. Clear simulated 403 and reset backoff -> Gitea merge comment + close + delete remote branch + clear error!
            {
                let mut h = host_state.lock().unwrap();
                h.force_api_status = None;
            }
            sqlx::query("UPDATE source_export_pulls SET attempted_at=now() - interval '2 hours' WHERE repository_id=$1")
                .bind(repo_id).execute(&pool).await?;
            reconcile(&state).await?;
            assert!(!run_git(&remote_bare, &["show-ref"]).contains(&alice_remote_branch), "alice remote branch deleted after merge");
            {
                let h = host_state.lock().unwrap();
                assert_eq!(h.comments.len(), 1, "Gitea merge comment posted");
                assert!(h.comments[0].1.contains(&alice_v2));
                assert!(h.pulls.iter().all(|p| p["state"] == "closed"));
            }
            let targets = crate::source::export::targets(&mut *pool.acquire().await?, admin.project_id).await?;
            assert!(targets[0]["pullRequestDetail"].is_null(), "error cleared after recovery");

            // 7. Existing regression checks: delivery sandbox submission (source_branch IS NULL)
            //    on the same thread mirrors to threads/<thread>, closes, and cleans up its branch.
            let sandbox_branch = format!("threads/{thread_id}");
            run_git(&work, &["checkout", "main"]);
            run_git(&work, &["checkout", "-b", &sandbox_branch]);
            std::fs::write(work.join("sandbox.txt"), "sandbox\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "feat: sandbox delivery"]);
            let sandbox_sha = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(&work, &["push", "ours", &sandbox_branch]);

            let sandbox_sub = Uuid::new_v4();
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,NULL,'Delivery sandbox summary.')")
                .bind(sandbox_sub).bind(admin.project_id).bind(thread_id).bind(repo_id)
                .bind(&base_sha).bind(&sandbox_sha).bind(&tree).bind(admin.actor_id)
                .execute(&pool).await?;
            reconcile(&state).await?;
            assert!(run_git(&remote_bare, &["show-ref"]).contains(&format!("refs/heads/{sandbox_branch}")), "sandbox branch pushed");
            {
                let h = host_state.lock().unwrap();
                assert_eq!(h.pulls.len(), 3, "delivery sandbox submission opened its own PR");
                let sandbox_pr = h.pulls.iter().find(|p| p["head"]["ref"] == sandbox_branch).expect("sandbox PR");
                assert!(sandbox_pr["body"].as_str().unwrap().contains("Delivery sandbox summary."));
            }
            sqlx::query("UPDATE source_submissions SET state='rejected' WHERE id=$1")
                .bind(sandbox_sub).execute(&pool).await?;
            reconcile(&state).await?;
            assert!(!run_git(&remote_bare, &["show-ref"]).contains(&format!("refs/heads/{sandbox_branch}")), "sandbox remote branch cleaned up on rejection");

            // 8. Existing regression checks: base-branch fast-forward push + diverged detection.
            run_git(&work, &["checkout", "main"]);
            std::fs::write(work.join("ff.txt"), "fast-forward\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "chore: ff main"]);
            let ff_sha = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(&work, &["push", "ours", "main"]);
            sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at,observed_at) VALUES($1,$2,'our_git',$3,'refs/heads/main',$4,$5,'test:ff',now(),now())")
                .bind(Uuid::new_v4()).bind(admin.project_id).bind(repo_id.to_string()).bind(&ff_sha).bind(&tree)
                .execute(&pool).await?;
            crate::source::export::reconcile(&state).await?;
            assert_eq!(run_git(&remote_bare, &["rev-parse", "refs/heads/main"]), ff_sha, "base branch fast-forwarded");

            // Create an out-of-band commit on remote main AND a different commit on Our Git main -> diverged!
            let remote_work = tmp.path().join("remote-work");
            std::fs::create_dir_all(&remote_work)?;
            run_git(&remote_work, &["clone", remote_bare.to_str().unwrap(), "."]);
            std::fs::write(remote_work.join("remote-only.txt"), "diverged\n")?;
            run_git(&remote_work, &["add", "."]);
            run_git(&remote_work, &["commit", "-m", "remote-only commit"]);
            let remote_only_sha = run_git(&remote_work, &["rev-parse", "HEAD"]);
            run_git(&remote_work, &["push", "origin", "main"]);

            std::fs::write(work.join("ours-only.txt"), "ours\n")?;
            run_git(&work, &["add", "."]);
            run_git(&work, &["commit", "-m", "ours-only commit"]);
            let ours_only_sha = run_git(&work, &["rev-parse", "HEAD"]);
            run_git(&work, &["push", "ours", "main"]);
            sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at,observed_at) VALUES($1,$2,'our_git',$3,'refs/heads/main',$4,$5,'test:div',now(),now() + interval '1 second')")
                .bind(Uuid::new_v4()).bind(admin.project_id).bind(repo_id.to_string()).bind(&ours_only_sha).bind(&tree)
                .execute(&pool).await?;
            crate::source::export::reconcile(&state).await?;
            assert_eq!(run_git(&remote_bare, &["rev-parse", "refs/heads/main"]), remote_only_sha, "diverged remote main must never be force-pushed");
            let targets = crate::source::export::targets(&mut *pool.acquire().await?, admin.project_id).await?;
            assert_eq!(targets[0]["state"], "diverged");
            assert!(targets[0]["detail"].as_str().unwrap().contains("Our Git does not have"));

            server_task.abort();
            Ok(())
        })
        .await
    }
}
