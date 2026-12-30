use super::*;

fn packet(value: &str) -> Vec<u8> {
    let mut result = format!("{:04x}", value.len() + 4).into_bytes();
    result.extend(value.as_bytes());
    result
}
fn update(name: &str) -> Vec<u8> {
    packet(&format!("{} {} {name}", "1".repeat(40), "2".repeat(40)))
}

#[test]
fn every_command_is_checked_and_original_wire_bytes_are_preserved() {
    let mut bytes = update("refs/heads/feature");
    bytes.extend(update("refs/heads/main"));
    bytes.extend(b"0000PACKtail");
    for split in 1..bytes.len() {
        let mut commands = Commands::default();
        let mut carry = None;
        for chunk in bytes.chunks(split) {
            if carry.is_some() {
                break;
            }
            carry = commands.feed(Bytes::copy_from_slice(chunk)).unwrap();
        }
        assert!(commands.refs.contains("refs/heads/main"));
        assert_eq!(commands.refs.len(), 2);
        assert_eq!(&commands.bytes[..], &bytes[..bytes.len() - 8]);
    }
}

#[test]
fn malformed_and_ambiguous_commands_fail_closed() {
    for value in ["push-cert", "shallow not-an-id", "not an update", "0001"] {
        let bytes = if value.starts_with('0') {
            value.as_bytes().to_vec()
        } else {
            packet(value)
        };
        assert!(
            Commands::default().feed(Bytes::from(bytes)).is_err(),
            "{value}"
        );
    }
    let mut duplicate = update("refs/heads/main");
    duplicate.extend(update("refs/heads/main"));
    assert!(Commands::default().feed(Bytes::from(duplicate)).is_err());
}

#[tokio::test]
async fn prelude_returns_without_reading_or_buffering_the_pack() {
    let mut prefix = packet(&format!("shallow {}", "3".repeat(40)));
    prefix.extend(update("refs/heads/feature"));
    prefix.extend(b"0000");
    let input = stream::iter([Ok::<_, std::io::Error>(Bytes::from(prefix.clone()))])
        .chain(stream::pending());
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        read_commands(Body::from_stream(input)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        result.refs,
        HashSet::from(["refs/heads/feature".to_owned()])
    );
    assert_eq!(&result.bytes[..], &prefix);
    assert!(result.carry.is_empty());
}

fn request_headers(path: &str, credential: &str) -> HeaderMap {
    HeaderMap::from_iter([
        (
            "x-original-method".parse().unwrap(),
            HeaderValue::from_static("POST"),
        ),
        ("x-original-uri".parse().unwrap(), path.parse().unwrap()),
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-git-receive-pack-request"),
        ),
        (
            header::AUTHORIZATION,
            format!("Bearer {credential}").parse().unwrap(),
        ),
        (
            header::COOKIE,
            HeaderValue::from_static("human-cookie=never-delegate"),
        ),
    ])
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses isolated migrated schema and loopback Git/identity services"]
async fn postgres_receive_enforces_live_merge_grants_before_forwarding_any_ref()
-> anyhow::Result<()> {
    use axum::{
        Json,
        routing::{get, post},
    };
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Mutex;
    studio_db::test_util::isolated("git_receive", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let owner = Uuid::new_v4();
        let user = Uuid::new_v4();
        for (id, name, email) in [(owner,"Owner","owner@example.test"),(user,"Member","member@example.test")] {
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)").bind(id).bind(name).bind(email).execute(&pool).await?;
        }
        let org = state.authz.bootstrap_org(owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,'https://identity.example.test','member')").bind(Uuid::new_v4()).bind(user).execute(&pool).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Receive fixture','receive-fixture')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)").bind(project).bind(org).bind(owner).execute(&pool).await?;
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token','receive-fixture','organization',$2,$3,'Receive fixture','fixture','fixture','{}','active')").bind(repository).bind(org).bind(owner).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'team/app','main')").bind(repository).bind(project).execute(&pool).await?;
        let writer = Uuid::new_v4();
        let merger = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$3,'Fixture Git writer',ARRAY['git_read','git_write']),($2,$3,'Fixture Git admin',ARRAY['git_merge','manage_access'])").bind(writer).bind(merger).bind(org).execute(&pool).await?;
        let received = Arc::new(Mutex::new(Vec::<(HeaderMap, Vec<u8>)>::new()));
        let recorded = received.clone();
        let app = Router::new()
            .route("/_auth/me", get(|headers: HeaderMap| async move {
                let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
                match token {
                    "Bearer member" => Json(json!({"principal":"member@example.test","write":true})).into_response(),
                    "Bearer merger" => Json(json!({"principal":"source-merge","write":true})).into_response(),
                    "Bearer worker" => Json(json!({"principal":"source-sync","write":true})).into_response(),
                    _ => StatusCode::UNAUTHORIZED.into_response(),
                }
            }))
            .route("/team/{repository}/git-receive-pack", post(move |headers: HeaderMap, body: Body| {
                let recorded = recorded.clone();
                async move {
                    let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024).await.unwrap();
                    recorded.lock().await.push((headers, bytes.to_vec()));
                    ([(header::CONTENT_TYPE,"application/x-git-receive-pack-result")],"000eunpack ok\n0000")
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let git_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let identity_app = Router::new().route("/v2/users/member", get(|| async { Json(json!({"user":{"userId":"member","state":"USER_STATE_ACTIVE","human":{"email":{"email":"member@example.test","isVerified":true}}}})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let identity_address = listener.local_addr()?;
        let identity_task = tokio::spawn(async move { axum::serve(listener, identity_app).await.unwrap() });
        let mut credential = tempfile::NamedTempFile::new()?;
        use std::io::Write;
        writeln!(credential,"fixture-identity-service-token")?;
        let identity = ZitadelClient::new(crate::auth::identity::IdentityConfig {
            api_url: format!("http://{identity_address}"), issuer:"https://identity.example.test".into(),
            service_token_file:credential.path().into(), service_key_file:None, client_id:"fixture".into(),
            client_secret_file:None, org_id:"fixture".into(), project_id:"fixture".into(), hosted:false,
            bootstrap_subject:None, setup_token_file:None,
        })?;
        let config = Config {
            auth_url:auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
            services:HashSet::from(["source-sync".into(),"source-merge".into()]),
            merge_services:HashSet::from(["source-merge".into()]),
            merge_authorization:Some(HeaderValue::from_static("Bearer merger")), read_authorization:None, member_authorization:None, delivery_authorizations:Vec::new(), organization:Some(org),
        };
        let headers = request_headers("/git/team/app.git/git-receive-pack", "member");
        let mut branch = update("refs/heads/feature"); branch.extend(b"0000PACK"); branch.extend(vec![42; 4*1024*1024]);
        assert_eq!(receive_request(&state,&headers,Body::from(branch.clone()),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"membership alone does not allow a push");
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','manual')").bind(Uuid::new_v4()).bind(org).bind(project).bind(user).bind(writer).execute(&pool).await?;
        let response = receive_request(&state,&headers,Body::from(branch.clone()),&config,Some(&identity),None).await.map_err(|status| anyhow::anyhow!("receive failed: {status}"))?;
        assert_eq!(response.status(),StatusCode::OK);
        let _ = axum::body::to_bytes(response.into_body(),1024).await?;
        let calls = received.lock().await;
        assert_eq!(calls.len(),1); assert_eq!(calls[0].1,branch);
        assert_eq!(calls[0].0[header::AUTHORIZATION],"Bearer member");
        drop(calls);
        let mut mixed = update("refs/heads/feature"); mixed.extend(update("refs/heads/main")); mixed.extend(b"0000PACKtail");
        assert_eq!(receive_request(&state,&headers,Body::from(mixed.clone()),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"main in any position needs an Admin before forwarding");
        assert_eq!(received.lock().await.len(),1);
        let merge_grant = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','manual')").bind(merge_grant).bind(org).bind(project).bind(user).bind(merger).execute(&pool).await?;
        let response = receive_request(&state,&headers,Body::from(mixed.clone()),&config,Some(&identity),None).await.map_err(|status| anyhow::anyhow!("receive failed: {status}"))?;
        let _ = axum::body::to_bytes(response.into_body(),1024).await?;
        let calls = received.lock().await;
        assert_eq!(calls.len(),2); assert_eq!(calls[1].1,mixed);
        assert_eq!(calls[1].0[header::AUTHORIZATION],"Bearer merger");
        assert!(!calls[1].0.contains_key(header::COOKIE));
        drop(calls);
        let mut delete = packet(&format!("{} {} refs/heads/main", "1".repeat(40), "0".repeat(40))); delete.extend(b"0000");
        assert_eq!(receive_request(&state,&headers,Body::from(delete.clone()),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"Merge Git never deletes the base branch");
        assert_eq!(receive_request(&state,&request_headers("/team/app.git/git-receive-pack","merger"),Body::from(delete),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"nor does the merger service");
        assert_eq!(received.lock().await.len(),2,"a base-branch delete is never forwarded");
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(merge_grant).execute(&pool).await?;
        assert_eq!(receive_request(&state,&headers,Body::from(mixed.clone()),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"revocation applies to the next direct push");
        assert_eq!(receive_request(&state,&request_headers("/team/app.git/git-receive-pack","worker"),Body::from(mixed.clone()),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"service write does not imply main permission");
        assert_eq!(received.lock().await.len(),2);
        let response = receive_request(&state,&request_headers("/team/app.git/git-receive-pack","merger"),Body::from(mixed),&config,Some(&identity),None).await.map_err(|status| anyhow::anyhow!("receive failed: {status}"))?;
        let _ = axum::body::to_bytes(response.into_body(),1024).await?;
        assert_eq!(received.lock().await.len(),3);
        let audits:i64=sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE actor_id=$1 AND action='git.push.authorized' AND data->>'outcome'='authorized_attempt'").bind(user).fetch_one(&pool).await?;
        assert_eq!(audits,2,"human attribution is retained independently of the host merger principal");
        let response = receive_request(&state,&headers,Body::from("0000"),&config,Some(&identity),None).await.map_err(|status| anyhow::anyhow!("probe failed: {status}"))?;
        let _ = axum::body::to_bytes(response.into_body(),1024).await?;
        let calls = received.lock().await;
        assert_eq!(calls.len(),4); assert_eq!(calls[3].1,b"0000");
        assert_eq!(calls[3].0[header::AUTHORIZATION],"Bearer member","empty probe uses original write credential");
        drop(calls);
        let audits:i64=sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE actor_id=$1 AND action='git.push.authorized'").bind(user).fetch_one(&pool).await?;
        assert_eq!(audits,2,"empty authentication probes are not push attempts");
        // Merge Git guards the repository's own base branch, not a branch named main.
        sqlx::query("UPDATE our_git_repositories SET base_branch='trunk' WHERE id=$1").bind(repository).execute(&pool).await?;
        let mut trunk = update("refs/heads/trunk"); trunk.extend(b"0000PACK");
        assert_eq!(receive_request(&state,&headers,Body::from(trunk),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"the base branch needs an Admin");
        let mut delete = packet(&format!("{} {} refs/heads/trunk", "1".repeat(40), "0".repeat(40))); delete.extend(b"0000");
        assert_eq!(receive_request(&state,&request_headers("/team/app.git/git-receive-pack","merger"),Body::from(delete),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"and is never deleted");
        assert_eq!(received.lock().await.len(),4);
        let mut main = update("refs/heads/main"); main.extend(b"0000PACK");
        let response = receive_request(&state,&headers,Body::from(main.clone()),&config,Some(&identity),None).await.map_err(|status| anyhow::anyhow!("receive failed: {status}"))?;
        let _ = axum::body::to_bytes(response.into_body(),1024).await?;
        let calls = received.lock().await;
        assert_eq!(calls.len(),5); assert_eq!(calls[4].1,main);
        assert_eq!(calls[4].0[header::AUTHORIZATION],"Bearer member","another branch named main is an ordinary branch");
        drop(calls);
        // A repository Studio never enrolled has no recorded base branch; its main is
        // still never deleted through Merge Git, while its other branches are the
        // service's to move under its host authority.
        let unenrolled = |credential| request_headers("/team/other.git/git-receive-pack", credential);
        let mut delete = packet(&format!("{} {} refs/heads/main", "1".repeat(40), "0".repeat(40))); delete.extend(b"0000");
        for service in ["worker","merger"] {
            assert_eq!(receive_request(&state,&unenrolled(service),Body::from(delete.clone()),&config,Some(&identity),None).await.err(),Some(StatusCode::FORBIDDEN),"an unenrolled repository's main is never deleted");
        }
        assert_eq!(received.lock().await.len(),5);
        let mut feature = packet(&format!("{} {} refs/heads/feature", "1".repeat(40), "0".repeat(40))); feature.extend(b"0000");
        let response = receive_request(&state,&unenrolled("worker"),Body::from(feature.clone()),&config,Some(&identity),None).await.map_err(|status| anyhow::anyhow!("receive failed: {status}"))?;
        let _ = axum::body::to_bytes(response.into_body(),1024).await?;
        let calls = received.lock().await;
        assert_eq!(calls.len(),6); assert_eq!(calls[5].1,feature);
        assert_eq!(calls[5].0[header::AUTHORIZATION],"Bearer worker");
        drop(calls);
        git_task.abort(); identity_task.abort(); Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses isolated migrated schema"]
async fn postgres_every_push_gives_the_repository_a_new_rising_version() -> anyhow::Result<()> {
    studio_db::test_util::isolated("git_refs_version", |pool| async move {
        let version = |name: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COALESCE((SELECT version FROM source_repository_refs WHERE full_name=$1),0)",
                )
                .bind(name)
                .fetch_one(&pool)
                .await
            }
        };
        assert_eq!(version("team/app").await?, 0);
        bump_refs(&pool, "team/app").await;
        let first = version("team/app").await?;
        bump_refs(&pool, "team/app").await;
        let second = version("team/app").await?;
        assert!(first > 0 && second > first);
        // Another repository has its own version, and a deleted row never reuses a number.
        assert_eq!(version("team/other").await?, 0);
        sqlx::query("DELETE FROM source_repository_refs").execute(&pool).await?;
        bump_refs(&pool, "team/app").await;
        assert!(version("team/app").await? > second);
        Ok(())
    })
    .await
}

#[test]
fn receive_route_rejects_alternate_operations_and_encoded_bodies() {
    for path in [
        "/git/team/app.git/git-receive-pack",
        "/team/app.git/git-receive-pack",
    ] {
        let headers = normalized_headers(&request_headers(path, "member")).unwrap();
        assert!(receive_target(&headers).is_ok());
    }
    for path in [
        "/git/team/app/api/ops/follow",
        "/git/team/app/api/git-receive-pack",
        "/git/team/app.git/git-receive-pack?x=1",
        "/git/team/app.git/git-receive-pack/",
    ] {
        assert!(
            receive_target(&request_headers(path, "member")).is_err(),
            "{path}"
        );
    }
    let mut compressed = request_headers("/git/team/app.git/git-receive-pack", "member");
    compressed.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    assert!(receive_target(&compressed).is_err());
}

#[test]
fn prelude_has_a_fixed_memory_bound() {
    let mut commands = Commands::default();
    for index in 0..MAX_COMMANDS + 1 {
        let bytes = packet(&format!(
            "{} {} refs/heads/{index}",
            "1".repeat(40),
            "2".repeat(40)
        ));
        let result = commands.feed(Bytes::from(bytes));
        if index == MAX_COMMANDS {
            assert_eq!(result, Err(StatusCode::BAD_REQUEST));
        } else {
            assert!(result.is_ok());
        }
    }
    assert!(commands.bytes.len() <= MAX_PRELUDE);
    assert!(
        Commands::default()
            .feed(Bytes::from_static(b"ffff"))
            .is_err()
    );
}

#[tokio::test]
async fn invalid_server_merger_credential_does_not_reject_the_users_credential() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/_auth/me",
        axum::routing::get(|| async { StatusCode::UNAUTHORIZED }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = Config {
        auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
        services: HashSet::new(),
        merge_services: HashSet::from(["source-merge".into()]),
        merge_authorization: Some(HeaderValue::from_static("Bearer invalid-server-token")),
        read_authorization: None,
        member_authorization: None,
        delivery_authorizations: Vec::new(),
        organization: None,
    };
    assert_eq!(
        merger_authorization(&transport().unwrap(), &config).await,
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    task.abort();
}

#[tokio::test]
async fn empty_rpc_probe_preserves_bytes_without_requesting_merge_authority() {
    let probe = read_commands(Body::from("0000")).await.unwrap();
    assert_eq!(&probe.bytes[..], b"0000");
    assert!(probe.refs.is_empty());
    assert!(probe.updates.is_empty());
    assert!(probe.carry.is_empty());
    assert!(
        read_commands(Body::from("0000hidden-command"))
            .await
            .is_err()
    );
}

/// A Git service that answers `head` as soon as it has the request head. With
/// `reads`, it then reads the upload to its end and finishes its answer.
async fn early_answer(head: &'static str, reads: bool) -> (Config, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut buffer = [0u8; 4096];
        while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut buffer).await.unwrap();
            seen.extend_from_slice(&buffer[..read]);
        }
        socket.write_all(head.as_bytes()).await.unwrap();
        if !reads {
            // Keep the connection open and read nothing more.
            std::future::pending::<()>().await;
        }
        while !seen.ends_with(b"0\r\n\r\n") {
            let read = socket.read(&mut buffer).await.unwrap();
            seen.extend_from_slice(&buffer[..read]);
        }
        socket.write_all(b"2\r\nok\r\n0\r\n\r\n").await.unwrap();
    });
    let config = Config {
        auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
        services: HashSet::new(),
        merge_services: HashSet::new(),
        merge_authorization: None,
        read_authorization: None,
        member_authorization: None,
        delivery_authorizations: Vec::new(),
        organization: None,
    };
    (config, task)
}

/// A push whose upload stays open until the returned sender is dropped.
fn open_upload() -> (
    Prelude,
    futures::channel::mpsc::UnboundedSender<Result<Bytes, std::io::Error>>,
) {
    let (upload, rest) = futures::channel::mpsc::unbounded();
    let prelude = Prelude {
        bytes: Bytes::from_static(b"0000"),
        carry: Bytes::new(),
        stream: Body::from_stream(rest).into_data_stream(),
        refs: HashSet::new(),
        updates: Vec::new(),
        capabilities: Vec::new(),
    };
    (prelude, upload)
}

#[tokio::test]
async fn an_accepting_answer_waits_until_the_upload_is_forwarded() {
    let (config, service) = early_answer(
        "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n",
        true,
    )
    .await;
    let (prelude, upload) = open_upload();
    let headers = HeaderMap::new();
    let forwarding = forward(&headers, &config, "team/app", prelude, None);
    tokio::pin!(forwarding);
    upload
        .unbounded_send(Ok(Bytes::from_static(b"PACK")))
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut forwarding)
            .await
            .is_err(),
        "the answer started, but the upload has not ended"
    );
    drop(upload);
    let response = tokio::time::timeout(Duration::from_secs(5), forwarding)
        .await
        .expect("the answer follows the end of the upload")
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 64)
        .await
        .unwrap();
    assert_eq!(&body[..], b"ok");
    service.abort();
}

#[tokio::test]
async fn a_refusal_returns_at_once_when_the_git_service_reads_no_more() {
    let (config, service) = early_answer(
        "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n",
        false,
    )
    .await;
    let (prelude, upload) = open_upload();
    let headers = HeaderMap::new();
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        forward(&headers, &config, "team/app", prelude, None),
    )
    .await
    .expect("a refusal does not wait for the upload")
    .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    drop(upload);
    service.abort();
}

#[test]
fn a_refused_push_is_reported_per_ref_in_the_bands_git_asked_for() {
    let prelude = |capabilities: &[&str]| Prelude {
        bytes: Bytes::new(),
        carry: Bytes::new(),
        stream: Body::empty().into_data_stream(),
        refs: HashSet::from(["refs/heads/main".to_owned()]),
        updates: vec![
            serde_json::json!({"ref":"refs/heads/main","old":"1","new":"2"}),
            serde_json::json!({"ref":"refs/heads/feature","old":"1","new":"2"}),
        ],
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
    };
    assert_eq!(report(&prelude(&["ofs-delta"]), BASE_REFUSAL), None);
    let plain = report(&prelude(&["report-status"]), "no").unwrap();
    assert_eq!(
        plain,
        [
            packet("unpack ok\n"),
            packet("ng refs/heads/main no\n"),
            packet("ng refs/heads/feature no\n"),
            b"0000".to_vec(),
        ]
        .concat()
    );
    let banded = report(&prelude(&["report-status", "side-band-64k"]), "no").unwrap();
    let mut expected = b"0008\x02no\n".to_vec();
    expected.extend(format!("{:04x}\x01", plain.len() + 5).as_bytes());
    expected.extend(&plain);
    expected.extend(b"0000");
    assert_eq!(banded, expected);
}

#[test]
fn people_push_branches_but_not_threads_tags_or_other_refs() {
    let refusal = |name: &str| {
        person_refusal(&Prelude {
            bytes: Bytes::new(),
            carry: Bytes::new(),
            stream: Body::empty().into_data_stream(),
            refs: HashSet::new(),
            updates: vec![serde_json::json!({"ref":name})],
            capabilities: Vec::new(),
        })
    };
    assert_eq!(refusal("refs/heads/feature/x"), None);
    assert_eq!(refusal("refs/heads/threads"), None);
    assert_eq!(refusal("refs/heads/threads/abc"), Some(THREADS_REFUSAL));
    assert_eq!(refusal("refs/tags/v1"), Some(REF_REFUSAL));
    assert_eq!(refusal("refs/notes/commits"), Some(REF_REFUSAL));
}

#[test]
fn the_first_command_records_what_the_client_asked_for() {
    let mut bytes = packet(&format!(
        "{} {} refs/heads/feature\0report-status side-band-64k agent=git/2",
        "1".repeat(40),
        "2".repeat(40)
    ));
    bytes.extend(b"0000PACK");
    let mut commands = Commands::default();
    assert!(commands.feed(Bytes::from(bytes)).unwrap().is_some());
    assert_eq!(
        commands.capabilities,
        ["report-status", "side-band-64k", "agent=git/2"]
    );
}
