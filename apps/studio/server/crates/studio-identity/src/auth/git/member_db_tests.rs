//! A member's Git connection against a migrated schema and a loopback Git service: live
//! rights on every use, the push rules for people, revocation and expiry.
use super::*;
use axum::{
    body::Body,
    routing::{get, post},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::Mutex;

fn hashed(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
fn packet(value: &str) -> Vec<u8> {
    let mut result = format!("{:04x}", value.len() + 4).into_bytes();
    result.extend(value.as_bytes());
    result
}
/// One ref update that asks for Git's report, then the pack.
fn push(name: &str) -> Vec<u8> {
    let mut bytes = packet(&format!(
        "{} {} {name}\0report-status side-band-64k",
        "1".repeat(40),
        "2".repeat(40)
    ));
    bytes.extend(b"0000PACKdata");
    bytes
}
fn request(method: &str, path: &str, token: &str) -> HeaderMap {
    let mut headers = HeaderMap::from_iter([
        (
            "x-original-method".parse().unwrap(),
            method.parse().unwrap(),
        ),
        ("x-original-uri".parse().unwrap(), path.parse().unwrap()),
        (
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        ),
    ]);
    if method == "POST" {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-git-receive-pack-request"),
        );
    }
    headers
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses isolated migrated schema and a loopback Git service"]
async fn postgres_member_git_connections_follow_live_rights_and_the_push_rules()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("git_member", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let (owner, contributor, admin, reader) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for (id, name) in [(owner, "Owner"), (contributor, "Contributor"), (admin, "Admin"), (reader, "Reader")] {
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)").bind(id).bind(name).bind(format!("{id}@example.test")).execute(&pool).await?;
        }
        let org = state.authz.bootstrap_org(owner).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Member fixture','member-fixture')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)").bind(project).bind(org).bind(owner).execute(&pool).await?;
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token','member-fixture','organization',$2,$3,'Member fixture','fixture','fixture','{}','active')").bind(repository).bind(org).bind(owner).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'team/app','main')").bind(repository).bind(project).execute(&pool).await?;
        // The three tiers, granted on the project.
        for (user, tier) in [(contributor, 2), (admin, 3), (reader, 1)] {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(org).bind(user).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','manual' FROM authz_roles WHERE org_id=$2 AND tier=$5").bind(Uuid::new_v4()).bind(org).bind(project).bind(user).bind(tier as i16).execute(&pool).await?;
        }
        let token = |user: Uuid, ceiling: &'static str| {
            let pool = pool.clone();
            async move {
                let token = crate::agent_access::new_git_token().unwrap();
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO git_connections(id,actor_id,label,ceiling,issued_by,token_hash,expires_at) VALUES($1,$2,'Git on test',$3,'settings',$4,now()+interval '30 days')")
                    .bind(id).bind(user).bind(ceiling).bind(hashed(&token)).execute(&pool).await?;
                anyhow::Ok((id, token))
            }
        };
        let received = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let recorded = received.clone();
        let reads = received.clone();
        let app = Router::new()
            .route("/_auth/me", get(|headers: HeaderMap| async move {
                // Only the merger credential is the Git service's; members never reach it.
                if headers.get(header::AUTHORIZATION).is_some_and(|v| v == "Bearer merger") {
                    axum::Json(json!({"principal":"source","write":true})).into_response()
                } else {
                    StatusCode::UNAUTHORIZED.into_response()
                }
            }))
            .route("/team/app.git/info/refs", get(move |headers: HeaderMap| {
                let reads = reads.clone();
                async move {
                    let auth = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
                    reads.lock().await.push(("read".into(), auth));
                    "refs"
                }
            }))
            .route("/team/app.git/git-receive-pack", post(move |headers: HeaderMap, body: Body| {
                let recorded = recorded.clone();
                async move {
                    let _ = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
                    let auth = headers[header::AUTHORIZATION].to_str().unwrap().to_owned();
                    recorded.lock().await.push(("push".into(), auth));
                    ([(header::CONTENT_TYPE, "application/x-git-receive-pack-result")], "000eunpack ok\n0000")
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let git_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = Config {
            auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
            services: HashSet::from(["source".into(), "delivery".into(), "read".into()]),
            merge_services: HashSet::from(["source".into()]),
            merge_authorization: Some(HeaderValue::from_static("Bearer merger")),
            read_authorization: Some(HeaderValue::from_static("Bearer read")),
            member_authorization: Some(HeaderValue::from_static("Bearer member")),
            delivery_authorizations: Vec::new(),
            organization: Some(org),
        };
        let receive = "/git/team/app.git/git-receive-pack";
        let refs = "/git/team/app.git/info/refs?service=git-upload-pack";
        let text = |response: Response| async move {
            String::from_utf8_lossy(&axum::body::to_bytes(response.into_body(), 65536).await.unwrap()).into_owned()
        };

        // A Contributor reads with the read credential and pushes a branch with the member one.
        let (contributor_id, contributor_token) = token(contributor, "write").await?;
        let forwarded = authorize_request(&state, &request("GET", refs, &contributor_token), &config, None, Some("192.0.2.1")).await.map_err(|s| anyhow::anyhow!("read: {s}"))?;
        assert_eq!(forwarded[header::AUTHORIZATION], "Bearer read");
        let response = receive::receive_request(&state, &request("POST", receive, &contributor_token), Body::from(push("refs/heads/feature")), &config, None, Some("192.0.2.1")).await.map_err(|s| anyhow::anyhow!("push: {s}"))?;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = text(response).await;
        assert_eq!(received.lock().await.last().cloned(), Some(("push".into(), "Bearer member".into())));
        let audit: serde_json::Value = sqlx::query_scalar("SELECT data FROM audit_events WHERE actor_id=$1 AND action='git.push.authorized'").bind(contributor).fetch_one(&pool).await?;
        assert_eq!(audit["gitConnectionId"], json!(contributor_id));
        let used: Option<String> = sqlx::query_scalar("SELECT last_used_address FROM git_connections WHERE id=$1").bind(contributor_id).fetch_one(&pool).await?;
        assert_eq!(used.as_deref(), Some("192.0.2.1"));

        // The base branch, threads/* and tags are refused in Git's own report; nothing is forwarded.
        let pushes = received.lock().await.len();
        for (name, reason) in [("refs/heads/main", "only through a change"), ("refs/heads/threads/x", "delivery sandboxes"), ("refs/tags/v1", "branches only")] {
            let response = receive::receive_request(&state, &request("POST", receive, &contributor_token), Body::from(push(name)), &config, None, None).await.map_err(|s| anyhow::anyhow!("{name}: {s}"))?;
            let body = text(response).await;
            assert!(body.contains(&format!("ng {name} ")) && body.contains(reason), "{name}: {body}");
        }
        assert_eq!(received.lock().await.len(), pushes);

        // An Admin moves main directly, with the merger credential.
        let (_, admin_token) = token(admin, "write").await?;
        let response = receive::receive_request(&state, &request("POST", receive, &admin_token), Body::from(push("refs/heads/main")), &config, None, None).await.map_err(|s| anyhow::anyhow!("admin: {s}"))?;
        assert!(text(response).await.contains("unpack ok"));
        assert_eq!(received.lock().await.last().cloned(), Some(("push".into(), "Bearer merger".into())));

        // A Read only member clones but cannot push; nor can a read-ceiling connection.
        let (_, reader_token) = token(reader, "write").await?;
        assert!(authorize_request(&state, &request("GET", refs, &reader_token), &config, None, None).await.is_ok());
        assert_eq!(authorize_request(&state, &request("GET", "/git/team/app.git/info/refs?service=git-receive-pack", &reader_token), &config, None, None).await.err(), Some(StatusCode::FORBIDDEN));
        let (_, read_ceiling) = token(contributor, "read").await?;
        assert_eq!(receive::receive_request(&state, &request("POST", receive, &read_ceiling), Body::from(push("refs/heads/feature")), &config, None, None).await.err(), Some(StatusCode::FORBIDDEN));

        // Rights are live: removing the grant stops the next fetch.
        let (_, other) = token(contributor, "write").await?;
        sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1 AND resource_id=$2").bind(contributor).bind(project).execute(&pool).await?;
        assert_eq!(authorize_request(&state, &request("GET", refs, &other), &config, None, None).await.err(), Some(StatusCode::FORBIDDEN));

        // Revocation and expiry end the token at once, as 401, so Git asks its helper again.
        sqlx::query("UPDATE git_connections SET revoked_at=now(),token_hash=NULL WHERE id=$1").bind(contributor_id).execute(&pool).await?;
        assert_eq!(authorize_request(&state, &request("GET", refs, &contributor_token), &config, None, None).await.err(), Some(StatusCode::UNAUTHORIZED));
        sqlx::query("UPDATE git_connections SET expires_at=now()-interval '1 second' WHERE actor_id=$1").bind(admin).execute(&pool).await?;
        assert_eq!(receive::receive_request(&state, &request("POST", receive, &admin_token), Body::from(push("refs/heads/feature")), &config, None, None).await.err(), Some(StatusCode::UNAUTHORIZED));
        git_task.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_git_token_reader_names_the_projects_the_member_reads_git_in() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("git_token_reader", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let (owner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for (id, name) in [(owner, "Owner"), (reader, "Reader"), (outsider, "Outsider")] {
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)").bind(id).bind(name).bind(format!("{id}@example.test")).execute(&pool).await?;
        }
        let org = state.authz.bootstrap_org(owner).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Reader fixture','reader-fixture')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)").bind(project).bind(org).bind(owner).execute(&pool).await?;
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token','reader-fixture','organization',$2,$3,'Reader fixture','fixture','fixture','{}','active')").bind(repository).bind(org).bind(owner).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'team/app','main')").bind(repository).bind(project).execute(&pool).await?;
        for user in [reader, outsider] {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(org).bind(user).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','manual' FROM authz_roles WHERE org_id=$2 AND tier=1").bind(Uuid::new_v4()).bind(org).bind(project).bind(reader).execute(&pool).await?;
        let token = |user: Uuid| {
            let pool = pool.clone();
            async move {
                let token = crate::agent_access::new_git_token().unwrap();
                sqlx::query("INSERT INTO git_connections(id,actor_id,label,ceiling,issued_by,token_hash,expires_at) VALUES($1,$2,'Git on test','read','settings',$3,now()+interval '30 days')")
                    .bind(Uuid::new_v4()).bind(user).bind(hashed(&token)).execute(&pool).await?;
                anyhow::Ok(token)
            }
        };
        let basic = |token: &str| {
            HeaderMap::from_iter([(
                header::AUTHORIZATION,
                format!("Basic {}", STANDARD.encode(format!("hamster-oss:{token}"))).parse().unwrap(),
            )])
        };
        let reader_token = token(reader).await?;
        // A member with Read Git gets the project, by HTTP Basic as the kit sends it.
        let (user, projects) = git_token_reader(&state, &basic(&reader_token), None, "team/app").await.unwrap();
        assert_eq!((user, projects), (reader, vec![(org, project)]));
        // Another repository connects no project the member reads.
        assert_eq!(git_token_reader(&state, &basic(&reader_token), None, "team/other").await.unwrap().1, vec![]);
        // A member without Read Git on the project gets none.
        let outsider_token = token(outsider).await?;
        assert_eq!(git_token_reader(&state, &basic(&outsider_token), None, "team/app").await.unwrap().1, vec![]);
        // No token, another credential or a revoked token is refused as unauthorized.
        assert_eq!(git_token_reader(&state, &HeaderMap::new(), None, "team/app").await.err(), Some(StatusCode::UNAUTHORIZED));
        let other = HeaderMap::from_iter([(header::AUTHORIZATION, "Bearer sb_other".parse().unwrap())]);
        assert_eq!(git_token_reader(&state, &other, None, "team/app").await.err(), Some(StatusCode::UNAUTHORIZED));
        sqlx::query("UPDATE git_connections SET revoked_at=now(),token_hash=NULL WHERE actor_id=$1").bind(reader).execute(&pool).await?;
        assert_eq!(git_token_reader(&state, &basic(&reader_token), None, "team/app").await.err(), Some(StatusCode::UNAUTHORIZED));
        Ok(())
    })
    .await
}
