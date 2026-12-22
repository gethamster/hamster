//! Real PostgreSQL + loopback `git-http-backend` + mock PR API integration tests for
//! Our Git export two-way reconciliation and non-destructive recovery (Spec §8.2).
#![cfg(unix)]

use super::*;
use crate::{
    auth::CurrentUser,
    source::{
        Provider, agent,
        export::{self, Kind, SyncMode},
        export_errors, export_pulls, revisions,
    },
    system_mcp::events::tests::{member, state_for},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{any, get, post},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path as FsPath, PathBuf},
    process::Command as StdCommand,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Default)]
struct MockHost {
    next_pr: u64,
    pulls: Vec<Value>,
    comments: Vec<(String, String)>,
    force_get_status: Option<StatusCode>,
    receive_packs: HashMap<String, usize>,
    upload_packs: HashMap<String, usize>,
    info_refs: HashMap<String, usize>,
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

fn commit_file(work: &FsPath, file: &str, content: &str, msg: &str) -> String {
    std::fs::write(work.join(file), content).unwrap();
    run_git(work, &["add", file]);
    run_git(work, &["commit", "-m", msg]);
    run_git(work, &["rev-parse", "HEAD"])
}

async fn git_http(State(srv): State<LoopbackServer>, req: Request) -> impl IntoResponse {
    let method = req.method().as_str().to_owned();
    let path = req.uri().path().to_owned();
    let query = req.uri().query().unwrap_or_default().to_owned();
    {
        let mut guard = srv.host.lock().unwrap();
        let repo_key = path
            .split("/git-receive-pack")
            .next()
            .unwrap_or(&path)
            .split("/git-upload-pack")
            .next()
            .unwrap_or(&path)
            .split("/info/refs")
            .next()
            .unwrap_or(&path)
            .to_owned();
        if path.ends_with("/git-receive-pack") {
            *guard.receive_packs.entry(repo_key).or_default() += 1;
        } else if path.ends_with("/git-upload-pack") {
            *guard.upload_packs.entry(repo_key).or_default() += 1;
        } else if path.ends_with("/info/refs") {
            *guard.info_refs.entry(repo_key).or_default() += 1;
        }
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
    let backend =
        PathBuf::from(String::from_utf8_lossy(&exec_path.stdout).trim()).join("git-http-backend");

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

async fn get_pull(
    State(srv): State<LoopbackServer>,
    Path(number): Path<String>,
) -> impl IntoResponse {
    let state = srv.host.lock().unwrap();
    if let Some(forced) = state.force_get_status {
        return (forced, Json(json!({"message": "forced error"}))).into_response();
    }
    let Some(pr) = state.pulls.iter().find(|p| p["number"] == number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (StatusCode::OK, Json(pr.clone())).into_response()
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
        "html_url": format!("{}/remote/app/pulls/{number}", srv.origin),
        "title": body["title"],
        "body": body["body"],
        "state": "open",
        "merged": false,
        "head": {"ref": body["head"], "sha": "", "repo": {"id": 1}},
        "base": {"ref": body["base"], "repo": {"id": 1}},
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
    let Some(pr) = state.pulls.iter_mut().find(|p| p["number"] == number) else {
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

async fn post_comment(
    State(srv): State<LoopbackServer>,
    Path(number): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let mut state = srv.host.lock().unwrap();
    state
        .comments
        .push((number, body["body"].as_str().unwrap_or_default().to_owned()));
    (StatusCode::CREATED, Json(json!({"id": 1}))).into_response()
}

struct TestEnv {
    _tmp: tempfile::TempDir,
    git_root: PathBuf,
    origin: String,
    host: Arc<Mutex<MockHost>>,
    _server: tokio::task::JoinHandle<()>,
}

async fn start_env() -> anyhow::Result<TestEnv> {
    let tmp = tempfile::tempdir()?;
    let git_root = tmp.path().join("git");
    let cache_dir = tmp.path().join("export-cache");
    std::fs::create_dir_all(&git_root)?;
    std::fs::create_dir_all(&cache_dir)?;

    // Fake gcloud secret store binary for local testing.
    let gcloud = tmp.path().join("fake-gcloud.sh");
    std::fs::write(&gcloud, "#!/bin/sh\nprintf 'test-token'\n")?;
    std::fs::set_permissions(&gcloud, std::fs::Permissions::from_mode(0o755))?;
    unsafe {
        std::env::set_var("STUDIO_DEV_SOURCE_EXPORT", "loopback");
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "our-git-merge-token");
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &gcloud);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-test");
        std::env::set_var("STUDIO_SOURCE_EXPORT_CACHE_DIR", &cache_dir);
        std::env::remove_var("STUDIO_PROJECT_SECRETS_SECRET");
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let origin = format!("http://{addr}");
    let host = Arc::new(Mutex::new(MockHost::default()));
    let srv = LoopbackServer {
        git_root: git_root.clone(),
        origin: origin.clone(),
        host: host.clone(),
    };
    let app = Router::new()
        .route(
            "/api/v1/repos/remote/app/pulls",
            get(list_pulls).post(open_pull),
        )
        .route(
            "/api/v1/repos/remote/app/pulls/{number}",
            get(get_pull).patch(patch_pull),
        )
        .route(
            "/api/v1/repos/remote/app/issues/{number}/comments",
            post(post_comment),
        )
        .fallback(any(git_http))
        .with_state(srv);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(TestEnv {
        _tmp: tmp,
        git_root,
        origin,
        host,
        _server: server,
    })
}

fn init_bare_repo(root: &FsPath, rel: &str) -> PathBuf {
    let dir = root.join(rel);
    std::fs::create_dir_all(&dir).unwrap();
    run_git(&dir, &["init", "--bare", "-b", "main"]);
    run_git(&dir, &["config", "http.receivepack", "true"]);
    dir
}

async fn insert_repo(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    owner: Uuid,
    name: &str,
    our_url: &str,
    remote_url: &str,
    sync_mode: SyncMode,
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
        "INSERT INTO source_export_targets(repository_id,project_id,kind,remote,secret_reference,created_by,sync_mode,sync_mode_set_by)
         VALUES($1,$2,'gitea',$3,$4,$5,$6,$5)",
    )
    .bind(repo_id)
    .bind(project)
    .bind(remote_url)
    .bind(secret_ref)
    .bind(owner)
    .bind(sync_mode.name())
    .execute(pool)
    .await?;
    Ok(repo_id)
}

async fn insert_submission(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    repo_id: Uuid,
    thread_id: Uuid,
    owner: Uuid,
    source_branch: Option<&str>,
    head_sha: &str,
) -> anyhow::Result<Uuid> {
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
         VALUES($1,$2,$3,$3,'thread',$4) ON CONFLICT DO NOTHING",
    )
    .bind(thread_id)
    .bind(org)
    .bind(project)
    .bind(owner)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Test thread','Brief') ON CONFLICT DO NOTHING",
    )
    .bind(thread_id)
    .execute(pool)
    .await?;
    let sub_id = Uuid::new_v4();
    let dummy_oid = "0".repeat(40);
    sqlx::query(
        "INSERT INTO source_submissions(id,project_id,repository_id,thread_id,source_branch,base_sha,head_sha,tree_sha,state,requested_by)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,'pending',$9)",
    )
    .bind(sub_id)
    .bind(project)
    .bind(repo_id)
    .bind(thread_id)
    .bind(source_branch)
    .bind(&dummy_oid)
    .bind(head_sha)
    .bind(&dummy_oid)
    .bind(owner)
    .execute(pool)
    .await?;
    Ok(sub_id)
}

fn current_user(user_id: Uuid) -> CurrentUser {
    CurrentUser {
        user_id,
        session_id: Uuid::nil(),
    }
}

async fn setup_member(pool: &sqlx::PgPool) -> anyhow::Result<(AppState, Uuid, Uuid, Uuid)> {
    let state = state_for(pool.clone()).await?;
    let grant = member(&state, "admin").await?;
    Ok((state, grant.org_id, grant.project_id, grant.actor_id))
}

/// Test 1 (Spec §8.2): Case 1 FF pull-back, mirrored PR closure, and zero-loop guarantee.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn two_way_fast_forward_pull_back_closes_the_mirrored_change_and_does_not_loop()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("two_way_ff", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        let base_o = commit_file(&work, "README.md", "base\n", "initial");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        // Feature branch H on Our Git.
        let thread_id = Uuid::new_v4();
        run_git(&work, &["checkout", "-b", "feat"]);
        let head_h = commit_file(&work, "feat.txt", "hello\n", "add feat");
        run_git(
            &work,
            &[
                "push",
                our_bare.to_str().unwrap(),
                &format!("HEAD:refs/heads/threads/{thread_id}"),
            ],
        );

        let our_url = format!("{}/ours/app.git", env.origin);
        let remote_url = format!("{}/remote/app.git", env.origin);
        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &our_url,
            &remote_url,
            SyncMode::TwoWay,
        )
        .await?;

        // Initial export pushes O to remote.
        export::reconcile(&state).await?;
        assert_eq!(run_git(&remote_bare, &["rev-parse", "refs/heads/main"]), base_o);

        // Open submission + mirror PR #1.
        let sub_id =
            insert_submission(&pool, org, project, repo_id, thread_id, owner, None, &head_h)
                .await?;
        export_pulls::reconcile(&state).await?;
        assert_eq!(env.host.lock().unwrap().pulls.len(), 1);

        // Merge H into remote main -> G (two-parent merge commit), mark PR #1 merged.
        let remote_work = env._tmp.path().join("remote-work");
        run_git(
            env._tmp.path(),
            &["clone", remote_bare.to_str().unwrap(), remote_work.to_str().unwrap()],
        );
        run_git(&remote_work, &["checkout", "main"]);
        run_git(
            &remote_work,
            &[
                "merge",
                "--no-ff",
                &format!("origin/threads/{thread_id}"),
                "-m",
                "Merge PR #1",
            ],
        );
        let remote_g = run_git(&remote_work, &["rev-parse", "HEAD"]);
        run_git(&remote_work, &["push", "origin", "main:refs/heads/main"]);
        {
            let mut h = env.host.lock().unwrap();
            h.pulls[0]["merged"] = json!(true);
            h.pulls[0]["state"] = json!("closed");
            h.pulls[0]["head"]["sha"] = json!(head_h);
            h.pulls[0]["merge_commit_sha"] = json!(remote_g);
        }

        // Poll detects remote moved -> marks pending -> reconcile pulls G back into Our Git!
        let wake = Notify::new();
        let marked = export::check_out_of_band_pushes(&state, &wake).await?;
        assert_eq!(marked, 1);
        export::reconcile(&state).await?;

        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), remote_g);
        let row = sqlx::query(
            "SELECT state, pushed_sha, revision_sha, import_sha FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("state"), "current");
        assert_eq!(row.get::<Option<String>, _>("pushed_sha").as_deref(), Some(remote_g.as_str()));
        assert_eq!(row.get::<Option<String>, _>("revision_sha").as_deref(), Some(remote_g.as_str()));
        assert!(row.get::<Option<String>, _>("import_sha").is_none());

        let rev_ref: String = sqlx::query_scalar(
            "SELECT approval_reference FROM source_merged_revisions WHERE repository_id=$1 AND commit_sha=$2",
        )
        .bind(repo_id.to_string())
        .bind(&remote_g)
        .fetch_one(&pool)
        .await?;
        assert!(rev_ref.starts_with("our_git:export-import:"), "{rev_ref}");

        let audit_auto: bool = sqlx::query_scalar(
            "SELECT (data->>'automatic')::bool FROM audit_events WHERE action='source.export.import' ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await?;
        assert!(audit_auto);

        // Layer B closed the submission immediately; reconcile PR row cleans up branch with no empty merge comment!
        let sub_state: String =
            sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
                .bind(sub_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(sub_state, "merged");
        export_pulls::reconcile(&state).await?;
        let pr_open: bool = sqlx::query_scalar(
            "SELECT open FROM source_export_pulls WHERE repository_id=$1 AND thread_id=$2",
        )
        .bind(repo_id)
        .bind(thread_id)
        .fetch_one(&pool)
        .await?;
        assert!(!pr_open);
        assert!(
            env.host.lock().unwrap().comments.is_empty(),
            "must not post comment with empty merge_sha"
        );

        // Loop freedom: 10 more rounds produce 0 receive-pack POSTs and claim_base returns None.
        let before_receives = env.host.lock().unwrap().receive_packs.clone();
        for _ in 0..10 {
            assert_eq!(export::check_out_of_band_pushes(&state, &wake).await?, 0);
            assert!(export::claim_base(&state).await?.is_none());
        }
        assert_eq!(env.host.lock().unwrap().receive_packs, before_receives);
        Ok(())
    })
    .await
}

/// Test 2 (Spec §8.2): Layer B squash merge closes only its own change, plus negative variants.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_squash_merge_closes_only_its_own_change() -> anyhow::Result<()> {
    studio_db::test_util::isolated("layer_b_squash", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        let base = commit_file(&work, "README.md", "base\n", "initial");
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        // Two feature branches H1 and H2.
        let t1 = Uuid::new_v4();
        let t2 = Uuid::new_v4();
        run_git(&work, &["checkout", "-b", "f1", &base]);
        let h1 = commit_file(&work, "f1.txt", "one\n", "f1");
        run_git(
            &work,
            &[
                "push",
                our_bare.to_str().unwrap(),
                &format!("HEAD:refs/heads/threads/{t1}"),
            ],
        );
        run_git(&work, &["checkout", "-b", "f2", &base]);
        let h2 = commit_file(&work, "f2.txt", "two\n", "f2");
        run_git(
            &work,
            &[
                "push",
                our_bare.to_str().unwrap(),
                &format!("HEAD:refs/heads/threads/{t2}"),
            ],
        );

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::TwoWay,
        )
        .await?;
        export::reconcile(&state).await?;

        let sub1 = insert_submission(&pool, org, project, repo_id, t1, owner, None, &h1).await?;
        let sub2 = insert_submission(&pool, org, project, repo_id, t2, owner, None, &h2).await?;
        export_pulls::reconcile(&state).await?;
        export_pulls::reconcile(&state).await?;
        assert_eq!(env.host.lock().unwrap().pulls.len(), 2);

        // Squash H1 onto remote main -> single-parent commit G (H1 not reachable!).
        let rw = env._tmp.path().join("rw");
        run_git(
            env._tmp.path(),
            &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()],
        );
        run_git(&rw, &["checkout", "main"]);
        let g = commit_file(&rw, "f1.txt", "one\n", "squash #1");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        let t1_ref = format!("threads/{t1}");
        let idx1 = env
            .host
            .lock()
            .unwrap()
            .pulls
            .iter()
            .position(|p| p["head"]["ref"].as_str() == Some(t1_ref.as_str()))
            .expect("PR for t1");

        // Negative 1: wrong head.sha -> stays open!
        {
            let mut h = env.host.lock().unwrap();
            h.pulls[idx1]["merged"] = json!(true);
            h.pulls[idx1]["head"]["sha"] = json!("0".repeat(40));
            h.pulls[idx1]["merge_commit_sha"] = json!(g);
        }
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM source_submissions WHERE id=$1")
                .bind(sub1)
                .fetch_one(&pool)
                .await?,
            "pending"
        );

        // Negative 2: merge_commit_sha not ancestor of G -> stays open!
        {
            let mut h = env.host.lock().unwrap();
            h.pulls[idx1]["head"]["sha"] = json!(h1);
            h.pulls[idx1]["merge_commit_sha"] = json!("f".repeat(40));
        }
        let g2 = commit_file(&rw, "other.txt", "other\n", "other");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM source_submissions WHERE id=$1")
                .bind(sub1)
                .fetch_one(&pool)
                .await?,
            "pending"
        );

        // Negative 3: API returns 500 -> import still succeeds, sub1 stays open!
        {
            let mut h = env.host.lock().unwrap();
            h.pulls[idx1]["merge_commit_sha"] = json!(g);
            h.force_get_status = Some(StatusCode::INTERNAL_SERVER_ERROR);
        }
        let g3 = commit_file(&rw, "other2.txt", "other2\n", "other2");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;
        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), g3);
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM source_submissions WHERE id=$1")
                .bind(sub1)
                .fetch_one(&pool)
                .await?,
            "pending"
        );

        // Positive: API recovers -> Layer B retry via export_pulls closes ONLY sub1!
        env.host.lock().unwrap().force_get_status = None;
        let g4 = commit_file(&rw, "other3.txt", "other3\n", "other3");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;
        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), g4);

        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM source_submissions WHERE id=$1")
                .bind(sub1)
                .fetch_one(&pool)
                .await?,
            "merged"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM source_submissions WHERE id=$1")
                .bind(sub2)
                .fetch_one(&pool)
                .await?,
            "pending"
        );
        let _ = g2;
        Ok(())
    })
    .await
}

/// Test 3 (Spec §8.2): Case 2 clean merge M = merge(O, G) + fast-forward push with denyNonFastForwards=true.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn two_way_merges_both_sides_and_fast_forwards_the_remote() -> anyhow::Result<()> {
    studio_db::test_util::isolated("two_way_case2_clean", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        run_git(&our_bare, &["config", "receive.denyNonFastForwards", "true"]);
        run_git(&remote_bare, &["config", "receive.denyNonFastForwards", "true"]);
        run_git(&remote_bare, &["config", "core.logAllRefUpdates", "always"]);

        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        let base = commit_file(&work, "base.txt", "base\n", "base");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::TwoWay,
        )
        .await?;
        export::reconcile(&state).await?;
        assert_eq!(run_git(&remote_bare, &["rev-parse", "refs/heads/main"]), base);

        // Both sides advance independently.
        let tip_o = commit_file(&work, "a.txt", "from ours\n", "ours commit");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        let rw = env._tmp.path().join("rw");
        run_git(env._tmp.path(), &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()]);
        let tip_g = commit_file(&rw, "b.txt", "from remote\n", "remote commit");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        env.host.lock().unwrap().receive_packs.clear();
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        let our_m = run_git(&our_bare, &["rev-parse", "refs/heads/main"]);
        let remote_m = run_git(&remote_bare, &["rev-parse", "refs/heads/main"]);
        assert_eq!(our_m, remote_m);
        let parents = run_git(&our_bare, &["rev-list", "--parents", "-1", &our_m]);
        assert_eq!(parents, format!("{our_m} {tip_o} {tip_g}"));
        assert_eq!(
            env.host.lock().unwrap().receive_packs.get("/remote/app.git").copied(),
            Some(1)
        );
        let reflog = run_git(&remote_bare, &["reflog", "show", "--format=%H %P", "refs/heads/main"]);
        assert!(reflog.contains(&our_m), "{reflog}");
        let rev_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM source_merged_revisions WHERE repository_id=$1 AND commit_sha=$2)",
        )
        .bind(repo_id.to_string())
        .bind(&our_m)
        .fetch_one(&pool)
        .await?;
        assert!(rev_exists);
        Ok(())
    })
    .await
}

/// Test 4 (Spec §8.2): Case 2 conflict creates reconcile branch, records paths, and resumes immediately on merge.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_conflict_records_the_paths_and_a_branch_and_changes_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("two_way_conflict", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "README.md", "base\n", "base");
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::TwoWay,
        )
        .await?;
        export::reconcile(&state).await?;

        let tip_o = commit_file(&work, "README.md", "ours\n", "ours edit");
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        let rw = env._tmp.path().join("rw");
        run_git(
            env._tmp.path(),
            &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()],
        );
        let tip_g = commit_file(&rw, "README.md", "theirs\n", "remote edit");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        // Neither main changed; reconcile branch created at G.
        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), tip_o);
        assert_eq!(
            run_git(&remote_bare, &["rev-parse", "refs/heads/main"]),
            tip_g
        );
        let branch = format!("hamster/reconcile-export-{}", &tip_g[..12]);
        assert_eq!(
            run_git(&our_bare, &["rev-parse", &format!("refs/heads/{branch}")]),
            tip_g
        );

        let row = sqlx::query(
            "SELECT state, reason, reconcile FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("state"), "diverged");
        assert_eq!(
            row.get::<Option<String>, _>("reason").as_deref(),
            Some("conflict")
        );
        let rec: Value = row.get("reconcile");
        assert_eq!(rec["conflicts"], json!(["README.md"]));
        assert_eq!(rec["branch"], json!(branch));

        // Resolve conflict by merging G into Our Git main and recording a new merged revision.
        run_git(
            &work,
            &[
                "fetch",
                our_bare.to_str().unwrap(),
                &format!("refs/heads/{branch}:refs/heads/{branch}"),
            ],
        );
        let _ = StdCommand::new("git")
            .current_dir(&work)
            .args(["merge", &branch])
            .output();
        std::fs::write(work.join("README.md"), "resolved\n")?;
        run_git(&work, &["add", "README.md"]);
        run_git(&work, &["commit", "-m", "resolve conflict"]);
        let resolved_sha = run_git(&work, &["rev-parse", "HEAD"]);
        let resolved_tree = run_git(&work, &["rev-parse", "HEAD^{tree}"]);
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        revisions::record(
            &pool,
            project,
            &revisions::Observation {
                provider: Provider::OurGit,
                repository_id: repo_id.to_string(),
                branch_ref: "refs/heads/main".into(),
                commit_sha: resolved_sha.clone(),
                tree_sha: resolved_tree,
                approval_reference: format!("our_git:{}", Uuid::new_v4()),
                merged_at: Utc::now(),
            },
        )
        .await?;

        // Reconcile immediately without waiting 10 minutes!
        export::reconcile(&state).await?;
        assert_eq!(
            run_git(&remote_bare, &["rev-parse", "refs/heads/main"]),
            resolved_sha
        );
        let row2 = sqlx::query(
            "SELECT state, reason, reconcile FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row2.get::<String, _>("state"), "current");
        assert!(row2.get::<Option<String>, _>("reason").is_none());
        assert!(row2.get::<Option<Value>, _>("reconcile").is_none());
        // Reconcile branch deleted on Our Git!
        let branch_check = StdCommand::new("git")
            .current_dir(&our_bare)
            .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
            .output()?;
        assert!(!branch_check.status.success());
        Ok(())
    })
    .await
}

/// Test 5 (Spec §8.2): Remote pre-receive hook requiring linear history fails cleanly without looping.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_remote_that_requires_linear_history_fails_cleanly() -> anyhow::Result<()> {
    studio_db::test_util::isolated("linear_history_hook", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "base.txt", "base\n", "base");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::TwoWay,
        )
        .await?;
        export::reconcile(&state).await?;

        // Install pre-receive hook rejecting any 2-parent merge commit.
        let hook_path = remote_bare.join("hooks/pre-receive");
        std::fs::write(
            &hook_path,
            "#!/bin/sh\nwhile read old new ref; do\n  if [ -n \"$(git rev-list --merges $old..$new)\" ]; then\n    echo 'error: GH006: Protected branch update failed' >&2\n    echo 'Changes must not contain merge commits.' >&2\n    exit 1\n  fi\ndone\n",
        )?;
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755))?;

        // Both sides move cleanly -> Case 2 builds M, lands on Our Git first, remote rejects M.
        commit_file(&work, "a.txt", "a\n", "ours");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);
        let rw = env._tmp.path().join("rw");
        run_git(env._tmp.path(), &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()]);
        let tip_g = commit_file(&rw, "b.txt", "b\n", "remote");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        let our_m = run_git(&our_bare, &["rev-parse", "refs/heads/main"]);
        assert_eq!(run_git(&remote_bare, &["rev-parse", "refs/heads/main"]), tip_g);
        let row = sqlx::query(
            "SELECT state, reason, failures, last_error FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("state"), "failed");
        assert_eq!(row.get::<Option<String>, _>("reason").as_deref(), Some("linear_history"));
        assert_eq!(row.get::<i32, _>("failures"), 1);
        assert_eq!(
            row.get::<Option<String>, _>("last_error").as_deref(),
            Some(export_errors::LINEAR_HISTORY)
        );
        // Immediate backoff: claim_base returns None.
        assert!(export::claim_base(&state).await?.is_none());

        // Backdate 1 hour and reconcile again -> failures == 2, Our Git tip still M (no new commit).
        sqlx::query(
            "UPDATE source_export_targets SET attempted_at=now() - interval '2 hours' WHERE repository_id=$1",
        )
        .bind(repo_id)
        .execute(&pool)
        .await?;
        export::reconcile(&state).await?;
        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), our_m);
        let failures: i32 = sqlx::query_scalar(
            "SELECT failures FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(failures, 2);
        Ok(())
    })
    .await
}

/// Test 6 (Spec §8.2): Concurrent Our Git merge causes CAS retry on new base, bounded at 3 retries.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_concurrent_our_git_merge_makes_the_import_retry_on_the_new_base() -> anyhow::Result<()> {
    studio_db::test_util::isolated("cas_retry", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "base.txt", "base\n", "base");
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::TwoWay,
        )
        .await?;
        export::reconcile(&state).await?;

        let rw = env._tmp.path().join("rw");
        run_git(
            env._tmp.path(),
            &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()],
        );
        let tip_g = commit_file(&rw, "remote.txt", "remote\n", "remote");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        // Hook moves Our Git main once from O to O' right before the first leased push.
        let o_prime = Arc::new(Mutex::new(String::new()));
        let o_prime_hook = o_prime.clone();
        let work_hook = work.clone();
        let bare_hook = our_bare.clone();
        let fired = Arc::new(Mutex::new(false));
        let fired_hook = fired.clone();
        let _guard = test_hooks::set_before_our_git_push(Box::new(move || {
            let o_prime = o_prime_hook.clone();
            let work = work_hook.clone();
            let bare = bare_hook.clone();
            let fired = fired_hook.clone();
            Box::pin(async move {
                let mut f = fired.lock().unwrap();
                if !*f {
                    *f = true;
                    let sha = commit_file(&work, "concurrent.txt", "o-prime\n", "concurrent");
                    run_git(
                        &work,
                        &["push", bare.to_str().unwrap(), "main:refs/heads/main"],
                    );
                    *o_prime.lock().unwrap() = sha;
                }
                Ok(())
            })
        }))
        .await;

        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;
        drop(_guard);

        let op = o_prime.lock().unwrap().clone();
        assert!(!op.is_empty());
        let final_m = run_git(&our_bare, &["rev-parse", "refs/heads/main"]);
        let parents = run_git(&our_bare, &["rev-list", "--parents", "-1", &final_m]);
        assert_eq!(parents, format!("{final_m} {op} {tip_g}"));
        assert_eq!(
            run_git(&remote_bare, &["rev-parse", "refs/heads/main"]),
            final_m
        );

        // Retry bound: move Our Git on every attempt -> stops after 3 retries, state='pending', lease released.
        run_git(&rw, &["pull", "origin", "main"]);
        let tip_g2 = commit_file(&rw, "remote2.txt", "r2\n", "remote2");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        let _ = tip_g2;
        run_git(&work, &["pull", our_bare.to_str().unwrap(), "main"]);
        let counter = Arc::new(Mutex::new(0usize));
        let counter_h = counter.clone();
        let work_h = work.clone();
        let bare_h = our_bare.clone();
        let _guard2 = test_hooks::set_before_our_git_push(Box::new(move || {
            let counter = counter_h.clone();
            let work = work_h.clone();
            let bare = bare_h.clone();
            Box::pin(async move {
                let mut c = counter.lock().unwrap();
                *c += 1;
                let n = *c;
                commit_file(&work, &format!("race_{n}.txt"), "x\n", &format!("race {n}"));
                run_git(
                    &work,
                    &["push", bare.to_str().unwrap(), "main:refs/heads/main"],
                );
                Ok(())
            })
        }))
        .await;
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;
        drop(_guard2);
        assert_eq!(*counter.lock().unwrap(), MAX_CAS_RETRIES + 1);
        let row = sqlx::query(
            "SELECT state, claimed_until FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("state"), "pending");
        assert!(
            row.get::<Option<DateTime<Utc>>, _>("claimed_until")
                .is_none()
        );
        Ok(())
    })
    .await
}

/// Test 7 (Spec §8.2): Crash after Our Git push is recovered cleanly on next attempt.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_crash_after_the_our_git_push_is_completed_by_the_next_attempt() -> anyhow::Result<()> {
    studio_db::test_util::isolated("crash_recovery", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "base.txt", "base\n", "base");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::TwoWay,
        )
        .await?;
        export::reconcile(&state).await?;

        let rw = env._tmp.path().join("rw");
        run_git(env._tmp.path(), &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()]);
        let tip_g = commit_file(&rw, "remote.txt", "remote\n", "remote");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        // Simulate crash right before recording the import in DB.
        let _guard = test_hooks::set_before_record_import(Box::new(|| {
            Box::pin(async { Err(AppError::Unavailable("simulated crash".into())) })
        }))
        .await;
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        assert!(export::reconcile(&state).await.is_err());
        drop(_guard);

        // Our Git has G, intent is recorded, no revision row yet!
        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), tip_g);
        let intent: Option<String> = sqlx::query_scalar(
            "SELECT import_sha FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(intent.as_deref(), Some(tip_g.as_str()));
        let rev_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM source_merged_revisions WHERE repository_id=$1 AND commit_sha=$2",
        )
        .bind(repo_id.to_string())
        .bind(&tip_g)
        .fetch_one(&pool)
        .await?;
        assert_eq!(rev_count, 0);

        // Next attempt recovers without pushing to Our Git again.
        let our_receives_before = env
            .host
            .lock()
            .unwrap()
            .receive_packs
            .get("/ours/app.git")
            .copied()
            .unwrap_or(0);
        sqlx::query("UPDATE source_export_targets SET state='pending', attempted_at=NULL WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        let our_receives_after = env
            .host
            .lock()
            .unwrap()
            .receive_packs
            .get("/ours/app.git")
            .copied()
            .unwrap_or(0);
        assert_eq!(our_receives_after, our_receives_before);

        let row = sqlx::query(
            "SELECT state, pushed_sha, import_sha FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("state"), "current");
        assert_eq!(row.get::<Option<String>, _>("pushed_sha").as_deref(), Some(tip_g.as_str()));
        assert!(row.get::<Option<String>, _>("import_sha").is_none());
        let rev_count_after: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM source_merged_revisions WHERE repository_id=$1 AND commit_sha=$2",
        )
        .bind(repo_id.to_string())
        .bind(&tip_g)
        .fetch_one(&pool)
        .await?;
        assert_eq!(rev_count_after, 1);
        Ok(())
    })
    .await
}

/// Test 8 (Spec §8.2): Sync mode, manual import, authz (including archived access project), and MCP.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn sync_mode_and_import_over_http() -> anyhow::Result<()> {
    studio_db::test_util::isolated("sync_mode_http_authz", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, admin) = setup_member(&pool).await?;

        // Create a second user with git_merge (NOT manage_org) and a viewer (neither).
        let contributor = Uuid::new_v4();
        let viewer = Uuid::new_v4();
        let merge_role = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Project merge',ARRAY['git_read','git_write','git_merge'])",
        )
        .bind(merge_role)
        .bind(org)
        .execute(&pool)
        .await?;
        for (uid, name) in [(contributor, "contrib"), (viewer, "viewer")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(uid)
                .bind(name)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(uid)
                .execute(&pool)
                .await?;
        }
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect)
             VALUES($1,$2,$3,'user',$4,$5,'allow')",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(project)
        .bind(contributor)
        .bind(merge_role)
        .execute(&pool)
        .await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "base.txt", "base\n", "base");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        let remote_url = format!("{}/remote/app.git", env.origin);
        let repo_id = insert_repo(
            &pool,
            org,
            project,
            admin,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &remote_url,
            SyncMode::MirrorOnly,
        )
        .await?;
        export::reconcile(&state).await?;

        // 1. set_mode: Admin succeeds (idempotent), Contributor gets Forbidden.
        let updated = export::set_mode_in(
            &state,
            current_user(admin),
            org,
            project,
            repo_id,
            SyncMode::TwoWay,
        )
        .await?;
        assert_eq!(updated["syncMode"], "two_way");
        let updated_again = export::set_mode_in(
            &state,
            current_user(admin),
            org,
            project,
            repo_id,
            SyncMode::TwoWay,
        )
        .await?;
        assert_eq!(updated_again["syncMode"], "two_way");
        assert!(matches!(
            export::set_mode_in(
                &state,
                current_user(contributor),
                org,
                project,
                repo_id,
                SyncMode::MirrorOnly,
            )
            .await,
            Err(AppError::Forbidden)
        ));

        // 2. Token replace on same remote preserves pushed_sha & sync_mode.
        let pushed_before = updated["pushedSha"].as_str().unwrap().to_owned();
        let rotated = export::save_in(
            &state,
            current_user(admin),
            org,
            project,
            repo_id,
            Kind::Gitea,
            &remote_url,
            "new-token",
            None,
        )
        .await?;
        assert_eq!(rotated["pushedSha"].as_str(), Some(pushed_before.as_str()));
        assert_eq!(rotated["syncMode"], "two_way");

        // Switch back to mirror_only and test manual import.
        export::set_mode_in(
            &state,
            current_user(admin),
            org,
            project,
            repo_id,
            SyncMode::MirrorOnly,
        )
        .await?;
        export::reconcile(&state).await?;

        // Not diverged -> 409 Conflict.
        assert!(matches!(
            import_in(&state, current_user(contributor), org, project, repo_id, true).await,
            Err(AppError::Conflict(_))
        ));

        // Advance remote -> diverged.
        let rw = env._tmp.path().join("rw");
        run_git(env._tmp.path(), &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()]);
        let tip_g = commit_file(&rw, "r.txt", "r\n", "remote");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        // Viewer (no git_merge) -> 403 Forbidden.
        assert!(matches!(
            import_in(&state, current_user(viewer), org, project, repo_id, true).await,
            Err(AppError::Forbidden)
        ));

        // Archived access project check (0aebc02e1): move repository access_project_id to an
        // archived project where contributor holds git_merge -> allowed; viewer -> forbidden.
        let archived_proj = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id,archived_at)
             VALUES($1,$2,'Archived',$3,'tenant-arch','project-arch',now())",
        )
        .bind(archived_proj)
        .bind(org)
        .bind(format!("arch-{}", archived_proj.simple()))
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
             VALUES($1,$2,$1,$2,'project',$3)",
        )
        .bind(archived_proj)
        .bind(org)
        .bind(admin)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect)
             VALUES($1,$2,$3,'user',$4,$5,'allow')",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(archived_proj)
        .bind(contributor)
        .bind(merge_role)
        .execute(&pool)
        .await?;
        sqlx::query("UPDATE our_git_repositories SET access_project_id=$1 WHERE id=$2")
            .bind(archived_proj)
            .bind(repo_id)
            .execute(&pool)
            .await?;

        let imported = import_in(&state, current_user(contributor), org, project, repo_id, true).await?;
        assert_eq!(imported["import"]["outcome"], "fast_forwarded");
        assert_eq!(imported["state"], "current");
        assert_eq!(run_git(&our_bare, &["rev-parse", "refs/heads/main"]), tip_g);

        // Clear access_project_id back to NULL and test agent/MCP helpers.
        sqlx::query("UPDATE our_git_repositories SET access_project_id=NULL WHERE id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        for mode in ["two_way", "bogus"] {
            assert!(matches!(
                agent::export_mode(&state, admin, org, project, mode).await,
                Err(AppError::Invalid(_))
            ));
        }
        Ok(())
    })
    .await
}

/// The other host's branch is rewritten after its state was last recorded. Neither of an agent's
/// paths imports it, and the person's confirmed import still does.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn an_agent_never_imports_a_branch_rewritten_since_it_was_last_seen() -> anyhow::Result<()> {
    studio_db::test_util::isolated("agent_rewritten_import", |pool| async move {
        use crate::settings;
        use studio_identity::settings::{Authority, Caller, Target};
        let env = start_env().await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var("STUDIO_OUR_GIT_URL", format!("{}/", env.origin));
            std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "test");
        }
        let state = state_for(pool.clone()).await?;
        let grant = member(&state, "admin").await?;
        let (org, project, owner) = (grant.org_id, grant.project_id, grant.actor_id);

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        let base = commit_file(&work, "base.txt", "base\n", "base");
        commit_file(&work, "ours.txt", "ours\n", "removed there later");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);
        let repo_id = insert_repo(
            &pool, org, project, owner, "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::MirrorOnly,
        )
        .await?;
        export::reconcile(&state).await?;

        let rw = env._tmp.path().join("rw");
        run_git(env._tmp.path(), &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()]);
        commit_file(&rw, "ahead.txt", "ahead\n", "ahead");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        let recorded_ahead = "UPDATE source_export_targets SET state='diverged',reason='remote_ahead' WHERE repository_id=$1";
        run_git(&rw, &["reset", "--hard", &base]);
        commit_file(&rw, "rewritten.txt", "rewritten\n", "rewritten");
        run_git(&rw, &["push", "--force", "origin", "main:refs/heads/main"]);

        let refs = || (run_git(&our_bare, &["for-each-ref"]), run_git(&remote_bare, &["for-each-ref"]));
        let before = refs();
        let caller = Caller { authority: Authority::Agent(&grant), target: Target::Project(project) };
        let form = json!({"repository": repo_id}).to_string();
        for through_settings in [true, false] {
            sqlx::query(recorded_ahead).bind(repo_id).execute(&pool).await?;
            let refused = if through_settings {
                settings::update(&state, caller, "source/export-import", Some(&form), None).await
            } else {
                agent::export_import(&state, owner, org, project).await
            };
            let Err(AppError::Conflict(message)) = refused else {
                panic!("an agent's import must be refused: {refused:?}");
            };
            assert!(message.contains("rewritten") && message.contains(&format!("#settings/projects/{project}/source")), "{message}");
            assert_eq!(refs(), before, "nothing is written to either host");
        }
        let imported = import_in(&state, current_user(owner), org, project, repo_id, true).await?;
        assert_eq!(imported["import"]["outcome"], "merged", "{imported}");
        Ok(())
    })
    .await
}

/// Test 9 (Spec §8.2): Stale worker does not overwrite a newer owner's state.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_stale_worker_does_not_overwrite_a_newer_owner() -> anyhow::Result<()> {
    studio_db::test_util::isolated("stale_worker_lease", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        let base = commit_file(&work, "base.txt", "base\n", "base");
        run_git(&work, &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"]);

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::MirrorOnly,
        )
        .await?;

        // Worker 1 claims the row.
        let stale_claim = export::claim_base(&state).await?.expect("should claim");

        // Lease expires in SQL; a newer owner finishes and sets state='current' at a known SHA.
        sqlx::query(
            "UPDATE source_export_targets SET state='current', pushed_sha=$2, claimed_until=NULL WHERE repository_id=$1",
        )
        .bind(repo_id)
        .bind(&base)
        .execute(&pool)
        .await?;

        // Stale worker runs execute_base with an unreachable remote or stale lease -> 0 rows overwritten!
        let _ = export::execute_base(&state, stale_claim).await;
        let row = sqlx::query(
            "SELECT state, pushed_sha FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(row.get::<String, _>("state"), "current");
        assert_eq!(row.get::<Option<String>, _>("pushed_sha").as_deref(), Some(base.as_str()));
        let _ = remote_bare;
        Ok(())
    })
    .await
}

/// Test 10 (Spec §8.2): Mirror-only target never fetches objects from the remote when remote is ahead.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn a_mirror_only_target_never_fetches_from_the_remote() -> anyhow::Result<()> {
    studio_db::test_util::isolated("mirror_only_zero_fetch", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "base.txt", "base\n", "base");
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::MirrorOnly,
        )
        .await?;
        export::reconcile(&state).await?;

        // Remote advances.
        let rw = env._tmp.path().join("rw");
        run_git(
            env._tmp.path(),
            &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()],
        );
        commit_file(&rw, "r.txt", "remote\n", "remote");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);

        {
            let mut h = env.host.lock().unwrap();
            h.info_refs.clear();
            h.upload_packs.clear();
        }
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        let row =
            sqlx::query("SELECT state, reason FROM source_export_targets WHERE repository_id=$1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(row.get::<String, _>("state"), "diverged");
        assert_eq!(
            row.get::<Option<String>, _>("reason").as_deref(),
            Some("remote_ahead")
        );

        let h = env.host.lock().unwrap();
        assert!(
            h.info_refs.get("/remote/app.git").copied().unwrap_or(0) >= 1,
            "should check remote info/refs"
        );
        assert_eq!(
            h.upload_packs.get("/remote/app.git").copied().unwrap_or(0),
            0,
            "mirror_only must NEVER fetch objects (git-upload-pack) from the remote"
        );
        Ok(())
    })
    .await
}

/// Regression test: if `import_in` fails after `reconcile_target` renewed `target.lease`
/// (e.g. in `write_intent`), the error cleanup must release the renewed lease so
/// `claimed_until` is NULL rather than stranded for 30 minutes.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn manual_import_releases_renewed_lease_on_post_renewal_error() -> anyhow::Result<()> {
    studio_db::test_util::isolated("import_in_renewed_lease_cleanup", |pool| async move {
        let env = start_env().await?;
        let (state, org, project, owner) = setup_member(&pool).await?;

        let our_bare = init_bare_repo(&env.git_root, "ours/app.git");
        let remote_bare = init_bare_repo(&env.git_root, "remote/app.git");
        let work = env._tmp.path().join("work");
        std::fs::create_dir_all(&work)?;
        run_git(&work, &["init", "-b", "main"]);
        commit_file(&work, "base.txt", "base\n", "base");
        run_git(
            &work,
            &["push", our_bare.to_str().unwrap(), "main:refs/heads/main"],
        );

        let repo_id = insert_repo(
            &pool,
            org,
            project,
            owner,
            "ours/app",
            &format!("{}/ours/app.git", env.origin),
            &format!("{}/remote/app.git", env.origin),
            SyncMode::MirrorOnly,
        )
        .await?;
        export::reconcile(&state).await?;

        // Remote advances -> diverged.
        let rw = env._tmp.path().join("rw");
        run_git(
            env._tmp.path(),
            &["clone", remote_bare.to_str().unwrap(), rw.to_str().unwrap()],
        );
        let tip_g = commit_file(&rw, "remote.txt", "remote\n", "remote");
        run_git(&rw, &["push", "origin", "main:refs/heads/main"]);
        sqlx::query("UPDATE source_export_targets SET state='pending' WHERE repository_id=$1")
            .bind(repo_id)
            .execute(&pool)
            .await?;
        export::reconcile(&state).await?;

        // Inject an error AFTER write_intent has renewed target.lease to now()+30m.
        let _guard = test_hooks::set_before_record_import(Box::new(|| {
            Box::pin(async { Err(AppError::Unavailable("post-renewal failure".into())) })
        }))
        .await;
        let err = import_in(&state, current_user(owner), org, project, repo_id, true).await;
        assert!(err.is_err(), "expected injected post-renewal error");
        drop(_guard);

        // Renewed lease MUST be cleared immediately (not stranded for 30 minutes).
        let claimed_until: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT claimed_until FROM source_export_targets WHERE repository_id=$1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await?;
        assert!(
            claimed_until.is_none(),
            "claimed_until must be NULL after post-renewal error, got {claimed_until:?}"
        );

        // A follow-up manual import immediately succeeds and recovers the intent.
        let recovered = import_in(&state, current_user(owner), org, project, repo_id, true).await?;
        assert_eq!(recovered["state"], "current");
        assert_eq!(recovered["pushedSha"].as_str(), Some(tip_g.as_str()));
        Ok(())
    })
    .await
}
