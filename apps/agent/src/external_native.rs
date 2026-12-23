//! Native callback admission. The original external principal is never changed.
//!
//! The model choice asks before each turn's first model call (`model_selection::resolve`), so an
//! outside agent that Studio has not admitted reaches no model and no tool. A failed check ends
//! that turn only, and the next message asks Studio again.
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{OnceLock, RwLock},
};

/// Why an outside agent's turn did not run. The text is all the reader gets; the cause stays in
/// the agent's log. Studio shows both sentences (`ModelRefusal::OutsideAgentNotAllowed` and
/// `ModelRefusal::OutsideAgentCheckFailed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotAdmitted {
    /// Studio said no, or the caller is not a verified outside agent.
    Refused,
    /// Studio gave no usable answer, so nobody said yes.
    CheckFailed,
}

impl std::fmt::Display for NotAdmitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Refused => "This agent is not allowed to work here.",
            Self::CheckFailed => {
                "The check whether this agent may work here did not work. Send the message again."
            }
        })
    }
}

impl std::error::Error for NotAdmitted {}

impl NotAdmitted {
    /// Studio answers a revoked, unknown or foreign connection with a client error. A timeout,
    /// a rate limit and a server error say nothing about the agent.
    fn from_status(status: u16) -> Self {
        match status {
            408 | 425 | 429 => Self::CheckFailed,
            400..=499 => Self::Refused,
            _ => Self::CheckFailed,
        }
    }
}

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
            "Only a direct child of the root session inherits external admission"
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
    let checked = match ExternalIdentity::from_auth(auth) {
        Ok(original) => ask_studio(original, root).await,
        Err(error) => Err(error.context(NotAdmitted::Refused)),
    };
    checked.map_err(|error| {
        let reason = error
            .downcast_ref::<NotAdmitted>()
            .copied()
            .unwrap_or(NotAdmitted::CheckFailed);
        tracing::warn!(session_id = %root, ?reason, error = format!("{error:#}"), "outside agent not admitted");
        reason.into()
    })
}

async fn ask_studio(original: ExternalIdentity, root: &str) -> anyhow::Result<()> {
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
    if status != 200 {
        return Err(
            anyhow::anyhow!("Studio answered native admission with {status}")
                .context(NotAdmitted::from_status(status)),
        );
    }
    let admitted: Admission = serde_json::from_value(value)?;
    let (_, principal) = crate::session_proof::receiver()?;
    uuid::Uuid::parse_str(&admitted.conversation_id)?;
    anyhow::ensure!(
        admitted.root_session_id == root
            && admitted.organization_id == original.organization
            && admitted.actor_id == original.actor
            && admitted.project_id == original.project
            && admitted.external_grant_id == original.grant
            && admitted.principal_id == principal.gateway_subject(),
        "Studio returned a different native scope"
    );
    let canonical = SessionAuthContext {
        authenticator: "studio-service".into(),
        principal_type: "service".into(),
        principal_id: admitted.principal_id.clone(),
        subject: Some(principal.subject().into()),
        issuer: Some(principal.issuer().into()),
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
    fn only_a_client_error_is_a_refusal() {
        for status in [400, 401, 403, 404, 409] {
            assert_eq!(NotAdmitted::from_status(status), NotAdmitted::Refused);
        }
        for status in [302, 408, 425, 429, 500, 502, 503, 504] {
            assert_eq!(NotAdmitted::from_status(status), NotAdmitted::CheckFailed);
        }
    }

    /// The reader's client shows only sentences it knows, so both sides hold the same words.
    #[test]
    fn the_web_app_knows_both_sentences() {
        let map: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../studio/web/src/model-refusals.json"
            ))
            .unwrap(),
        )
        .unwrap();
        for (code, reason) in [
            ("outside_agent_not_allowed", NotAdmitted::Refused),
            ("outside_agent_check_failed", NotAdmitted::CheckFailed),
        ] {
            assert_eq!(map["sentences"][code], reason.to_string());
        }
    }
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
