//! Thread attachments end to end through Studio's HTTP surface, Postgres and the object
//! store; the agent harness is the in-memory fake, which records every request body.

use crate::AppState;
use crate::config::Config;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nopening-image";
const PDF: &[u8] = b"%PDF-1.7\nthe falcon lands at noon";

struct Client {
    app: Router,
    cookie: String,
}

impl Client {
    async fn send(
        &self,
        method: &str,
        uri: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> anyhow::Result<(StatusCode, HeaderMap, Vec<u8>)> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("Origin", "http://localhost")
            .header("Cookie", &self.cookie);
        if method != "GET" {
            request = request
                .header("X-Studio-CSRF", "synthetic-csrf")
                .header("Content-Type", content_type);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body))?)
            .await?;
        let (status, headers) = (response.status(), response.headers().clone());
        let body = axum::body::to_bytes(response.into_body(), 4 << 20).await?;
        Ok((status, headers, body.to_vec()))
    }
    async fn json(
        &self,
        method: &str,
        uri: &str,
        body: Value,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let (status, _, bytes) = self
            .send(
                method,
                uri,
                "application/json",
                body.to_string().into_bytes(),
            )
            .await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }
    async fn upload(
        &self,
        target: &str,
        name: &str,
        bytes: &[u8],
    ) -> anyhow::Result<(StatusCode, Value)> {
        let (status, _, body) = self
            .send(
                "POST",
                &format!("/api/v1/attachments?{target}&name={name}"),
                "application/octet-stream",
                bytes.to_vec(),
            )
            .await?;
        Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }
    async fn message(
        &self,
        pool: &sqlx::PgPool,
        thread: Uuid,
        operation: &str,
        payload: Value,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
        self.json(
            "POST",
            &format!("/api/v1/threads/{thread}/commands"),
            json!({"operationId":operation,"expectedVersion":version,"action":"message","payload":payload}),
        )
        .await
    }
}

async fn session(
    pool: &sqlx::PgPool,
    app: &Router,
    user: Uuid,
    token: &str,
) -> anyhow::Result<Client> {
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(user).bind(hex::encode(Sha256::digest(token.as_bytes())))
        .execute(pool).await?;
    let name = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    Ok(Client {
        app: app.clone(),
        cookie: format!("{}={token}", &name[..name.len() - 52]),
    })
}

fn id(value: &Value) -> Uuid {
    value["id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint; mocked harness; no model calls"]
async fn postgres_attachments_upload_link_render_and_reach_the_agent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("thread_attachments", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let (owner, outsider) = (Uuid::new_v4(), Uuid::new_v4());
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "attachments-smoke".into(),
                smoke_token: Some("synthetic-isolated-token".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
                design_index_organizations: vec![],
            }),
        };
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A'),($2,'Person B')")
            .bind(owner).bind(outsider).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(outsider).execute(&mut *tx).await?;
        state.authz.grant_invited_member_in_tx(&mut tx, org, outsider).await?;
        tx.commit().await?;
        let harness = Harness::default();
        let (runtime, _server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let app = crate::router(state.clone());
        let a = session(&pool, &app, owner, &"a".repeat(43)).await?;
        let b = session(&pool, &app, outsider, &"b".repeat(43)).await?;

        // On the new-thread page a file is uploaded to the organization, unsent.
        let (status, image) = a.upload(&format!("orgId={org}"), "shot.png", PNG).await?;
        assert_eq!(status, StatusCode::OK, "{image}");
        assert_eq!(image["mediaType"], "image/png");
        let (status, _, bytes) = a.send("GET", &format!("/api/v1/attachments/{}", id(&image)), "", vec![]).await?;
        assert_eq!((status, bytes.as_slice()), (StatusCode::OK, PNG), "the uploader reads a draft");
        let (status, _, _) = b.send("GET", &format!("/api/v1/attachments/{}", id(&image)), "", vec![]).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "a draft is the uploader's alone");
        let (status, _) = a.upload(&format!("orgId={org}"), "a.zip", b"PK\x03\x04\0\0").await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "unsupported types are refused");
        let (status, _) = a.upload(&format!("orgId={org}"), "big.txt", &vec![b'a'; (1 << 20) + 1]).await?;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

        // Another member's pending file cannot ride on this thread's creation.
        let foreign = Uuid::new_v4();
        sqlx::query("INSERT INTO workspace_attachments(id,org_id,uploader_id,name,media_type,size,object) VALUES($1,$2,$3,'b.png','image/png',1,'{}')")
            .bind(foreign).bind(org).bind(outsider).execute(&pool).await?;
        let create = |ids: Vec<Uuid>| json!({"orgId":org,"idea":"What does this screenshot show?","operationId":Uuid::new_v4().to_string(),"attachmentIds":ids});
        let (status, refused) = a.json("POST", "/api/v1/threads", create(vec![id(&image), foreign])).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        // Creating the thread links the file to its opening message.
        let (status, thread) = a.json("POST", "/api/v1/threads", create(vec![id(&image)])).await?;
        assert_eq!(status, StatusCode::OK, "{thread}");
        let thread_id = id(&thread);
        assert_eq!(thread["messages"][0]["attachments"][0]["id"], image["id"], "{thread}");
        let (status, _) = a.json("POST", "/api/v1/threads", create(vec![id(&image)])).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "a linked file cannot be linked again");

        // Thread uploads need comment access to the thread.
        let thread_target = format!("threadId={thread_id}");
        let (status, _) = b.upload(&thread_target, "x.pdf", PDF).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (_, pdf) = a.upload(&thread_target, "brief.pdf", PDF).await?;
        let (_, notes) = a.upload(&thread_target, "notes.md", b"kestrel\nsecond line").await?;
        assert_eq!(notes["mediaType"], "text/markdown");

        // Ids that are not this uploader's unsent files are refused.
        let (status, _) = a.message(&pool, thread_id, "m-foreign", json!({"text":"Look","attachmentIds":[foreign]})).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let nine: Vec<Uuid> = (0..9).map(|_| Uuid::new_v4()).collect();
        let (status, _) = a.message(&pool, thread_id, "m-nine", json!({"text":"Look","attachmentIds":nine})).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // The first message carries the opening files, then its own, to the agent.
        let payload = json!({"text":"What do these show?","attachmentIds":[id(&pdf),id(&notes)]});
        let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
            .bind(thread_id).fetch_one(&pool).await?;
        let command = |payload: Value| json!({"operationId":"m-1","expectedVersion":version,"action":"message","payload":payload});
        let commands = format!("/api/v1/threads/{thread_id}/commands");
        let (status, view) = a.json("POST", &commands, command(payload.clone())).await?;
        assert_eq!(status, StatusCode::OK, "{view}");
        let body = harness.messages.lock().unwrap().last().cloned().unwrap();
        let parts = body["message"].as_array().expect("files make message parts");
        assert_eq!(parts[0], json!({"type":"text","text":"What do these show?"}));
        assert_eq!(parts[2]["mediaType"], "image/png");
        assert_eq!(parts[2]["filename"], "shot.png");
        assert_eq!(parts[3]["mediaType"], "application/pdf");
        assert_eq!(parts[4]["text"], "[file: notes.md]\nkestrel\nsecond line\n[/file]");
        let sent = view["messages"].as_array().unwrap().last().cloned().unwrap();
        assert_eq!(sent["attachments"].as_array().unwrap().len(), 2, "{sent}");
        // A sent file is readable by thread readers; images inline, others download.
        let (status, headers, _) = a.send("GET", &format!("/api/v1/attachments/{}", id(&image)), "", vec![]).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-disposition"], "inline");
        let (_, headers, _) = a.send("GET", &format!("/api/v1/attachments/{}", id(&pdf)), "", vec![]).await?;
        assert_eq!(headers["content-type"], "application/pdf");
        assert_eq!(headers["content-disposition"], "attachment; filename*=UTF-8''brief.pdf");
        let (status, _, _) = b.send("GET", &format!("/api/v1/attachments/{}", id(&pdf)), "", vec![]).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "a member who can't read the thread can't read its files");

        // A replay is idempotent; the same operation with other files is a conflict.
        let delivered = harness.messages.lock().unwrap().len();
        let (status, _) = a.json("POST", &commands, command(payload)).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(harness.messages.lock().unwrap().len(), delivered);
        let (status, _) = a.json("POST", &commands, command(json!({"text":"What do these show?","attachmentIds":[id(&pdf)]}))).await?;
        assert_eq!(status, StatusCode::CONFLICT);

        // Once delivered, the opening files stay out; a text message is plain text again.
        let (status, _) = a.message(&pool, thread_id, "m-2", json!({"text":"Thanks"})).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(harness.messages.lock().unwrap().last().unwrap()["message"], "Thanks");

        // A message can be files only, and files total at most 1 MiB.
        let (_, only) = a.upload(&thread_target, "only.pdf", PDF).await?;
        let (status, view) = a.message(&pool, thread_id, "m-3", json!({"text":"","attachmentIds":[id(&only)]})).await?;
        assert_eq!(status, StatusCode::OK, "{view}");
        let body = harness.messages.lock().unwrap().last().cloned().unwrap();
        assert_eq!(body["message"][0]["type"], "file", "no empty text part");
        let half = vec![b'a'; 600 * 1024];
        let (_, one) = a.upload(&thread_target, "one.txt", &half).await?;
        let (_, two) = a.upload(&thread_target, "two.txt", &half).await?;
        let (status, refused) = a.message(&pool, thread_id, "m-4", json!({"text":"Big","attachmentIds":[id(&one),id(&two)]})).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        let unlinked: Option<Uuid> = sqlx::query_scalar("SELECT message_id FROM workspace_attachments WHERE id=$1")
            .bind(id(&one)).fetch_one(&pool).await?;
        assert!(unlinked.is_none(), "a refused send links nothing");

        // Undelivered opening files count toward the first message's 1 MiB.
        let (_, big_opening) = a.upload(&format!("orgId={org}"), "opening.txt", &half).await?;
        let (status, second) = a.json("POST", "/api/v1/threads", create(vec![id(&big_opening)])).await?;
        assert_eq!(status, StatusCode::OK, "{second}");
        let second_id = id(&second);
        let (_, follow) = a.upload(&format!("threadId={second_id}"), "follow.txt", &half).await?;
        let (status, refused) = a.message(&pool, second_id, "m-5", json!({"text":"And this","attachmentIds":[id(&follow)]})).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert!(refused["error"].as_str().unwrap().contains("opening files"), "{refused}");
        Ok(())
    })
    .await
}
