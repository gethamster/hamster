use super::*;
use crate::backend::{Backend, Organization, Target, User};
use async_trait::async_trait;
use axum::{
    body::{Body, to_bytes},
    http::{Request, Response, StatusCode},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) struct Fixture {
    _identity_files: tempfile::TempDir,
    pub app: App,
    pub backend: Arc<Fake>,
    pub actor: Uuid,
    pub org: Uuid,
    pub conversation: Uuid,
    pub sandbox: Uuid,
    pub thread: Uuid,
    pub cookie: String,
}
pub(crate) struct Fake {
    actor: Mutex<Uuid>,
    org: Uuid,
    conversation: Uuid,
    sandbox: Uuid,
    thread: Uuid,
    /// Resolve answers `ready: false` this many more times.
    pub waking: AtomicU32,
    /// Serve `APP` instead of echoing the path, for the browser proof.
    pub app: AtomicBool,
    /// How long each authorize takes, as a real Studio round trip does.
    pub authorize_delay: Mutex<std::time::Duration>,
    pub authorized: AtomicBool,
    pub active: AtomicBool,
    pub stalled: AtomicBool,
    pub stalled_headers: AtomicBool,
    pub inspected: AtomicBool,
    pub calls: Mutex<Vec<Target>>,
    pub owner: Mutex<Option<backend::OwnerBinding>>,
}
#[async_trait]
impl Backend for Fake {
    async fn session(&self, _tenant: &config::Tenant, cookie: &str) -> Result<User> {
        if !self.active.load(Ordering::SeqCst) || !cookie.ends_with(&"a".repeat(43)) {
            return Err(Error::denied());
        }
        Ok(User {
            id: *self.actor.lock().expect("fixture lock"),
            name: "Owner".into(),
            csrf: "c".repeat(43),
            organizations: vec![Organization {
                id: self.org,
                name: "Tenant".into(),
            }],
        })
    }
    async fn conversations(&self, _: &config::Tenant, _: &str, org: Uuid) -> Result<Value> {
        if org != self.org {
            return Err(Error::denied());
        }
        Ok(json!([{ "id":self.conversation,"name":"System work"}]))
    }
    async fn resolve(
        &self,
        _: &config::Tenant,
        actor: Uuid,
        thread: Uuid,
        port: u16,
    ) -> Result<backend::Resolved> {
        if actor != *self.actor.lock().expect("fixture lock")
            || thread != self.thread
            || port != 8080
        {
            return Err(Error::denied());
        }
        let waking = self
            .waking
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        Ok(backend::Resolved {
            organization: self.org,
            conversation: self.conversation,
            sandbox: "system-work".into(),
            ready: !waking,
        })
    }
    async fn conversation(&self, _: &config::Tenant, _: &str, id: Uuid) -> Result<Uuid> {
        if id != self.conversation {
            return Err(Error::denied());
        }
        Ok(self.org)
    }
    async fn authorize(
        &self,
        _: &config::Tenant,
        target: &Target,
    ) -> Result<Option<backend::OwnerBinding>> {
        let delay = *self.authorize_delay.lock().expect("fixture lock");
        tokio::time::sleep(delay).await;
        self.calls
            .lock()
            .expect("fixture lock")
            .push(target.clone());
        if !self.authorized.load(Ordering::SeqCst)
            || target.actor != *self.actor.lock().expect("fixture lock")
            || target.organization != self.org
            || target.conversation != self.conversation
            || target.sandbox != "system-work"
        {
            return Err(Error::denied());
        }
        Ok(self.owner.lock().expect("owner lock").clone())
    }
    async fn inspect(&self, _: &config::Tenant, _: &Target) -> Result<Uuid> {
        self.inspected.store(true, Ordering::SeqCst);
        Ok(self.sandbox)
    }
    async fn forward(
        &self,
        _: &config::Tenant,
        target: &Target,
        id: Uuid,
        request: Request<Body>,
        cancel: CancellationToken,
    ) -> Result<Response<Body>> {
        if id != self.sandbox || target.actor != *self.actor.lock().expect("fixture lock") {
            return Err(Error::denied());
        }
        if self.stalled_headers.load(Ordering::SeqCst) {
            cancel.cancelled().await;
            return Err(Error::denied());
        }
        if request.extensions().get::<policy::WebSocket>().is_some() {
            use base64::Engine;
            use sha1::Digest;
            let key = request.headers()["sec-websocket-key"]
                .to_str()
                .expect("handshake key");
            let accept = base64::engine::general_purpose::STANDARD.encode(sha1::Sha1::digest(
                format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11"),
            ));
            let (guest, app) = tokio::io::duplex(65_536);
            tokio::spawn(echo(app));
            let mut response = Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header("upgrade", "websocket")
                .header("connection", "upgrade")
                .header("sec-websocket-accept", accept)
                .header("set-cookie", "studio=attacker; Domain=.tryhamster.dev")
                .body(Body::empty())
                .expect("fixture handshake");
            response
                .extensions_mut()
                .insert(crate::transport::Tunnel::new(Box::pin(async move {
                    Ok(Box::new(guest) as Box<dyn crate::transport::Io>)
                })));
            return Ok(response);
        }
        if self.app.load(Ordering::SeqCst)
            && let Some((content, body)) = APP
                .iter()
                .find(|(path, _, _)| *path == request.uri().path())
                .map(|(_, content, body)| (*content, *body))
        {
            return Ok(Response::builder()
                .header("content-type", content)
                .body(Body::from(body))
                .expect("fixture app"));
        }
        let body = if self.stalled.load(Ordering::SeqCst) {
            Body::from_stream(futures::stream::pending::<
                std::result::Result<bytes::Bytes, std::io::Error>,
            >())
        } else {
            Body::from(format!("guest:{}", request.uri().path()))
        };
        Ok(Response::builder()
            .header("content-type", "text/plain")
            .header("set-cookie", "studio=attacker; Domain=.tryhamster.dev")
            .header("x-studio-private", "never expose")
            .body(body)
            .expect("fixture response"))
    }
}
/// A tiny dev-server app: a page, its stylesheet, script and image, plus the
/// live-reload socket its script opens (answered by `echo`).
const APP: &[(&str, &str, &str)] = &[
    (
        "/",
        "text/html; charset=utf-8",
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Thread app</title><link rel="stylesheet" href="/assets/app.css"></head><body><main><img id="logo" src="/assets/logo.svg" alt="Logo" width="64" height="64"><h1>Thread app</h1><p id="script">Waiting for the script</p><p id="live">Live reload connecting</p></main><script src="/assets/app.js"></script></body></html>"#,
    ),
    (
        "/assets/app.css",
        "text/css; charset=utf-8",
        "body{margin:0;font:16px system-ui,sans-serif;background:#ecfdf5;color:#064e3b}main{padding:48px}h1{color:rgb(5, 150, 105);font-size:40px;margin:16px 0}#live{display:inline-block;padding:4px 12px;border-radius:999px;background:#d1fae5}",
    ),
    (
        "/assets/app.js",
        "text/javascript; charset=utf-8",
        "document.getElementById('script').textContent='Written by app.js';const live=document.getElementById('live');const socket=new WebSocket(`wss://${location.host}/__vite_hmr`);socket.onopen=()=>socket.send('ping');socket.onmessage=event=>{if(event.data==='ping')live.textContent='live reload connected';};socket.onclose=()=>{live.textContent='live reload closed';};",
    ),
    (
        "/assets/logo.svg",
        "image/svg+xml",
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#059669"/><path d="M18 34l9 9 19-21" stroke="#fff" stroke-width="6" fill="none" stroke-linecap="round"/></svg>"##,
    ),
];

/// A guest WebSocket server that echoes each text or binary message.
async fn echo(mut io: tokio::io::DuplexStream) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    loop {
        let head = [io.read_u8().await?, io.read_u8().await?];
        let opcode = head[0] & 0x0f;
        let length = match head[1] & 0x7f {
            126 => usize::from(io.read_u16().await?),
            127 => usize::try_from(io.read_u64().await?).expect("fixture frame"),
            length => usize::from(length),
        };
        let mut mask = [0; 4];
        if head[1] & 0x80 != 0 {
            io.read_exact(&mut mask).await?;
        }
        let mut payload = vec![0; length];
        io.read_exact(&mut payload).await?;
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
        let opcode = match opcode {
            8 => {
                io.write_all(&[0x88, 0]).await?;
                return Ok(());
            }
            9 => 10,
            opcode => opcode,
        };
        let mut frame = vec![0x80 | opcode];
        if length < 126 {
            frame.push(u8::try_from(length).expect("short frame"));
        } else {
            frame.push(126);
            frame.extend_from_slice(&u16::try_from(length).expect("fixture frame").to_be_bytes());
        }
        frame.extend(payload);
        io.write_all(&frame).await?;
    }
}
pub(crate) fn fixture() -> Fixture {
    let actor = Uuid::new_v4();
    let org = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let sandbox = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let backend = Arc::new(Fake {
        actor: Mutex::new(actor),
        org,
        conversation,
        sandbox,
        thread,
        waking: AtomicU32::new(0),
        app: AtomicBool::new(false),
        authorize_delay: Default::default(),
        authorized: AtomicBool::new(true),
        active: AtomicBool::new(true),
        stalled: AtomicBool::new(false),
        stalled_headers: AtomicBool::new(false),
        inspected: AtomicBool::new(false),
        calls: Default::default(),
        owner: Default::default(),
    });
    let identity_files = tempfile::tempdir().expect("identity directory");
    let tenants = ["tenant-a", "tenant-b"]
        .into_iter()
        .map(|id| {
            let origin = format!("https://{id}.tryhamster.dev");
            (
                origin.clone(),
                Arc::new(config::Tenant {
                    id: id.into(),
                    origin,
                    studio_origin: "https://studio.invalid".into(),
                    http: reqwest::Client::new(),
                    identity: system_identity::ServiceClient::load(
                        &system_identity::test_util::configuration(
                            identity_files.path(),
                            "http://127.0.0.1:9",
                            id,
                        ),
                    )
                    .expect("fixture identity"),
                    workspace: id.into(),
                    image: format!("registry.test/guest@sha256:{}", "a".repeat(64)),
                    template: "system-agent".into(),
                    version: 1,
                    docker: None,
                    owner_workloads: vec![],
                    snapshot_prefixes: vec!["registry.test/snapshots".into()],
                }),
            )
        })
        .collect::<HashMap<_, _>>();
    let config = config::Config {
        deployment_profile: Default::default(),
        preview_domain: "tryhamster.dev".into(),
        preview_host_prefix: "pv".into(),
        access_origin: "https://access.invalid".into(),
        access_ca: "unused".into(),
        tenants,
    };
    let cookie = format!(
        "{}={}",
        policy::session_name("https://tenant-a.tryhamster.dev"),
        "a".repeat(43)
    );
    let app = App {
        config: Arc::new(config),
        backend: backend.clone(),
        store: Default::default(),
        limits: Default::default(),
        web: PathBuf::from("/missing"),
    };
    Fixture {
        _identity_files: identity_files,
        app,
        backend,
        actor,
        org,
        conversation,
        sandbox,
        thread,
        cookie,
    }
}
fn control_request(f: &Fixture, path: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(if body.is_null() { "GET" } else { "POST" })
        .uri(path)
        .header("host", "tenant-a.tryhamster.dev")
        .header("origin", "https://tenant-a.tryhamster.dev")
        .header("cookie", &f.cookie)
        .header("x-studio-csrf", "c".repeat(43))
        .header("content-type", "application/json")
        .body(Body::from(if body.is_null() {
            String::new()
        } else {
            body.to_string()
        }))
        .expect("fixture request")
}
pub(crate) async fn value(response: Response<Body>) -> Value {
    serde_json::from_slice(
        &to_bytes(response.into_body(), 1_048_576)
            .await
            .expect("fixture body"),
    )
    .expect("fixture JSON")
}
pub(crate) async fn issue(f: &Fixture) -> Value {
    let request = control_request(
        f,
        "/sandbox-previews/launch",
        json!({"conversation_id":f.conversation,"sandbox_name":"system-work","port":8080,"operation_id":Uuid::new_v4()}),
    );
    let response = control_router(f.app.clone())
        .oneshot(request)
        .await
        .expect("fixture HTTP");
    assert_eq!(response.status(), StatusCode::OK);
    value(response).await
}
pub(crate) async fn activate(f: &Fixture, launch: &Value) -> (String, String) {
    let url = url::Url::parse(launch["url"].as_str().expect("launch URL")).expect("valid URL");
    let host = url.host_str().expect("launch host").to_owned();
    let request = Request::builder()
        .method("POST")
        .uri("/__preview/launch")
        .header("host", &host)
        .header("origin", "https://tenant-a.tryhamster.dev")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!(
            "ticket={}",
            launch["ticket"].as_str().expect("ticket")
        )))
        .expect("form request");
    let response = public_router(f.app.clone())
        .oneshot(request)
        .await
        .expect("fixture HTTP");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key("location"));
    let set_cookie = response.headers()["set-cookie"]
        .to_str()
        .expect("cookie")
        .to_owned();
    assert!(
        set_cookie.contains("Secure; HttpOnly; SameSite=Strict") && !set_cookie.contains("Domain=")
    );
    let page = to_bytes(response.into_body(), 4096).await.expect("page");
    assert!(
        String::from_utf8_lossy(&page).contains(r#"<meta http-equiv="refresh" content="0;url=/">"#)
    );
    (
        host,
        set_cookie.split(';').next().expect("cookie pair").into(),
    )
}
fn guest_request(host: &str, cookie: &str, path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("host", host)
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("guest request")
}

#[tokio::test]
async fn real_user_form_handoff_pins_guest_and_removes_guest_set_cookie() {
    let f = fixture();
    let response = control_router(f.app.clone())
        .oneshot(control_request(
            &f,
            "/sandbox-previews/session",
            Value::Null,
        ))
        .await
        .expect("HTTP");
    let session = value(response).await;
    assert_eq!(session["user"]["id"], f.actor.to_string());
    assert!(!session.to_string().contains("tttttttttt"));
    let launch = issue(&f).await;
    assert!(
        !launch["url"]
            .as_str()
            .expect("URL")
            .contains(launch["ticket"].as_str().expect("ticket"))
    );
    assert!(f.backend.inspected.load(Ordering::SeqCst));
    let (host, cookie) = activate(&f, &launch).await;
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/app?x=1"))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!response.headers().contains_key("set-cookie"));
    assert!(!response.headers().contains_key("x-studio-private"));
    assert_eq!(
        to_bytes(response.into_body(), 100).await.expect("body"),
        "guest:/app"
    );
    assert!(
        f.backend
            .calls
            .lock()
            .expect("fixture lock")
            .iter()
            .all(|call| call.actor == f.actor && call.organization == f.org)
    );
    assert_eq!(
        f.app
            .store
            .consume(
                &host,
                "https://tenant-a.tryhamster.dev",
                launch["ticket"].as_str().expect("ticket")
            )
            .err()
            .expect("replay denied")
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn cohort_handoff_preserves_tenant_origin_and_rejects_other_prefixes() {
    let mut f = fixture();
    Arc::get_mut(&mut f.app.config)
        .expect("unshared config")
        .preview_host_prefix = "pv-r012345abcdef".into();
    let response = control_router(f.app.clone())
        .oneshot(control_request(
            &f,
            "/sandbox-previews/session",
            Value::Null,
        ))
        .await
        .expect("HTTP");
    let session = value(response).await;
    assert_eq!(session["previewHostPrefix"], "pv-r012345abcdef");
    assert_eq!(session["previewDomain"], "tryhamster.dev");
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    assert!(host.starts_with("pv-r012345abcdef-"));
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/app"))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK);
    for prefix in ["pv", "pv-rfedcba654321"] {
        let other = host.replacen("pv-r012345abcdef", prefix, 1);
        let response = public_router(f.app.clone())
            .oneshot(guest_request(&other, &cookie, "/app"))
            .await
            .expect("HTTP");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn read_permission_does_not_establish_execute_and_targets_cannot_cross_conversations() {
    let f = fixture();
    f.backend.authorized.store(false, Ordering::SeqCst);
    let response=control_router(f.app.clone()).oneshot(control_request(&f,"/sandbox-previews/launch",json!({"conversation_id":f.conversation,"sandbox_name":"system-work","port":8080,"operation_id":Uuid::new_v4()}))).await.expect("HTTP");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!f.backend.inspected.load(Ordering::SeqCst));
    f.backend.authorized.store(true, Ordering::SeqCst);
    for (conversation, sandbox) in [
        (Uuid::new_v4(), "system-work"),
        (f.conversation, "foreign-sandbox"),
    ] {
        let response=control_router(f.app.clone()).oneshot(control_request(&f,"/sandbox-previews/launch",json!({"conversation_id":conversation,"sandbox_name":sandbox,"port":8080,"operation_id":Uuid::new_v4()}))).await.expect("HTTP");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn csrf_host_cookie_and_cross_tenant_handoffs_fail_closed() {
    let f = fixture();
    for key in ["origin", "x-studio-csrf", "cookie", "host"] {
        let mut request = control_request(
            &f,
            "/sandbox-previews/launch",
            json!({"conversation_id":f.conversation,"sandbox_name":"system-work","port":8080,"operation_id":Uuid::new_v4()}),
        );
        request.headers_mut().remove(key);
        assert!(
            !control_router(f.app.clone())
                .oneshot(request)
                .await
                .expect("HTTP")
                .status()
                .is_success()
        );
    }
    let launch = issue(&f).await;
    let host = url::Url::parse(launch["url"].as_str().expect("URL"))
        .expect("URL")
        .host_str()
        .expect("host")
        .to_owned();
    assert!(
        f.app
            .store
            .consume(
                &host,
                "https://tenant-b.tryhamster.dev",
                launch["ticket"].as_str().expect("ticket")
            )
            .is_err()
    );
    let (host, cookie) = activate(&f, &launch).await;
    for (host, cookie) in [
        ("tenant-a.tryhamster.dev".into(), cookie.clone()),
        (
            format!("pv-{}.tryhamster.dev", "0".repeat(32)),
            cookie.clone(),
        ),
        (host.clone(), "__Host-preview=wrong".into()),
    ] {
        assert!(
            !public_router(f.app.clone())
                .oneshot(guest_request(&host, &cookie, "/"))
                .await
                .expect("HTTP")
                .status()
                .is_success()
        );
    }
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/sandbox-previews/session"))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test(start_paused = true)]
async fn expired_tickets_sessions_and_restart_never_recover_credentials() {
    let f = fixture();
    let launch = issue(&f).await;
    tokio::time::advance(std::time::Duration::from_secs(61)).await;
    let host = url::Url::parse(launch["url"].as_str().expect("URL"))
        .expect("URL")
        .host_str()
        .expect("host")
        .to_owned();
    assert!(
        f.app
            .store
            .consume(
                &host,
                "https://tenant-a.tryhamster.dev",
                launch["ticket"].as_str().expect("ticket")
            )
            .is_err()
    );
    let fresh = issue(&f).await;
    let (host, cookie) = activate(&f, &fresh).await;
    let restart = state::Store::default();
    assert!(
        restart
            .lookup(&host, cookie.split('=').nth(1).expect("cookie"))
            .is_err()
    );
    tokio::time::advance(state::SESSION_LIFETIME + std::time::Duration::from_secs(1)).await;
    assert!(
        !public_router(f.app.clone())
            .oneshot(guest_request(&host, &cookie, "/"))
            .await
            .expect("HTTP")
            .status()
            .is_success()
    );
}

#[tokio::test(start_paused = true)]
async fn revocation_closes_stalled_and_backpressured_response_without_guest_activity() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    f.backend.stalled.store(true, Ordering::SeqCst);
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/"))
        .await
        .expect("HTTP");
    let body = tokio::spawn(async move { to_bytes(response.into_body(), 100).await });
    tokio::task::yield_now().await;
    f.backend.authorized.store(false, Ordering::SeqCst);
    tokio::time::advance(std::time::Duration::from_secs(21)).await;
    assert!(body.await.expect("body task").is_err());
}

#[tokio::test(start_paused = true)]
async fn browser_logout_actor_change_and_stalled_headers_terminate_the_original_scope() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    f.backend.stalled_headers.store(true, Ordering::SeqCst);
    let app = f.app.clone();
    let request = guest_request(&host, &cookie, "/");
    let response =
        tokio::spawn(async move { public_router(app).oneshot(request).await.expect("HTTP") });
    tokio::task::yield_now().await;
    f.backend.active.store(false, Ordering::SeqCst);
    tokio::time::advance(std::time::Duration::from_secs(21)).await;
    assert!(!response.await.expect("response task").status().is_success());
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    *f.backend.actor.lock().expect("fixture lock") = Uuid::new_v4();
    tokio::time::advance(state::LEASE).await;
    assert_eq!(
        public_router(f.app.clone())
            .oneshot(guest_request(&host, &cookie, "/"))
            .await
            .expect("HTTP")
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn explicit_revoke_and_limits_cannot_be_bypassed_with_new_operations() {
    let f = fixture();
    let first = issue(&f).await;
    let (host, cookie) = activate(&f, &first).await;
    let _second = issue(&f).await;
    let response=control_router(f.app.clone()).oneshot(control_request(&f,"/sandbox-previews/launch",json!({"conversation_id":f.conversation,"sandbox_name":"system-work","port":8080,"operation_id":Uuid::new_v4()}))).await.expect("HTTP");
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    // The open page stops waiting on this code (`sessions_full` in web/main.tsx).
    assert_eq!(value(response).await["code"], "sessions_full");
    let response = control_router(f.app.clone())
        .oneshot(control_request(
            &f,
            "/sandbox-previews/revoke",
            json!({"preview_host":host}),
        ))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        public_router(f.app.clone())
            .oneshot(guest_request(&host, &cookie, "/"))
            .await
            .expect("HTTP")
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn random_public_hosts_cannot_consume_the_enrolled_rate_limit_inventory() {
    let f = fixture();
    let launch = issue(&f).await;
    for nonce in 0..1004 {
        let request = Request::builder()
            .method("POST")
            .uri("/__preview/launch")
            .header("host", format!("pv-{nonce:032x}.tryhamster.dev"))
            .header("origin", "https://tenant-a.tryhamster.dev")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("ticket={}", "a".repeat(64))))
            .expect("fixture request");
        assert!(
            !public_router(f.app.clone())
                .oneshot(request)
                .await
                .expect("HTTP")
                .status()
                .is_success()
        );
    }
    let _ = activate(&f, &launch).await;
}

#[tokio::test]
async fn same_site_foreign_preview_cannot_spend_the_victim_cookie_on_guest_mutations() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    for origin in [
        None,
        Some("https://tenant-b.tryhamster.dev"),
        Some("https://pv-00000000000000000000000000000000.tryhamster.dev"),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/change")
            .header("host", &host)
            .header("cookie", &cookie);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = public_router(f.app.clone())
            .oneshot(request.body(Body::empty()).expect("request"))
            .await
            .expect("HTTP");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let request = Request::builder()
        .method("POST")
        .uri("/change")
        .header("host", &host)
        .header("cookie", &cookie)
        .header("origin", format!("https://{host}"))
        .body(Body::empty())
        .expect("request");
    assert_eq!(
        public_router(f.app.clone())
            .oneshot(request)
            .await
            .expect("HTTP")
            .status(),
        StatusCode::OK
    );
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/"))
        .await
        .expect("HTTP");
    assert_eq!(response.headers()["x-frame-options"], "DENY");
}

#[tokio::test(start_paused = true)]
async fn changing_owner_generation_revokes_an_existing_preview() {
    let f = fixture();
    *f.backend.owner.lock().expect("owner") = Some(backend::OwnerBinding {
        binding_id: Uuid::new_v4(),
        generation: 1,
        sandbox_id: f.sandbox,
        workload_template: "team-workspace".into(),
        project_id: Some(Uuid::new_v4()),
    });
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/"))
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
    {
        let mut changed = f.backend.owner.lock().expect("owner");
        let binding = changed.as_mut().expect("binding");
        binding.binding_id = Uuid::new_v4();
        binding.generation += 1;
    }
    tokio::time::advance(state::LEASE).await;
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/"))
        .await
        .expect("request");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "even a reused sandbox UUID cannot preserve an older owner grant"
    );
}

pub(crate) fn thread_owner(f: &Fixture) {
    *f.backend.owner.lock().expect("owner") = Some(backend::OwnerBinding {
        binding_id: Uuid::new_v4(),
        generation: 1,
        sandbox_id: f.sandbox,
        workload_template: "thread-minion".into(),
        project_id: Some(Uuid::new_v4()),
    });
}

async fn control(f: &Fixture, path: &str, body: Value) -> Response<Body> {
    control_router(f.app.clone())
        .oneshot(control_request(f, path, body))
        .await
        .expect("HTTP")
}

#[tokio::test]
async fn the_open_page_signs_in_first_and_accepts_only_its_canonical_link() {
    let f = fixture();
    let open = format!("/sandbox-previews/open/{}/8080", f.thread);
    let mut request = control_request(&f, &open, Value::Null);
    request.headers_mut().remove("cookie");
    let response = control_router(f.app.clone())
        .oneshot(request)
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()["location"],
        format!("/auth/login?next={open}").as_str()
    );
    f.backend.active.store(false, Ordering::SeqCst);
    let response = control(&f, &open, Value::Null).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER, "expired session");
    f.backend.active.store(true, Ordering::SeqCst);
    let thread = f.thread.to_string();
    for path in [
        format!("/sandbox-previews/open/{}/8080", thread.to_uppercase()),
        format!("/sandbox-previews/open/{}/8080", thread.replace('-', "")),
        format!("/sandbox-previews/open/{thread}/08080"),
        format!("/sandbox-previews/open/{thread}/0"),
        format!("/sandbox-previews/open/{thread}/65536"),
    ] {
        let response = control(&f, &path, Value::Null).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn a_thread_launch_waits_for_the_wake_and_pins_the_declared_port() {
    let f = fixture();
    thread_owner(&f);
    f.backend.waking.store(1, Ordering::SeqCst);
    let poll = json!({"thread_id":f.thread,"port":8080});
    let response = control(&f, "/sandbox-previews/resolve", poll.clone()).await;
    assert_eq!(value(response).await, json!({"ready":false}));
    let launch = json!({"thread_id":f.thread,"port":8080,"operation_id":Uuid::new_v4()});
    let response = control(&f, "/sandbox-previews/resolve", poll.clone()).await;
    assert_eq!(value(response).await, json!({"ready":true}));
    let mut request = control_request(&f, "/sandbox-previews/resolve", poll);
    request.headers_mut().remove("x-studio-csrf");
    let response = control_router(f.app.clone())
        .oneshot(request)
        .await
        .expect("HTTP");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a wake needs CSRF"
    );
    for refused in [
        json!({"thread_id":Uuid::new_v4(),"port":8080,"operation_id":Uuid::new_v4()}),
        json!({"thread_id":f.thread,"port":3000,"operation_id":Uuid::new_v4()}),
    ] {
        let response = control(&f, "/sandbox-previews/launch", refused).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for invalid in [
        json!({"thread_id":f.thread,"port":8080,"operation_id":Uuid::new_v4(),"sandbox_name":"system-work"}),
        json!({"thread_id":f.thread,"conversation_id":f.conversation,"port":8080,"operation_id":Uuid::new_v4()}),
    ] {
        let response = control(&f, "/sandbox-previews/launch", invalid).await;
        assert!(response.status().is_client_error(), "mixed launch shapes");
    }
    let response = control(&f, "/sandbox-previews/launch", launch).await;
    assert_eq!(response.status(), StatusCode::OK);
    let (host, cookie) = activate(&f, &value(response).await).await;
    {
        let calls = f.backend.calls.lock().expect("fixture lock");
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|call| call.thread == Some(f.thread)
            && call.port == 8080
            && call.conversation == f.conversation
            && call.sandbox == "system-work"));
    }
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/"))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_thread_launch_without_an_owner_binding_or_thread_images_is_refused() {
    let f = fixture();
    let launch = || json!({"thread_id":f.thread,"port":8080,"operation_id":Uuid::new_v4()});
    let response = control(&f, "/sandbox-previews/launch", launch()).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "no owner binding");
    let mut f = fixture();
    thread_owner(&f);
    let config = Arc::get_mut(&mut f.app.config).expect("unshared config");
    let tenant = config
        .tenants
        .get_mut("https://tenant-a.tryhamster.dev")
        .expect("tenant");
    Arc::get_mut(tenant)
        .expect("unshared tenant")
        .snapshot_prefixes = vec![];
    let response = control(
        &f,
        "/sandbox-previews/resolve",
        json!({"thread_id":f.thread,"port":8080}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        value(response).await["error"],
        "Thread previews are not set up for this team."
    );
}

#[tokio::test]
async fn opening_a_thread_again_replaces_the_members_oldest_session() {
    let f = fixture();
    thread_owner(&f);
    let mut sessions = Vec::new();
    for _ in 0..3 {
        let launch = json!({"thread_id":f.thread,"port":8080,"operation_id":Uuid::new_v4()});
        let response = control(&f, "/sandbox-previews/launch", launch).await;
        assert_eq!(response.status(), StatusCode::OK);
        sessions.push(activate(&f, &value(response).await).await);
    }
    let status = |(host, cookie): &(String, String)| {
        let app = f.app.clone();
        let request = guest_request(host, cookie, "/");
        async move {
            public_router(app)
                .oneshot(request)
                .await
                .expect("HTTP")
                .status()
        }
    };
    assert_eq!(status(&sessions[0]).await, StatusCode::FORBIDDEN);
    assert_eq!(status(&sessions[1]).await, StatusCode::OK);
    assert_eq!(status(&sessions[2]).await, StatusCode::OK);
}

#[tokio::test]
async fn a_guest_websocket_needs_the_previews_own_origin_and_a_valid_handshake() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    let handshake = |origin: Option<String>, version: &str| {
        let mut request = Request::builder()
            .uri("/socket")
            .header("host", &host)
            .header("cookie", &cookie)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", version)
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request.body(Body::empty()).expect("handshake")
    };
    for (origin, version, status) in [
        (None, "13", StatusCode::FORBIDDEN),
        (
            Some("https://tenant-a.tryhamster.dev".to_owned()),
            "13",
            StatusCode::FORBIDDEN,
        ),
        (
            Some(format!("https://pv-{}.tryhamster.dev", "0".repeat(32))),
            "13",
            StatusCode::FORBIDDEN,
        ),
        (
            Some(format!("https://{host}")),
            "8",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let response = public_router(f.app.clone())
            .oneshot(handshake(origin, version))
            .await
            .expect("HTTP");
        assert_eq!(response.status(), status);
    }
    let response = public_router(f.app.clone())
        .oneshot(handshake(Some(format!("https://{host}")), "13"))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(response.headers()["upgrade"], "websocket");
    assert_eq!(
        response.headers()["sec-websocket-accept"],
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert!(!response.headers().contains_key("set-cookie"));
}

#[tokio::test]
async fn wake_polls_spend_their_own_window_and_leave_launches_room() {
    let f = fixture();
    thread_owner(&f);
    let poll = json!({"thread_id":f.thread,"port":8080});
    for _ in 0..120 {
        let response = control(&f, "/sandbox-previews/resolve", poll.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let response = control(&f, "/sandbox-previews/resolve", poll).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    // A busy window carries no code, so the open page keeps waiting through it.
    assert!(value(response).await.get("code").is_none());
    let launch = json!({"thread_id":f.thread,"port":8080,"operation_id":Uuid::new_v4()});
    let response = control(&f, "/sandbox-previews/launch", launch).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_slow_studio_still_revokes_an_open_stream_within_one_lease_and_a_tick() {
    let f = fixture();
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    let delay = std::time::Duration::from_secs(2);
    *f.backend.authorize_delay.lock().expect("fixture lock") = delay;
    f.backend.stalled.store(true, Ordering::SeqCst);
    let response = public_router(f.app.clone())
        .oneshot(guest_request(&host, &cookie, "/"))
        .await
        .expect("HTTP");
    let body = tokio::spawn(async move { to_bytes(response.into_body(), 100).await });
    // Let the first lease check run (it finishes after the delay), then revoke
    // just after it renewed.
    tokio::time::sleep(state::LEASE + delay + std::time::Duration::from_secs(1)).await;
    assert!(!body.is_finished(), "access still holds");
    f.backend.authorized.store(false, Ordering::SeqCst);
    tokio::time::sleep(state::LEASE + state::LEASE / 4 + delay + std::time::Duration::from_secs(1))
        .await;
    assert!(
        body.is_finished(),
        "a revoked stream closes within one lease, one watch tick and one check"
    );
    assert!(body.await.expect("body task").is_err());
}

/// A top-level browser navigation to `path` on `host`, carrying `cookie` when given.
fn navigation(host: &str, cookie: Option<&str>, path: &str) -> Request<Body> {
    let mut request = Request::builder()
        .uri(path)
        .header("host", host)
        .header("sec-fetch-site", "none")
        .header("sec-fetch-mode", "navigate")
        .header("sec-fetch-dest", "document");
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    request.body(Body::empty()).expect("navigation request")
}

async fn reopen_page(f: &Fixture, request: Request<Body>) -> String {
    let response = public_router(f.app.clone())
        .oneshot(request)
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        response.headers()["content-type"],
        "text/html; charset=utf-8"
    );
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.headers().contains_key("content-security-policy"));
    let page = String::from_utf8(
        to_bytes(response.into_body(), 4096)
            .await
            .expect("page")
            .to_vec(),
    )
    .expect("UTF-8 page");
    assert!(page.contains("This preview went to sleep."), "{page}");
    assert!(!page.contains(&f.thread.to_string()), "{page}");
    page
}

async fn denied_json(f: &Fixture, request: Request<Body>) {
    let response = public_router(f.app.clone())
        .oneshot(request)
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        value(response).await,
        json!({"error":"Preview access is unavailable."})
    );
}

#[tokio::test(start_paused = true)]
async fn a_navigation_to_an_ended_preview_points_back_to_its_tenant() {
    let mut f = fixture();
    let config = Arc::get_mut(&mut f.app.config).expect("unshared config");
    config.preview_host_prefix = "pv-tenant-a".into();
    config.preview_domain = "tryhamster.io".into();
    let reopen = r#"<a href="https://tenant-a.tryhamster.dev/">"#;
    let launch = issue(&f).await;
    let (host, cookie) = activate(&f, &launch).await;
    let response = public_router(f.app.clone())
        .oneshot(navigation(&host, Some(&cookie), "/"))
        .await
        .expect("HTTP");
    assert_eq!(response.status(), StatusCode::OK, "a live preview serves");
    denied_json(&f, navigation(&host, Some("__Host-preview=wrong"), "/")).await;

    // The thread suspends: Studio stops authorizing, so the next check ends the grant.
    f.backend.authorized.store(false, Ordering::SeqCst);
    tokio::time::advance(state::LEASE).await;
    let page = reopen_page(&f, navigation(&host, Some(&cookie), "/deep/link")).await;
    assert!(page.contains(reopen), "{page}");
    let page = reopen_page(&f, navigation(&host, None, "/")).await;
    assert!(page.contains(reopen), "{page}");
    denied_json(&f, guest_request(&host, &cookie, "/assets/app.js")).await;

    // A host this process never issued, as after a restart.
    let unknown = format!("pv-tenant-a-{}.tryhamster.io", "0".repeat(32));
    let page = reopen_page(&f, navigation(&unknown, None, "/")).await;
    assert!(page.contains(reopen), "{page}");
    denied_json(&f, guest_request(&unknown, &cookie, "/")).await;
}

#[tokio::test]
async fn a_preview_host_that_names_no_tenant_reopens_without_a_link() {
    let f = fixture();
    let host = format!("pv-{}.tryhamster.dev", "0".repeat(32));
    let page = reopen_page(&f, navigation(&host, None, "/")).await;
    assert!(!page.contains("href"), "{page}");
}

#[tokio::test]
async fn the_open_page_waits_out_the_runtimes_whole_wake() {
    let f = fixture();
    let session = value(control(&f, "/sandbox-previews/session", Value::Null).await).await;
    let wait = session["wakeWithinMs"].as_u64().expect("wake budget");
    let bound = system_identity::SANDBOX_CAPACITY_WITHIN
        + system_identity::SANDBOX_START_WITHIN
        + system_identity::PREVIEW_READY_WITHIN;
    assert!(
        u128::from(wait) >= bound.as_millis(),
        "{wait} ms < {bound:?}"
    );
}
