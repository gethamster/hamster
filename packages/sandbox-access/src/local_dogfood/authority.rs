use axum::{Json, extract::Path, http::HeaderMap};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use subtle::ConstantTimeEq;

#[derive(Clone)]
pub(super) struct Authority(Arc<AuthorityState>);
struct AuthorityState {
    tenant: String,
    credential: String,
    context: Value,
    revoked: PathBuf,
    sandbox: Mutex<Option<String>>,
    allowed: AtomicU64,
    denied: AtomicU64,
}
impl Authority {
    pub(super) fn new(tenant: String, credential: String, revoked: PathBuf) -> Self {
        Self(Arc::new(AuthorityState {
            tenant,
            credential,
            context: json!({
                "actor_id": uuid::Uuid::new_v4(),
                "organization_id": uuid::Uuid::new_v4(),
                "conversation_id": uuid::Uuid::new_v4(),
                "project_id": "local-dogfood",
                "external_grant_id": null,
            }),
            revoked,
            sandbox: Mutex::new(None),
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
    fn permits(&self, tenant: &str, headers: &HeaderMap, body: &Value) -> bool {
        if self.0.revoked.exists() || tenant != self.0.tenant {
            return false;
        }
        let bearer = format!("Bearer {}", self.0.credential);
        let credential = headers
            .get("authorization")
            .map(|v| v.as_bytes())
            .unwrap_or_default();
        if !bool::from(credential.ct_eq(bearer.as_bytes())) {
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
    pub(super) async fn authorize(
        &self,
        Path(tenant): Path<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        let allowed = self.permits(&tenant, &headers, &body);
        if allowed {
            self.0.allowed.fetch_add(1, Ordering::SeqCst);
        } else {
            self.0.denied.fetch_add(1, Ordering::SeqCst);
        }
        Json(json!({"authorized":allowed}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(authority: &Authority) -> (HeaderMap, Value) {
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {}", authority.0.credential)
                .parse()
                .expect("valid test fixture"),
        );
        let mut body = authority.0.context.clone();
        let object = body.as_object_mut().expect("valid test fixture");
        object.remove("project_id");
        object.insert("backend_project".into(), json!("local-dogfood"));
        object.insert("tenant_id".into(), json!("local-dogfood"));
        object.insert("sandbox_ref".into(), json!(format!("s{}", "a".repeat(18))));
        object.insert("action".into(), json!("create"));
        object.insert("operation_id".into(), json!(uuid::Uuid::new_v4()));
        (headers, body)
    }
    #[test]
    fn fixture_authority_checks_identity_name_token_and_revocation() {
        let root = tempfile::tempdir().expect("valid test fixture");
        let authority = Authority::new(
            "local-dogfood".into(),
            "private-fixture-token".into(),
            root.path().join("revoked"),
        );
        let (headers, body) = request(&authority);
        assert!(authority.permits("local-dogfood", &headers, &body));
        assert!(!authority.permits("foreign-tenant", &headers, &body));
        assert!(!authority.permits("local-dogfood", &HeaderMap::new(), &body));
        for (key, value) in [
            ("actor_id", json!(uuid::Uuid::new_v4())),
            ("sandbox_ref", json!(format!("s{}", "b".repeat(18)))),
            ("sandbox_ref", json!(format!("system-{}", "a".repeat(40)))),
            ("sandbox_ref", json!(format!("s{}", "a".repeat(17)))),
            ("sandbox_ref", json!(format!("s{}", "a".repeat(19)))),
            ("action", json!("admin")),
            ("backend_project", json!("foreign")),
            ("operation_id", json!(uuid::Uuid::nil())),
        ] {
            let mut changed = body.clone();
            changed[key] = value;
            assert!(
                !authority.permits("local-dogfood", &headers, &changed),
                "reject {key}"
            );
        }
        std::fs::write(root.path().join("revoked"), b"revoked").expect("valid test fixture");
        assert!(!authority.permits("local-dogfood", &headers, &body));
    }
}
