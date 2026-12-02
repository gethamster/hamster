use super::*;

/// Only an HTTPS repository address with no credential or query is accepted;
/// plain HTTP is for a Git host on a developer's own machine.
#[test]
fn remote_is_https_without_credentials() {
    for remote in [
        "https://gitlab.com/team/app.git",
        "https://git.example.com:8443/team/app",
    ] {
        assert!(parse_remote(remote, false).is_ok(), "{remote}");
    }
    for remote in [
        "http://gitlab.com/team/app.git",
        "http://localhost:3000/team/app.git",
        "ssh://git@gitlab.com/team/app.git",
        "git@gitlab.com:team/app.git",
        "file:///srv/git/app.git",
        "https://user:secret@gitlab.com/team/app.git",
        "https://token@gitlab.com/team/app.git",
        "https://gitlab.com/team/app.git?x=1",
        "https://gitlab.com./team/app.git",
        "https://gitlab.com/",
        "https://gitlab.com",
    ] {
        assert!(parse_remote(remote, false).is_err(), "{remote}");
    }
    assert!(parse_remote("http://localhost:3000/team/app.git", true).is_ok());
    assert!(parse_remote("http://gitlab.com/team/app.git", true).is_err());
}

/// A host that resolves to a private or loopback address is refused, and an accepted
/// host is pinned to the address that was checked.
#[tokio::test]
async fn private_addresses_are_refused_and_public_ones_pinned() {
    for remote in [
        "https://127.0.0.1/team/app.git",
        "https://10.0.0.5/team/app.git",
        "https://169.254.169.254/team/app.git",
        "https://[::1]/team/app.git",
        "https://localhost/team/app.git",
    ] {
        let url = parse_remote(remote, false).unwrap();
        assert!(pinned(&url, false).await.is_err(), "{remote}");
    }
    // An address needs no pin; a host name is pinned, to an IPv4 address when it has one.
    let public = parse_remote("https://8.8.8.8/team/app.git", false).unwrap();
    assert_eq!(pinned(&public, false).await.unwrap(), None);
    let literal = parse_remote("http://[::1]:3000/team/app.git", true).unwrap();
    assert_eq!(pinned(&literal, true).await.unwrap(), None);
    let local = parse_remote("http://localhost:3000/team/app.git", true).unwrap();
    let pin = pinned(&local, true).await.unwrap();
    assert_eq!(
        pin.as_deref(),
        Some("http.curloptResolve=localhost:3000:127.0.0.1")
    );
    assert_eq!(
        with_pin(&pin, &["ls-remote"]),
        [
            "-c",
            "http.curloptResolve=localhost:3000:127.0.0.1",
            "ls-remote"
        ]
    );
    assert_eq!(with_pin(&None, &["ls-remote"]), ["ls-remote"]);
}

/// Only a branch Git would not fast-forward is a divergence; a host that refuses the
/// push, a wrong token and an unreachable host are failures that Studio retries sooner.
#[test]
fn only_a_refused_fast_forward_is_a_divergence() {
    let tip = || "a".repeat(40);
    assert_eq!(
        outcome(
            0,
            "To https://host/app.git\n*\trefs/heads/base:refs/heads/main\t[new branch]\nDone\n",
            "",
            tip()
        ),
        Pushed::Current(tip())
    );
    assert_eq!(
        outcome(
            1,
            "To https://host/app.git\n!\trefs/heads/base:refs/heads/main\t[rejected] (fetch first)\nDone\n",
            "",
            tip()
        ),
        Pushed::Diverged
    );
    assert_eq!(
        outcome(
            1,
            "To https://host/app.git\n!\trefs/heads/base:refs/heads/main\t[rejected] (non-fast-forward)\nDone\n",
            "",
            tip()
        ),
        Pushed::Diverged
    );
    let protected = outcome(
        1,
        "To https://host/app.git\n!\trefs/heads/base:refs/heads/main\t[remote rejected] (protected branch hook declined)\nDone\n",
        "remote: error: GH006: Protected branch update failed for refs/heads/main.\n",
        tip(),
    );
    assert!(
        matches!(protected, Pushed::Failed(ref msg) if msg.contains("protected")),
        "{protected:?}"
    );
    let generic = outcome(128, "", "", tip());
    assert!(
        matches!(generic, Pushed::Failed(ref msg) if !msg.contains("Studio") && !msg.is_empty()),
        "{generic:?}"
    );
}

/// Each host kind names the user it expects beside an access token.
#[test]
fn each_host_kind_has_its_token_user() {
    use base64::Engine;
    for (kind, user) in [
        (Kind::Github, "x-access-token"),
        (Kind::Gitlab, "oauth2"),
        (Kind::Bitbucket, "x-token-auth"),
        (Kind::Gitea, "token"),
    ] {
        let header = kind.authorization("secret");
        let encoded = header.strip_prefix("Basic ").unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, format!("{user}:secret").into_bytes());
        assert_eq!(Kind::parse(kind.name()), Some(kind));
    }
    assert_eq!(Kind::parse("svn"), None);
}

#[cfg(unix)]
mod db_tests {
    use super::*;
    use crate::source::{Provider, revisions};
    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path, Request, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{any, get, patch},
    };
    use serde_json::{Value, json};
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path as FsPath, PathBuf},
        process::Command as StdCommand,
        sync::{Arc, Mutex},
        time::Instant,
    };

    #[derive(Default)]
    struct MockHost {
        next_pr: u64,
        pulls: Vec<Value>,
        slow_delay: Option<(String, Duration)>,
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
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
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
        let delay = {
            let guard = srv.host.lock().unwrap();
            guard.slow_delay.as_ref().and_then(|(needle, dur)| {
                (path.contains(needle) && path.ends_with("git-receive-pack")).then_some(*dur)
            })
        };
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let content_type = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024)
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git-http-backend");
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(&body).await;
        }
        let output = child
            .wait_with_output()
            .await
            .expect("wait git-http-backend");
        let raw = output.stdout;
        let (header_bytes, body_bytes) =
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                (&raw[..pos], &raw[pos + 4..])
            } else if let Some(pos) = raw.windows(2).position(|w| w == b"\n\n") {
                (&raw[..pos], &raw[pos + 2..])
            } else {
                (&raw[..0], raw.as_slice())
            };
        let mut status = StatusCode::OK;
        let mut resp_headers = axum::http::HeaderMap::new();
        for line in String::from_utf8_lossy(header_bytes).lines() {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim();
                let v = v.trim();
                if k.eq_ignore_ascii_case("status") {
                    if let Some(code) = v.split_whitespace().next().and_then(|s| s.parse().ok()) {
                        status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
                    }
                } else if let (Ok(name), Ok(val)) = (
                    axum::http::header::HeaderName::from_bytes(k.as_bytes()),
                    axum::http::header::HeaderValue::from_str(v),
                ) {
                    resp_headers.insert(name, val);
                }
            }
        }
        (status, resp_headers, Bytes::copy_from_slice(body_bytes))
    }

    async fn list_pulls(State(srv): State<LoopbackServer>) -> impl IntoResponse {
        let state = srv.host.lock().unwrap();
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
        state.next_pr += 1;
        let number = state.next_pr;
        let pr = json!({
            "number": number,
            "html_url": format!("{}/remote/fast/pulls/{number}", srv.origin),
            "title": body["title"],
            "body": body["body"],
            "state": "open",
            "head": {"ref": body["head"]},
            "base": {"ref": body["base"]},
        });
        state.pulls.push(pr.clone());
        (StatusCode::CREATED, Json(pr)).into_response()
    }

    async fn patch_pull(
        State(srv): State<LoopbackServer>,
        Path(number): Path<String>,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let mut state = srv.host.lock().unwrap();
        let Some(pr) = state
            .pulls
            .iter_mut()
            .find(|p| p["number"].to_string() == number)
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if let Some(title) = body.get("title") {
            pr["title"] = title.clone();
        }
        if let Some(b) = body.get("body") {
            pr["body"] = b.clone();
        }
        if let Some(st) = body.get("state") {
            pr["state"] = st.clone();
        }
        (StatusCode::OK, Json(pr.clone())).into_response()
    }

    async fn wait_for_ref(
        bare_repo: &FsPath,
        git_ref: &str,
        expected: &str,
        timeout: Duration,
    ) -> Duration {
        let start = Instant::now();
        loop {
            let out = StdCommand::new("git")
                .current_dir(bare_repo)
                .args(["rev-parse", "--verify", git_ref])
                .output()
                .expect("git rev-parse");
            if out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == expected {
                return start.elapsed();
            }
            assert!(
                start.elapsed() < timeout,
                "timed out waiting for {git_ref} == {expected} in {}",
                bare_repo.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn insert_repo(
        pool: &sqlx::PgPool,
        org: Uuid,
        project: Uuid,
        owner: Uuid,
        name: &str,
        our_url: &str,
        remote_url: &str,
    ) -> anyhow::Result<Uuid> {
        let repo_id = Uuid::new_v4();
        let secret_ref = format!("system-project-{project}-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config)
             VALUES($1,'test','our-git','token',$2,'organization',$3,$2,$2,$2,'active',$4)",
        )
        .bind(repo_id)
        .bind(name)
        .bind(org)
        .bind(json!({"remote": our_url}))
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected)
             VALUES($1,$2,$3,'main',true)",
        )
        .bind(repo_id)
        .bind(project)
        .bind(name)
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by)
             VALUES($1,$2,'gitea',$3,$4,$5)",
        )
        .bind(repo_id)
        .bind(project)
        .bind(remote_url)
        .bind(secret_ref)
        .bind(owner)
        .execute(pool)
        .await?;
        Ok(repo_id)
    }

    /// Live Postgres 17 + loopback Git HTTP + PR API validation & benchmarks for all Wave 2
    /// improvements:
    /// 1. Event-driven wakeup latency (ms vs. 15s poll).
    /// 2. Bounded concurrency / no head-of-line blocking behind a stalled remote.
    /// 3. Persistent per-repo bare cache speedup, zero token leakage, corrupt cache recovery,
    ///    and cache directory cleanup on target removal.
    /// 4. Out-of-band Our Git push sync + preserved `diverged` detection.
    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn wave2_live_wakeup_concurrency_cache_and_oob_sync() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests::{member, state_for};
        studio_db::test_util::isolated("wave2_export_live", |pool| async move {
            let tmp = tempfile::tempdir()?;
            let git_root = tmp.path().join("git");
            let cache_dir = tmp.path().join("export-cache");
            std::fs::create_dir_all(&cache_dir)?;

            // Fake gcloud secret store binary for local testing.
            let gcloud = tmp.path().join("fake-gcloud.sh");
            std::fs::write(&gcloud, "#!/bin/sh\nprintf 'test-export-secret-token'\n")?;
            std::fs::set_permissions(&gcloud, std::fs::Permissions::from_mode(0o755))?;
            unsafe {
                std::env::set_var("STUDIO_DEV_SOURCE_EXPORT", "loopback");
                std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "our-git-test-token");
                std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &gcloud);
                std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-test");
                std::env::set_var("STUDIO_SOURCE_EXPORT_CACHE_DIR", &cache_dir);
                std::env::remove_var("STUDIO_PROJECT_SECRETS_SECRET");
            }

            // Initialize three bare repo pairs: fast, slow, and cache_bench.
            let init_pair = |name: &str| -> anyhow::Result<(PathBuf, PathBuf, PathBuf, String)> {
                let ours_bare = git_root.join(format!("ours/{name}.git"));
                let remote_bare = git_root.join(format!("remote/{name}.git"));
                let work = tmp.path().join(format!("work-{name}"));
                std::fs::create_dir_all(&ours_bare)?;
                std::fs::create_dir_all(&remote_bare)?;
                std::fs::create_dir_all(&work)?;
                run_git(&ours_bare, &["init", "--bare", "-b", "main"]);
                run_git(&remote_bare, &["init", "--bare", "-b", "main"]);
                run_git(&ours_bare, &["config", "http.receivepack", "true"]);
                run_git(&remote_bare, &["config", "http.receivepack", "true"]);
                run_git(&work, &["init", "-b", "main"]);
                std::fs::write(work.join("README.md"), format!("{name} init\n"))?;
                run_git(&work, &["add", "."]);
                run_git(&work, &["commit", "-m", "init"]);
                let init_sha = run_git(&work, &["rev-parse", "HEAD"]);
                run_git(&work, &["remote", "add", "ours", ours_bare.to_str().unwrap()]);
                run_git(&work, &["push", "ours", "main"]);
                Ok((ours_bare, remote_bare, work, init_sha))
            };

            let (_ours_fast, remote_fast, work_fast, fast_init_sha) = init_pair("fast")?;
            let (_ours_slow, remote_slow, work_slow, _slow_init_sha) = init_pair("slow")?;
            let (_ours_bench, remote_bench, work_bench, _bench_init_sha) = init_pair("bench")?;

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
                .route("/api/v1/repos/remote/fast/pulls", get(list_pulls).post(open_pull))
                .route("/api/v1/repos/remote/fast/pulls/{number}", patch(patch_pull))
                .fallback(any(git_http))
                .with_state(srv);
            let server_handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });

            let state = state_for(pool.clone()).await?;
            let admin = member(&state, "Admin").await?;
            let (org, project, owner) = (admin.org_id, admin.project_id, admin.actor_id);

            // Create repos in DB (fast only first for wakeup benchmark).
            let repo_fast = insert_repo(
                &pool,
                org,
                project,
                owner,
                "team/fast",
                &format!("{origin}/ours/fast.git"),
                &format!("{origin}/remote/fast.git"),
            )
            .await?;

            // Start the real Wave 2 export worker loop with 15s fallback tick and 300ms OOB cadence.
            let worker_state = state.clone();
            let worker_handle = tokio::spawn(async move {
                run_with(
                    &worker_state,
                    EXPORT_WAKE.clone(),
                    Duration::from_secs(15),
                    Duration::from_millis(300),
                    6,
                )
                .await;
            });

            // Wait for initial pending sync of repo_fast.
            wait_for_ref(&remote_fast, "refs/heads/main", &fast_init_sha, Duration::from_secs(5)).await;

            // ── 1. Wakeup latency benchmark ──────────────────────────────────────────────
            // Push a new commit to Our Git main and record a merged revision via `revisions::record`,
            // which fires `export::wake()`.
            std::fs::write(work_fast.join("wake.txt"), "wakeup test\n")?;
            run_git(&work_fast, &["add", "."]);
            run_git(&work_fast, &["commit", "-m", "feat: wakeup"]);
            let wake_sha = run_git(&work_fast, &["rev-parse", "HEAD"]);
            let wake_tree = run_git(&work_fast, &["rev-parse", "HEAD^{tree}"]);
            run_git(&work_fast, &["push", "ours", "main"]);

            let wake_start = Instant::now();
            revisions::record(
                &pool,
                project,
                &revisions::Observation {
                    provider: Provider::OurGit,
                    repository_id: repo_fast.to_string(),
                    branch_ref: "refs/heads/main".into(),
                    commit_sha: wake_sha.clone(),
                    tree_sha: wake_tree,
                    approval_reference: "our_git:wave2-wake-test".into(),
                    merged_at: chrono::Utc::now(),
                },
            )
            .await?;
            let wakeup_elapsed =
                wait_for_ref(&remote_fast, "refs/heads/main", &wake_sha, Duration::from_secs(5)).await;
            let total_wake_ms = wake_start.elapsed().as_millis();
            println!(
                "[METRIC] wakeup_latency_ms={total_wake_ms} (mirror_after_record_ms={}, before: up to 15000ms poll / avg 7500ms)",
                wakeup_elapsed.as_millis()
            );
            assert!(
                total_wake_ms < 4000,
                "expected event-driven wakeup well under 15s poll, got {total_wake_ms}ms"
            );

            // ── 2. Bounded concurrency / no head-of-line blocking ───────────────────────
            // Configure `remote/slow.git` to stall for 2.5s on git-receive-pack.
            host_state.lock().unwrap().slow_delay =
                Some(("remote/slow.git".into(), Duration::from_millis(2500)));
            let _repo_slow = insert_repo(
                &pool,
                org,
                project,
                owner,
                "team/slow",
                &format!("{origin}/ours/slow.git"),
                &format!("{origin}/remote/slow.git"),
            )
            .await?;
            // Also push a new commit on slow, a new commit on fast, AND raise a PR on fast at once.
            std::fs::write(work_slow.join("slow.txt"), "slow\n")?;
            run_git(&work_slow, &["add", "."]);
            run_git(&work_slow, &["commit", "-m", "slow commit"]);
            let slow_sha = run_git(&work_slow, &["rev-parse", "HEAD"]);
            run_git(&work_slow, &["push", "ours", "main"]);

            std::fs::write(work_fast.join("fast2.txt"), "fast2\n")?;
            run_git(&work_fast, &["add", "."]);
            run_git(&work_fast, &["commit", "-m", "fast commit"]);
            let fast2_sha = run_git(&work_fast, &["rev-parse", "HEAD"]);
            let fast2_tree = run_git(&work_fast, &["rev-parse", "HEAD^{tree}"]);
            run_git(&work_fast, &["push", "ours", "main"]);

            run_git(&work_fast, &["checkout", "-b", "alice/concurrent-pr"]);
            std::fs::write(work_fast.join("pr.txt"), "pr content\n")?;
            run_git(&work_fast, &["add", "."]);
            run_git(&work_fast, &["commit", "-m", "feat: concurrent pr"]);
            let pr_head = run_git(&work_fast, &["rev-parse", "HEAD"]);
            let pr_tree = run_git(&work_fast, &["rev-parse", "HEAD^{tree}"]);
            run_git(&work_fast, &["push", "ours", "alice/concurrent-pr"]);
            run_git(&work_fast, &["checkout", "main"]);

            let thread_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)",
            )
            .bind(thread_id)
            .bind(org)
            .bind(project)
            .bind(owner)
            .bind(json!({"title": "Wave 2 concurrency thread"}))
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description)
                 VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,'alice/concurrent-pr','Concurrent PR test')",
            )
            .bind(Uuid::new_v4())
            .bind(project)
            .bind(thread_id)
            .bind(repo_fast)
            .bind(&fast2_sha)
            .bind(&pr_head)
            .bind(&pr_tree)
            .bind(owner)
            .execute(&pool)
            .await?;

            let conc_start = Instant::now();
            // Trigger both slow (pending target) and fast (new merged revision + pending PR).
            revisions::record(
                &pool,
                project,
                &revisions::Observation {
                    provider: Provider::OurGit,
                    repository_id: repo_fast.to_string(),
                    branch_ref: "refs/heads/main".into(),
                    commit_sha: fast2_sha.clone(),
                    tree_sha: fast2_tree,
                    approval_reference: "our_git:wave2-conc-fast".into(),
                    merged_at: chrono::Utc::now(),
                },
            )
            .await?;
            wake();

            // Wait for fast base AND fast PR while slow is still stalled.
            wait_for_ref(&remote_fast, "refs/heads/main", &fast2_sha, Duration::from_secs(5)).await;
            let fast_base_ms = conc_start.elapsed().as_millis();
            let pr_wait_start = Instant::now();
            loop {
                if !host_state.lock().unwrap().pulls.is_empty() {
                    break;
                }
                assert!(pr_wait_start.elapsed() < Duration::from_secs(5), "PR timed out");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let fast_pr_ms = conc_start.elapsed().as_millis();

            // Now wait for slow to finish.
            wait_for_ref(&remote_slow, "refs/heads/main", &slow_sha, Duration::from_secs(8)).await;
            let slow_ms = conc_start.elapsed().as_millis();
            println!(
                "[METRIC] concurrency_no_hol_blocking fast_base_ms={fast_base_ms} fast_pr_ms={fast_pr_ms} slow_ms={slow_ms}"
            );
            assert!(
                fast_base_ms < 2000 && fast_pr_ms < 2000,
                "fast repo/PR should not wait behind 2500ms slow repo (fast_base={fast_base_ms}ms, fast_pr={fast_pr_ms}ms, slow={slow_ms}ms)"
            );
            assert!(
                slow_ms >= 2400,
                "slow repo should reflect the injected 2500ms delay (got {slow_ms}ms)"
            );

            // ── 3. Persistent bare cache speedup, security, corrupt recovery & cleanup ───
            // Populate 60 commits with distinct incompressible payloads (~3.8 MB total).
            for i in 0..60u32 {
                let mut payload = Vec::with_capacity(64 * 1024);
                let mut x = i.wrapping_mul(2654435761) ^ 0x9e3779b9;
                for _ in 0..(16 * 1024) {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    payload.extend_from_slice(&x.to_le_bytes());
                }
                std::fs::write(work_bench.join(format!("blob_{i:03}.bin")), &payload)?;
                run_git(&work_bench, &["add", "."]);
                run_git(&work_bench, &["commit", "-m", &format!("commit {i}")]);
            }
            let bench_cold_sha = run_git(&work_bench, &["rev-parse", "HEAD"]);
            run_git(&work_bench, &["push", "ours", "main"]);

            // Stop background worker briefly so we can measure exact cold vs. warm push directly.
            worker_handle.abort();
            let _ = worker_handle.await;

            let repo_bench = insert_repo(
                &pool,
                org,
                project,
                owner,
                "team/bench",
                &format!("{origin}/ours/bench.git"),
                &format!("{origin}/remote/bench.git"),
            )
            .await?;

            // Cold push (empty cache -> git init --bare + full fetch + push).
            let cold_start = Instant::now();
            reconcile(&state).await?;
            let cold_ms = cold_start.elapsed().as_millis();
            assert_eq!(
                run_git(&remote_bench, &["rev-parse", "refs/heads/main"]),
                bench_cold_sha
            );

            // Verify cache exists and contains NO secrets or remote URLs in `config`.
            let repo_cache_path = cache_dir.join(repo_bench.to_string());
            assert!(repo_cache_path.join("HEAD").is_file(), "bare cache should persist");
            let cache_config = std::fs::read_to_string(repo_cache_path.join("config"))?;
            assert!(!cache_config.contains("test-export-secret-token"), "token leaked into cache config");
            assert!(!cache_config.contains("our-git-test-token"), "our-git token leaked into cache config");
            assert!(!cache_config.contains("http://"), "remote URL persisted in cache config");

            // Warm push (1 new small commit -> incremental fetch into warm bare cache + push).
            std::fs::write(work_bench.join("small.txt"), "warm incremental commit\n")?;
            run_git(&work_bench, &["add", "."]);
            run_git(&work_bench, &["commit", "-m", "warm commit"]);
            let bench_warm_sha = run_git(&work_bench, &["rev-parse", "HEAD"]);
            let bench_warm_tree = run_git(&work_bench, &["rev-parse", "HEAD^{tree}"]);
            run_git(&work_bench, &["push", "ours", "main"]);
            revisions::record(
                &pool,
                project,
                &revisions::Observation {
                    provider: Provider::OurGit,
                    repository_id: repo_bench.to_string(),
                    branch_ref: "refs/heads/main".into(),
                    commit_sha: bench_warm_sha.clone(),
                    tree_sha: bench_warm_tree,
                    approval_reference: "our_git:wave2-bench-warm".into(),
                    merged_at: chrono::Utc::now(),
                },
            )
            .await?;

            let warm_start = Instant::now();
            reconcile(&state).await?;
            let warm_ms = warm_start.elapsed().as_millis();
            assert_eq!(
                run_git(&remote_bench, &["rev-parse", "refs/heads/main"]),
                bench_warm_sha
            );
            let speedup = (cold_ms as f64) / (warm_ms.max(1) as f64);
            println!(
                "[METRIC] cache_speedup cold_ms={cold_ms} warm_ms={warm_ms} speedup={speedup:.2}x (60 commits / ~3.8MB)"
            );

            // Corrupt cache recovery: corrupt HEAD and inject broken object state.
            std::fs::write(repo_cache_path.join("HEAD"), "not-a-valid-git-head\n")?;
            std::fs::write(work_bench.join("recover.txt"), "after corruption\n")?;
            run_git(&work_bench, &["add", "."]);
            run_git(&work_bench, &["commit", "-m", "recover commit"]);
            let bench_recover_sha = run_git(&work_bench, &["rev-parse", "HEAD"]);
            let bench_recover_tree = run_git(&work_bench, &["rev-parse", "HEAD^{tree}"]);
            run_git(&work_bench, &["push", "ours", "main"]);
            revisions::record(
                &pool,
                project,
                &revisions::Observation {
                    provider: Provider::OurGit,
                    repository_id: repo_bench.to_string(),
                    branch_ref: "refs/heads/main".into(),
                    commit_sha: bench_recover_sha.clone(),
                    tree_sha: bench_recover_tree,
                    approval_reference: "our_git:wave2-bench-recover".into(),
                    merged_at: chrono::Utc::now(),
                },
            )
            .await?;
            reconcile(&state).await?;
            assert_eq!(
                run_git(&remote_bench, &["rev-parse", "refs/heads/main"]),
                bench_recover_sha,
                "corrupt bare cache should recover automatically by wiping and re-initializing once"
            );

            // Cache cleanup on export target removal.
            let owner_user = CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            };
            remove_in(&state, owner_user, org, project, repo_bench).await?;
            assert!(
                !repo_cache_path.exists(),
                "removing an export target must delete its bare cache directory"
            );

            // ── 4. Out-of-band Our Git push sync + preserved `diverged` detection ────────
            // Restart worker with 200ms OOB interval.
            let worker_state = state.clone();
            let worker_handle2 = tokio::spawn(async move {
                run_with(
                    &worker_state,
                    EXPORT_WAKE.clone(),
                    Duration::from_secs(15),
                    Duration::from_millis(200),
                    6,
                )
                .await;
            });

            // Push directly to Our Git `main` WITHOUT inserting any `source_merged_revisions` row.
            std::fs::write(work_fast.join("oob.txt"), "direct out-of-band push\n")?;
            run_git(&work_fast, &["add", "."]);
            run_git(&work_fast, &["commit", "-m", "chore: direct oob push"]);
            let oob_sha = run_git(&work_fast, &["rev-parse", "HEAD"]);
            run_git(&work_fast, &["push", "ours", "main"]);

            let oob_elapsed =
                wait_for_ref(&remote_fast, "refs/heads/main", &oob_sha, Duration::from_secs(5)).await;
            // Wait briefly for `execute_base` to finish persisting `state='current'` after `git push` completes.
            let db_wait = Instant::now();
            loop {
                let (oob_state, oob_pushed): (String, Option<String>) = sqlx::query_as(
                    "SELECT state, pushed_sha FROM source_export_targets WHERE repository_id=$1",
                )
                .bind(repo_fast)
                .fetch_one(&pool)
                .await?;
                if oob_state == "current" && oob_pushed.as_deref() == Some(oob_sha.as_str()) {
                    break;
                }
                assert!(
                    db_wait.elapsed() < Duration::from_secs(5),
                    "timed out waiting for OOB target DB state='current' pushed_sha={oob_sha}, got state='{oob_state}' pushed_sha={oob_pushed:?}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            println!(
                "[METRIC] oob_sync_latency_ms={} (200ms test OOB cadence)",
                oob_elapsed.as_millis()
            );

            // Diverge the remote base branch directly, then push another OOB commit to Our Git.
            let work_remote_div = tmp.path().join("work-remote-div");
            run_git(
                tmp.path(),
                &[
                    "clone",
                    remote_fast.to_str().unwrap(),
                    work_remote_div.to_str().unwrap(),
                ],
            );
            std::fs::write(work_remote_div.join("remote_only.txt"), "diverged\n")?;
            run_git(&work_remote_div, &["add", "."]);
            run_git(&work_remote_div, &["commit", "-m", "remote divergent commit"]);
            let remote_div_sha = run_git(&work_remote_div, &["rev-parse", "HEAD"]);
            run_git(&work_remote_div, &["push", "origin", "main"]);

            std::fs::write(work_fast.join("oob2.txt"), "second oob push\n")?;
            run_git(&work_fast, &["add", "."]);
            run_git(&work_fast, &["commit", "-m", "chore: oob against diverged remote"]);
            let oob2_sha = run_git(&work_fast, &["rev-parse", "HEAD"]);
            run_git(&work_fast, &["push", "ours", "main"]);

            let div_wait = Instant::now();
            loop {
                let (st, err): (String, Option<String>) = sqlx::query_as(
                    "SELECT state, last_error FROM source_export_targets WHERE repository_id=$1",
                )
                .bind(repo_fast)
                .fetch_one(&pool)
                .await?;
                if st == "diverged" {
                    assert!(err.as_deref().is_some_and(|m| !m.is_empty()));
                    break;
                }
                assert!(
                    div_wait.elapsed() < Duration::from_secs(5),
                    "expected out-of-band push against diverged remote to transition to 'diverged', got '{st}'"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            // Remote base branch must NOT have been force-pushed.
            assert_eq!(
                run_git(&remote_fast, &["rev-parse", "refs/heads/main"]),
                remote_div_sha,
                "base branch push must remain fast-forward-only"
            );

            worker_handle2.abort();
            let _ = worker_handle2.await;

            // ── 5. Wave 3: Admin-only force-sync diverged recovery ────────────────────────
            // 5a) Non-admin user must receive Forbidden (403).
            let non_admin = CurrentUser {
                user_id: Uuid::new_v4(),
                session_id: Uuid::new_v4(),
            };
            let forbidden = force_sync_in(&state, non_admin, org, project, repo_fast).await;
            assert!(
                matches!(forbidden, Err(AppError::Forbidden)),
                "non-admin force-sync must be Forbidden, got {forbidden:?}"
            );

            // 5b) Branch protection blocking force-push returns a sanitized actionable error,
            //     keeps state='diverged', and releases the claim lease.
            run_git(&remote_fast, &["config", "receive.denyNonFastForwards", "true"]);
            let admin_user = CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            };
            let blocked = force_sync_in(&state, admin_user.clone(), org, project, repo_fast).await;
            let blocked_msg = match blocked {
                Err(AppError::Invalid(msg)) => msg,
                other => panic!("expected AppError::Invalid for protected branch, got {other:?}"),
            };
            assert!(
                blocked_msg.to_ascii_lowercase().contains("protected"),
                "expected protected-branch guidance, got: {blocked_msg}"
            );
            assert!(!blocked_msg.contains("Studio") && !blocked_msg.contains("Supabuild"));
            assert!(!blocked_msg.contains("remote-test-token"));
            let (st_after_block, claim_after_block): (String, Option<chrono::DateTime<chrono::Utc>>) =
                sqlx::query_as(
                    "SELECT state, claimed_until FROM source_export_targets WHERE repository_id=$1",
                )
                .bind(repo_fast)
                .fetch_one(&pool)
                .await?;
            assert_eq!(st_after_block, "diverged");
            assert!(claim_after_block.is_none(), "failed force-sync must release claim");

            // 5c) Removing branch protection lets admin force-sync recover to `current` with matching SHA,
            //     and writes a `source.export.force_sync` audit event.
            run_git(&remote_fast, &["config", "receive.denyNonFastForwards", "false"]);
            let recovered = force_sync_in(&state, admin_user.clone(), org, project, repo_fast).await?;
            assert_eq!(recovered["state"], "current");
            assert_eq!(recovered["pushedSha"], oob2_sha);
            assert_eq!(
                run_git(&remote_fast, &["rev-parse", "refs/heads/main"]),
                oob2_sha,
                "remote base branch must match Our Git tip after admin force-sync"
            );
            let audit_data: Value = sqlx::query_scalar(
                "SELECT data FROM audit_events WHERE org_id=$1 AND action='source.export.force_sync' ORDER BY id DESC LIMIT 1",
            )
            .bind(org)
            .fetch_one(&pool)
            .await?;
            assert_eq!(audit_data["repositoryId"], repo_fast.to_string());
            assert_eq!(audit_data["pushedSha"], oob2_sha);
            assert_eq!(audit_data["replacedRemoteSha"], remote_div_sha);

            // 5d) Calling force-sync on a healthy `current` target is rejected with Conflict (409).
            let already_current = force_sync_in(&state, admin_user, org, project, repo_fast).await;
            assert!(
                matches!(already_current, Err(AppError::Conflict(_))),
                "force-sync on non-diverged target must return Conflict, got {already_current:?}"
            );

            server_handle.abort();
            Ok(())
        })
        .await
    }
}
