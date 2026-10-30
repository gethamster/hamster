//! Native callback admission. The original external principal is never changed.
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{OnceLock, RwLock},
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExternalIdentity {
    grant: String,
    actor: String,
    organization: String,
    project: String,
    client: String,
}
fn attribute(auth: &SessionAuthContext, key: &str) -> anyhow::Result<String> {
    match auth.attributes.get(key) {
        Some(AuthAttributeValue::One(value)) if !value.is_empty() => Ok(value.clone()),
        _ => anyhow::bail!("Verified external scope is required"),
    }
}
impl ExternalIdentity {
    fn from_auth(auth: &SessionAuthContext) -> anyhow::Result<Self> {
        anyhow::ensure!(
            auth.authenticator == "external-agent"
                && auth.principal_type == "user"
                && auth.issuer.is_none(),
            "External principal required"
        );
        let result = Self {
            grant: attribute(auth, "agent_connection_id")?,
            actor: auth.principal_id.clone(),
            organization: attribute(auth, "browser_tenant_id")?,
            project: attribute(auth, "browser_project_id")?,
            client: attribute(auth, "agent_client_id")?,
        };
        for value in [
            &result.grant,
            &result.actor,
            &result.organization,
            &result.project,
        ] {
            uuid::Uuid::parse_str(value)?;
        }
        anyhow::ensure!(
            auth.subject.as_deref() == Some(&result.actor),
            "External actor mismatch"
        );
        Ok(result)
    }
}
#[derive(Clone)]
struct Binding {
    original: ExternalIdentity,
    canonical: SessionAuthContext,
}
fn cache() -> &'static RwLock<BTreeMap<String, Binding>> {
    static CACHE: OnceLock<RwLock<BTreeMap<String, Binding>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}
pub fn canonical_auth(auth: &SessionAuthContext, root: &str) -> anyhow::Result<SessionAuthContext> {
    let original = ExternalIdentity::from_auth(auth)?;
    let bindings = cache()
        .read()
        .map_err(|_| anyhow::anyhow!("Native admission cache unavailable"))?;
    let binding = bindings
        .get(root)
        .ok_or_else(|| anyhow::anyhow!("Native root has not been admitted by Studio"))?;
    anyhow::ensure!(
        binding.original == original,
        "Native root has a different external owner"
    );
    Ok(binding.canonical.clone())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Admission {
    conversation_id: String,
    root_session_id: String,
    organization_id: String,
    actor_id: String,
    project_id: String,
    external_grant_id: String,
    principal_id: String,
    attributes: BTreeMap<String, String>,
}

pub async fn admit(session: &adam::SessionInfo) -> anyhow::Result<()> {
    let Some(auth) = session.auth.current.as_ref() else {
        return Ok(());
    };
    if auth.authenticator != "external-agent" {
        return Ok(());
    }
    if let Some(parent) = session.parent.as_ref() {
        anyhow::ensure!(
            parent.root_session_id == parent.session_id,
            "Only declared direct specialists inherit external admission"
        );
        admit_root(auth, &parent.root_session_id).await?;
        return Ok(());
    }
    admit_root(auth, &session.id).await
}
/// Called only by an authored root resolver or callback-owned SessionInfo.
pub async fn admit_root(auth: &SessionAuthContext, root: &str) -> anyhow::Result<()> {
    if auth.authenticator != "external-agent" {
        return Ok(());
    }
    let original = ExternalIdentity::from_auth(auth)?;
    anyhow::ensure!(
        !root.is_empty() && root.len() <= 256 && !root.chars().any(char::is_control),
        "Invalid native root"
    );
    // Always re-admit, including after process restart; the owner rechecks the
    // live grant and returns the same binding without replaying any message.
    let grants: serde_json::Value = serde_json::from_str(&crate::integration_config::var(
        "ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON",
    )?)?;
    let revision = grants[&original.organization]["revision"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Native organization runtime is not configured"))?;
    let (status,value)=crate::agent_access::StudioAccess::configured()?.private_operation("internal/agent/external-native/admit",json!({"grantId":original.grant,"sessionId":root,"applicationId":"system-agent","applicationRevision":revision})).await?;
    anyhow::ensure!(
        status == 200,
        "Studio denied native admission; reconcile the original root"
    );
    let admitted: Admission = serde_json::from_value(value)?;
    uuid::Uuid::parse_str(&admitted.conversation_id)?;
    anyhow::ensure!(
        admitted.root_session_id == root
            && admitted.organization_id == original.organization
            && admitted.actor_id == original.actor
            && admitted.project_id == original.project
            && admitted.external_grant_id == original.grant
            && admitted.principal_id
                == format!(
                    "studio:{}:{}",
                    original.organization, admitted.conversation_id
                ),
        "Studio returned a different native scope"
    );
    let canonical = SessionAuthContext {
        authenticator: "studio-service".into(),
        principal_type: "service".into(),
        principal_id: admitted.principal_id.clone(),
        subject: Some(admitted.principal_id),
        issuer: Some("studio".into()),
        attributes: admitted
            .attributes
            .into_iter()
            .map(|(key, value)| (key, AuthAttributeValue::One(value)))
            .collect(),
    };
    for (key, expected) in [
        ("studio_actor_id", &original.actor),
        ("studio_organization_id", &original.organization),
        ("studio_conversation_id", &admitted.conversation_id),
        ("studio_external_grant_id", &original.grant),
        ("browser_project_id", &original.project),
        ("browser_tenant_id", &original.organization),
    ] {
        anyhow::ensure!(
            attribute(&canonical, key)? == *expected,
            "Canonical native scope mismatch"
        );
    }
    let mut bindings = cache()
        .write()
        .map_err(|_| anyhow::anyhow!("Native admission cache unavailable"))?;
    if let Some(previous) = bindings.get(root) {
        anyhow::ensure!(
            previous.original == original && previous.canonical == canonical,
            "Native admission affinity changed"
        );
    }
    bindings.insert(
        root.into(),
        Binding {
            original,
            canonical,
        },
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unadmitted_or_model_shaped_identity_never_becomes_service() {
        let auth = SessionAuthContext {
            authenticator: "external-agent".into(),
            principal_type: "user".into(),
            principal_id: uuid::Uuid::new_v4().to_string(),
            subject: None,
            issuer: None,
            attributes: BTreeMap::new(),
        };
        assert!(canonical_auth(&auth, "unadmitted").is_err());
        let fake = SessionAuthContext {
            authenticator: "studio-service".into(),
            ..auth
        };
        assert!(canonical_auth(&fake, "unadmitted").is_err());
    }
}
