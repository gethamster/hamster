use axum::{Json, extract::Path, http::HeaderMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone)]
pub(super) struct Authority(Arc<AuthorityState>);
struct AuthorityState {
    tenant: String,
    identity: system_identity::ServiceClient,
    context: Value,
    revoked: PathBuf,
    sandbox: Mutex<Option<String>>,
    promoted: Mutex<Option<String>>,
    app: crate::App,
    allowed: AtomicU64,
    denied: AtomicU64,
}
impl Authority {
    pub(super) fn new(
        tenant: String,
        identity: system_identity::ServiceClient,
        revoked: PathBuf,
        app: crate::App,
    ) -> Self {
        Self(Arc::new(AuthorityState {
            tenant,
            identity,
            context: json!({
                "actor_id": uuid::Uuid::new_v4(),
                "organization_id": uuid::Uuid::new_v4(),
                "conversation_id": uuid::Uuid::new_v4(),
                "project_id": "local-dogfood",
                "external_grant_id": null,
            }),
            revoked,
            sandbox: Mutex::new(None),
            promoted: Mutex::new(None),
            app,
            allowed: AtomicU64::new(0),
            denied: AtomicU64::new(0),
        }))
    }
    pub(super) fn session_options(&self) -> Value {
        json!({"networkPolicy":"deny-all", "identity":self.0.context})
    }
    pub(super) fn counts(&self) -> Value {
        json!({"allowed":self.0.allowed.load(Ordering::SeqCst), "denied":self.0.denied.load(Ordering::SeqCst)})
    }
    fn permits(&self, tenant: &str, body: &Value) -> bool {
        if self.0.revoked.exists() || tenant != self.0.tenant {
            return false;
        }
        for key in [
            "actor_id",
            "organization_id",
            "conversation_id",
            "external_grant_id",
        ] {
            if body.get(key) != self.0.context.get(key) {
                return false;
            }
        }
        if body.get("backend_project") != self.0.context.get("project_id")
            || body.get("tenant_id").and_then(Value::as_str) != Some(tenant)
            || !body
                .get("operation_id")
                .and_then(Value::as_str)
                .and_then(|id| uuid::Uuid::parse_str(id).ok())
                .is_some_and(|id| !id.is_nil())
            || !matches!(
                body.get("action").and_then(Value::as_str),
                Some("create" | "read" | "execute" | "delete")
            )
        {
            return false;
        }
        let Some(name) = body.get("sandbox_ref").and_then(Value::as_str) else {
            return false;
        };
        let Some(suffix) = name.strip_prefix('s') else {
            return false;
        };
        if suffix.len() != 18
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return false;
        }
        let mut sandbox = self
            .0
            .sandbox
            .lock()
            .expect("fixture sandbox lock poisoned");
        match sandbox.as_ref() {
            Some(expected) => expected == name,
            None => {
                *sandbox = Some(name.into());
                true
            }
        }
    }
    async fn permits_promoted(&self, tenant: &str, body: &Value) -> bool {
        if self.0.app.config.standard_runtime.is_none() {
            return false;
        }
        let source = self.0.sandbox.lock().expect("fixture lock").clone();
        let Some(source) = source else {
            return false;
        };
        let mut source_request = body.clone();
        source_request["sandbox_ref"] = source.clone().into();
        if !self.permits(tenant, &source_request) {
            return false;
        }
        let cached = self.0.promoted.lock().expect("fixture lock").clone();
        let target = if let Some(target) = cached {
            target
        } else {
            let Ok(id) = super::seed::sandbox_id(&self.0.app, &source).await else {
                return false;
            };
            let target = promotion_name(&source, &id);
            *self.0.promoted.lock().expect("fixture lock") = Some(target.clone());
            target
        };
        body["sandbox_ref"].as_str() == Some(target.as_str())
    }
    pub(super) async fn authorize(
        &self,
        Path(tenant): Path<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let verified = if let Ok(token) = crate::identity::bearer(&headers) {
            self.0.identity.verify_peer(token).await.ok()
        } else {
            None
        };
        let allowed = verified.is_some_and(|token| token.principal == *self.0.identity.principal())
            && (self.permits(&tenant, &body) || self.permits_promoted(&tenant, &body).await);
        if allowed {
            self.0.allowed.fetch_add(1, Ordering::SeqCst);
        } else {
            self.0.denied.fetch_add(1, Ordering::SeqCst);
        }
        Json(json!({"authorized":allowed}))
    }
}

fn promotion_name(source: &str, id: &str) -> String {
    format!(
        "d{}",
        &format!("{:x}", Sha256::digest(format!("{source}/{id}")))[..18]
    )
}

#[test]
fn promotion_identity_changes_with_the_source_generation() {
    let first = promotion_name(
        "s012345678901234567",
        "00000000-0000-4000-8000-000000000001",
    );
    assert_eq!(first.len(), 19);
    assert!(first.starts_with('d'));
    assert_ne!(
        first,
        promotion_name(
            "s012345678901234567",
            "00000000-0000-4000-8000-000000000002"
        )
    );
}
