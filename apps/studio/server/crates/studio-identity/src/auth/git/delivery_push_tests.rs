//! What coding sessions push: their threads' branches, in every repository they work in.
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

/// A Git service that knows the services `source`, `delivery` and `sync` by those tokens.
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
                    Some(name @ ("source" | "delivery" | "sync")) => {
                        Json(json!({"principal":name,"write":true})).into_response()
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
        services: HashSet::from(["source".into(), "delivery".into(), "sync".into()]),
        merge_services: HashSet::from(["source".into()]),
        merge_authorization: Some(HeaderValue::from_static("Bearer source")),
        read_authorization: None,
        // A Git service without a `member` credential takes members' pushes as delivery.
        member_authorization: Some(HeaderValue::from_static("Bearer delivery")),
        // The Git service may no longer know an earlier credential.
        delivery_authorizations: vec![
            HeaderValue::from_static("Bearer retired"),
            HeaderValue::from_static("Bearer delivery"),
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
