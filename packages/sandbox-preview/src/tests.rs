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
        atomic::{AtomicBool, Ordering},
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
    pub cookie: String,
}
pub(crate) struct Fake {
    actor: Mutex<Uuid>,
    org: Uuid,
    conversation: Uuid,
    sandbox: Uuid,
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
pub(crate) fn fixture() -> Fixture {
    let actor = Uuid::new_v4();
    let org = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let sandbox = Uuid::new_v4();
    let backend = Arc::new(Fake {
        actor: Mutex::new(actor),
        org,
        conversation,
        sandbox,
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
                    snapshot_prefixes: vec![],
                }),
            )
        })
        .collect::<HashMap<_, _>>();
    let config = config::Config {
        deployment_profile: Default::default(),
        domain: "tryhamster.dev".into(),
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
async fn value(response: Response<Body>) -> Value {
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
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let set_cookie = response.headers()["set-cookie"].to_str().expect("cookie");
    assert!(
        set_cookie.contains("Secure; HttpOnly; SameSite=Strict") && !set_cookie.contains("Domain=")
    );
    assert_eq!(response.headers()["location"], "/");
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
    tokio::time::advance(std::time::Duration::from_secs(601)).await;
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

#[tokio::test]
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
