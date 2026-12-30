//! What coding sessions push: their threads' branches, in every repository they work in, with
//! the installation's delivery credential or with the thread's own sign-in.
//! Studio's own pushes, other services' and members' keep their own rules.
use super::*;
use axum::{
    Json,
    extract::Path,
    routing::{get, post},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::Mutex;

const NEW: &str = "0000000000000000000000000000000000000000";
const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";
const THREAD: &str = "refs/heads/threads/0190a0a0-0000-7000-8000-000000000001";
/// Git cannot check out a repository that has both `THREAD` and this.
const BELOW: &str = "refs/heads/threads/0190a0a0-0000-7000-8000-000000000001/x";

fn packet(value: &str) -> Vec<u8> {
    let mut result = format!("{:04x}", value.len() + 4).into_bytes();
    result.extend(value.as_bytes());
    result
}
/// One push with these `(old, new, ref)` updates that asks for Git's report.
fn push(updates: &[(&str, &str, &str)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (index, (old, new, name)) in updates.iter().enumerate() {
        let asks = if index == 0 {
            "\0report-status side-band-64k"
        } else {
            ""
        };
        bytes.extend(packet(&format!("{old} {new} {name}{asks}")));
    }
    bytes.extend(b"0000PACKdata");
    bytes
}
fn headers(repository: &str, token: &str) -> HeaderMap {
    HeaderMap::from_iter([
        (
            "x-original-method".parse().unwrap(),
            HeaderValue::from_static("POST"),
        ),
        (
            "x-original-uri".parse().unwrap(),
            format!("/git/team/{repository}.git/git-receive-pack")
                .parse()
                .unwrap(),
        ),
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-git-receive-pack-request"),
        ),
        (
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        ),
    ])
}

/// A push the Git service received: the repository, the credential and the bytes.
type Received = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

/// A Git service that knows the services `source` and `sync` by those tokens, and the token
/// `delivery` by a name of its own.
async fn git_service() -> anyhow::Result<(Config, Received, tokio::task::JoinHandle<()>)> {
    let received = Received::default();
    let recorded = received.clone();
    let app = Router::new()
        .route(
            "/_auth/me",
            get(|headers: HeaderMap| async move {
                let token = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "));
                match token {
                    Some(name @ ("source" | "sync")) => {
                        Json(json!({"principal":name,"write":true})).into_response()
                    }
                    Some("delivery") => {
                        Json(json!({"principal":"source-contributor","write":true})).into_response()
                    }
                    _ => StatusCode::UNAUTHORIZED.into_response(),
                }
            }),
        )
        .route(
            "/team/{repository}/git-receive-pack",
            post(
                move |Path(repository): Path<String>, headers: HeaderMap, body: Body| {
                    let recorded = recorded.clone();
                    async move {
                        let bytes = axum::body::to_bytes(body, 65536).await.unwrap();
                        let credential = headers[header::AUTHORIZATION].to_str().unwrap();
                        recorded.lock().await.push((
                            repository,
                            credential.to_owned(),
                            bytes.to_vec(),
                        ));
                        "000eunpack ok\n0000"
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = Config {
        auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
        services: HashSet::from(["source".into(), "source-contributor".into(), "sync".into()]),
        merge_services: HashSet::from(["source".into()]),
        merge_authorization: Some(HeaderValue::from_static("Bearer source")),
        read_authorization: None,
        // A Git service without a `member` credential takes members' pushes as delivery.
        member_authorization: Some(HeaderValue::from_static("Bearer delivery")),
        // The Git service may no longer know an earlier credential.
        delivery_authorizations: vec![
            (DELIVERY_TOKEN, HeaderValue::from_static("Bearer delivery")),
            (ENROLL_TOKEN, HeaderValue::from_static("Bearer retired")),
        ],
        organization: None,
    };
    Ok((config, received, task))
}

/// Two repositories in one project, and the Git token of a member who may push there.
async fn project_with_member(pool: &sqlx::PgPool, state: &AppState) -> anyhow::Result<String> {
    let (owner, member) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(owner, "Owner"), (member, "Member")] {
        sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
            .bind(id)
            .bind(name)
            .bind(format!("{id}@example.test"))
            .execute(pool)
            .await?;
    }
    let org = state.authz.bootstrap_org(owner).await?;
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Push fixture','push-fixture')",
    )
    .bind(project)
    .bind(org)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
        .bind(project)
        .bind(org)
        .bind(owner)
        .execute(pool)
        .await?;
    for name in ["app", "docs"] {
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$4,'organization',$2,$3,$4,$4,$4,'{}','active')")
            .bind(repository)
            .bind(org)
            .bind(owner)
            .bind(name)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,$3,'main')")
            .bind(repository)
            .bind(project)
            .bind(format!("team/{name}"))
            .execute(pool)
            .await?;
    }
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(org)
        .bind(member)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','manual' FROM authz_roles WHERE org_id=$2 AND tier=2")
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(project)
        .bind(member)
        .execute(pool)
        .await?;
    let token = crate::agent_access::new_git_token()?;
    sqlx::query("INSERT INTO git_connections(id,actor_id,label,ceiling,issued_by,token_hash,expires_at) VALUES($1,$2,'Git on test','write','settings',$3,now()+interval '30 days')")
        .bind(Uuid::new_v4())
        .bind(member)
        .bind(hex::encode(Sha256::digest(token.as_bytes())))
        .execute(pool)
        .await?;
    Ok(token)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses isolated migrated schema and a loopback Git service"]
async fn postgres_coding_sessions_push_only_thread_branches() -> anyhow::Result<()> {
    studio_db::test_util::isolated("git_delivery_push", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let member = project_with_member(&pool, &state).await?;
        let (config, received, task) = git_service().await?;
        let send = async |repository: &str, token: &str, bytes: Vec<u8>| {
            let response = receive_request(
                &state,
                &headers(repository, token),
                Body::from(bytes),
                &config,
                None,
                None,
            )
            .await
            .map_err(|status| anyhow::anyhow!("{token} to {repository}: {status}"))?;
            let body = axum::body::to_bytes(response.into_body(), 65536).await?;
            anyhow::Ok(String::from_utf8_lossy(&body).into_owned())
        };

        // Each push arrives at the Git service unchanged, with the credential named last.
        for (what, repository, token, bytes, credential) in [
            (
                "a delivery's first push",
                "app",
                "delivery",
                push(&[(NEW, FIRST, THREAD)]),
                "delivery",
            ),
            (
                "a second delivery on the thread",
                "app",
                "delivery",
                push(&[(FIRST, SECOND, THREAD)]),
                "delivery",
            ),
            (
                "the thread's branch in a second repository",
                "docs",
                "delivery",
                push(&[(NEW, FIRST, THREAD)]),
                "delivery",
            ),
            (
                "Git's empty probe before a large push",
                "app",
                "delivery",
                b"0000".to_vec(),
                "delivery",
            ),
            (
                "Studio bringing main into the thread",
                "app",
                "source",
                push(&[(FIRST, SECOND, THREAD)]),
                "source",
            ),
            (
                "Studio merging a change",
                "app",
                "source",
                push(&[(FIRST, SECOND, "refs/heads/main")]),
                "source",
            ),
            (
                "the first commit of a repository Studio creates",
                "app",
                "source",
                push(&[(NEW, FIRST, "refs/heads/main")]),
                "source",
            ),
            (
                "Studio's helper branch for new commits from another Git host",
                "app",
                "source",
                push(&[(NEW, FIRST, "refs/heads/hamster/reconcile-export-1")]),
                "source",
            ),
            (
                "Studio deleting that helper branch",
                "app",
                "source",
                push(&[(FIRST, NEW, "refs/heads/hamster/reconcile-export-1")]),
                "source",
            ),
            (
                "another service of the installation",
                "app",
                "sync",
                push(&[(FIRST, SECOND, "refs/heads/feature")]),
                "sync",
            ),
            (
                "a member's branch",
                "app",
                member.as_str(),
                push(&[(NEW, FIRST, "refs/heads/feature")]),
                "delivery",
            ),
        ] {
            let answer = send(repository, token, bytes.clone()).await?;
            assert!(answer.contains("unpack ok"), "{what}: {answer}");
            let last = received.lock().await.pop();
            assert_eq!(
                last,
                Some((
                    format!("{repository}.git"),
                    format!("Bearer {credential}"),
                    bytes
                )),
                "{what}"
            );
        }
        assert!(received.lock().await.is_empty(), "each push arrived once");

        // Anything else is refused as a whole, in Git's own report, before it is forwarded.
        for updates in [
            &[(FIRST, NEW, THREAD)][..],
            &[(NEW, FIRST, "refs/heads/feature")],
            &[(FIRST, NEW, "refs/heads/feature")],
            &[(FIRST, SECOND, "refs/heads/main")],
            &[(FIRST, NEW, "refs/heads/main")],
            &[(NEW, FIRST, "refs/tags/v1")],
            &[(NEW, FIRST, BELOW)],
            &[(FIRST, SECOND, BELOW)],
            &[(FIRST, SECOND, THREAD), (NEW, FIRST, BELOW)],
            &[(NEW, FIRST, THREAD), (NEW, FIRST, "refs/heads/feature")],
        ] {
            let answer = send("app", "delivery", push(updates)).await?;
            for (_, _, name) in updates {
                assert!(
                    answer.contains(&format!("ng {name} {DELIVERY_REFUSAL}")),
                    "{answer}"
                );
            }
        }
        assert!(
            received.lock().await.is_empty(),
            "a refused push is not forwarded"
        );
        task.abort();
        Ok(())
    })
    .await
}

/// A thread whose work runs in a sandbox, and its own Git token for each of `repositories`.
async fn working_thread(
    pool: &sqlx::PgPool,
    repositories: &[&str],
) -> anyhow::Result<(Uuid, Vec<String>)> {
    let (org, project, starter): (Uuid, Uuid, Uuid) =
        sqlx::query_as("SELECT org_id,id,creator_id FROM resources WHERE id=(SELECT project_id FROM our_git_repositories LIMIT 1)")
            .fetch_one(pool)
            .await?;
    let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(starter).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Push','Contract')")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,$6,'system-agent')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(starter).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Push',$5,now()+interval '1 hour')")
        .bind(grant).bind(starter).bind(org).bind(project).bind(grant.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,$7,'fixture','running')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(starter).bind(grant).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation) VALUES($1,'openshell','active',1)")
        .bind(thread)
        .execute(pool)
        .await?;
    let mut tokens = Vec::new();
    for name in repositories {
        let (token, hash) = crate::agent_access::new_thread_git_token()?;
        sqlx::query("INSERT INTO thread_git_connections(id,thread_id,repository_id,org_id,actor_id,public_config,token_hash,state) SELECT $1,$2,id,$3,$4,'{}',$5,'active' FROM our_git_repositories WHERE full_name=$6")
            .bind(Uuid::new_v4()).bind(thread).bind(org).bind(starter).bind(hash).bind(format!("team/{name}")).execute(pool).await?;
        tokens.push(token);
    }
    Ok((thread, tokens))
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses isolated migrated schema and a loopback Git service"]
async fn postgres_a_thread_pushes_its_own_branch_while_its_work_goes_on() -> anyhow::Result<()> {
    studio_db::test_util::isolated("git_thread_push", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        project_with_member(&pool, &state).await?;
        let (first, tokens) = working_thread(&pool, &["app", "docs"]).await?;
        let (second, others) = working_thread(&pool, &["app"]).await?;
        let (config, received, task) = git_service().await?;
        let send = async |repository: &str, token: &str, bytes: Vec<u8>| {
            let response = receive_request(
                &state,
                &headers(repository, token),
                Body::from(bytes),
                &config,
                None,
                None,
            )
            .await?;
            let body = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?;
            Ok::<_, StatusCode>(String::from_utf8_lossy(&body).into_owned())
        };
        let read = async |repository: &str, token: &str| {
            let mut headers = headers(repository, token);
            headers.insert("x-original-method", HeaderValue::from_static("GET"));
            headers.insert(
                "x-original-uri",
                format!("/git/team/{repository}.git/info/refs?service=git-upload-pack")
                    .parse()
                    .unwrap(),
            );
            headers.insert(header::COOKIE, HeaderValue::from_static("session=x"));
            authorize_request(&state, &headers, &config, None, None).await
        };
        let state_is = async |thread: Uuid, work: &str| {
            sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
                .bind(thread)
                .bind(work)
                .execute(&pool)
                .await
        };
        let (own, other) = (
            format!("refs/heads/threads/{first}"),
            format!("refs/heads/threads/{second}"),
        );
        let (own, other) = (own.as_str(), other.as_str());

        // Each thread pushes its own branch, in every repository it works in.
        for (what, repository, token, bytes) in [
            ("a first push", "app", &tokens[0], push(&[(NEW, FIRST, own)])),
            ("a second push", "app", &tokens[0], push(&[(FIRST, SECOND, own)])),
            ("a second repository", "docs", &tokens[1], push(&[(NEW, FIRST, own)])),
            ("another thread", "app", &others[0], push(&[(NEW, FIRST, other)])),
            ("Git's empty probe", "app", &tokens[0], b"0000".to_vec()),
        ] {
            let answer = send(repository, token, bytes.clone()).await;
            assert!(
                answer.as_ref().is_ok_and(|a| a.contains("unpack ok")),
                "{what}: {answer:?}"
            );
            assert_eq!(
                received.lock().await.pop(),
                Some((format!("{repository}.git"), "Bearer delivery".into(), bytes)),
                "{what}"
            );
        }
        let audited: Vec<String> = sqlx::query_scalar(
            "SELECT data->>'threadId' FROM audit_events WHERE action='git.push.authorized' ORDER BY id",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(audited.len(), 4, "the empty probe updates nothing");
        assert_eq!(audited.iter().filter(|id| **id == first.to_string()).count(), 3);

        // Every other ref is refused as a whole, in Git's own report.
        for updates in [
            &[(FIRST, NEW, own)][..],
            &[(FIRST, SECOND, other)],
            &[(NEW, FIRST, "refs/heads/threads/other")],
            &[(NEW, FIRST, "refs/heads/feature")],
            &[(FIRST, SECOND, "refs/heads/main")],
            &[(NEW, FIRST, "refs/tags/v1")],
            &[(FIRST, SECOND, own), (NEW, FIRST, "refs/heads/feature")],
        ] {
            let answer = send("app", &tokens[0], push(updates)).await;
            for (_, _, name) in updates {
                assert!(
                    answer
                        .as_ref()
                        .is_ok_and(|a| a.contains(&format!("ng {name} {OTHER_BRANCH_REFUSAL}"))),
                    "{answer:?}"
                );
            }
        }
        // A sign-in is for one repository.
        assert_eq!(
            send("docs", &tokens[0], push(&[(NEW, FIRST, own)])).await,
            Err(StatusCode::FORBIDDEN)
        );
        assert!(matches!(read("docs", &tokens[0]).await, Err(StatusCode::FORBIDDEN)));

        // Work that has ended still reads, and pushes again once it continues.
        for ended in ["completed", "failed", "stopped"] {
            state_is(first, ended).await?;
            let answer = send("app", &tokens[0], push(&[(FIRST, SECOND, own)])).await;
            assert!(
                answer.as_ref().is_ok_and(|a| a.contains(IDLE_THREAD_REFUSAL)),
                "{ended}: {answer:?}"
            );
            let sent = read("app", &tokens[0]).await.map_err(|s| anyhow::anyhow!("{s}"))?;
            assert_eq!(sent[header::AUTHORIZATION], "Bearer delivery");
            assert!(!sent.contains_key(header::COOKIE));
        }
        assert!(received.lock().await.is_empty(), "a refused push is not forwarded");
        state_is(first, "running").await?;
        let answer = send("app", &tokens[0], push(&[(FIRST, SECOND, own)])).await;
        assert!(answer.is_ok_and(|a| a.contains("unpack ok")));

        // A sign-in that is over, and one Studio never issued, sign nobody in.
        sqlx::query("UPDATE thread_git_connections SET state='revoking' WHERE thread_id=$1")
            .bind(first)
            .execute(&pool)
            .await?;
        let (unknown, _) = crate::agent_access::new_thread_git_token()?;
        for token in [&tokens[0], &unknown] {
            assert!(matches!(read("app", token).await, Err(StatusCode::UNAUTHORIZED)));
        }
        assert!(read("app", &others[0]).await.is_ok(), "the other thread goes on");
        task.abort();
        Ok(())
    })
    .await
}

#[test]
fn only_creating_or_moving_a_threads_branch_counts() {
    let only = |updates: &[(&str, &str)]| {
        only_moves_threads(&Prelude {
            bytes: Bytes::new(),
            carry: Bytes::new(),
            stream: Body::empty().into_data_stream(),
            refs: HashSet::new(),
            updates: updates
                .iter()
                .map(|(new, name)| json!({"ref":name,"old":FIRST,"new":new}))
                .collect(),
            capabilities: Vec::new(),
        })
    };
    assert!(only(&[]));
    assert!(only(&[(SECOND, THREAD)]));
    // Thread ids of every version have the same form.
    for id in [
        "7d9f2c1e-5b34-4a6f-9c0d-2e8b7a1f3c55",
        "67248048-2ce9-8369-82e1-b58945fe2fdb",
    ] {
        assert!(only(&[(SECOND, &format!("refs/heads/threads/{id}"))]));
    }
    assert!(!only(&[(NEW, THREAD)]));
    assert!(!only(&[(&"0".repeat(64), THREAD)]));
    for name in [
        BELOW,
        "refs/heads/threads",
        "refs/heads/threads/",
        "refs/heads/threads/x",
        "refs/heads/threads/x/0190a0a0-0000-7000-8000-000000000001",
        "refs/heads/threads/0190a0a0-0000-7000-8000-000000000001/",
        "refs/heads/threads/0190a0a000007000800000000000000a",
        "refs/heads/threads/0190A0A0-0000-7000-8000-000000000001",
        "refs/heads/feature",
        "refs/heads/feature/threads/x",
        "refs/tags/threads/x",
        "refs/threads/x",
    ] {
        assert!(!only(&[(SECOND, name)]), "{name}");
        assert!(!only(&[(SECOND, THREAD), (SECOND, name)]), "{name}");
    }
}
