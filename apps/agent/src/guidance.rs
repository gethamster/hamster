//! Native skill packages carry instructions only. Every refresh revalidates Studio scope.
use crate::client::StudioClient;
use adam::{DynamicSkillResult, SkillDefinition};
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

struct Entry {
    client: StudioClient,
    admitted: Instant,
}
fn cache() -> &'static Mutex<BTreeMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}
/// Called only after a runtime-bound client has passed Studio's admission checks.
pub fn register_client(session: &str, client: StudioClient) {
    if session.is_empty() || session.len() > 256 {
        return;
    }
    let Ok(mut entries) = cache().lock() else {
        return;
    };
    entries.retain(|_, entry| entry.admitted.elapsed() < Duration::from_secs(86400));
    if entries.len() >= 256
        && !entries.contains_key(session)
        && let Some(oldest) = entries
            .iter()
            .min_by_key(|(_, entry)| entry.admitted)
            .map(|(id, _)| id.clone())
    {
        entries.remove(&oldest);
    }
    entries.insert(
        session.into(),
        Entry {
            client,
            admitted: Instant::now(),
        },
    );
}
fn attribute<'a>(auth: &'a SessionAuthContext, key: &str) -> anyhow::Result<&'a str> {
    match auth.attributes.get(key) {
        Some(AuthAttributeValue::One(value)) if !value.is_empty() => Ok(value),
        _ => anyhow::bail!("Verified guidance scope is unavailable"),
    }
}

fn verify_scope(
    auth: &SessionAuthContext,
    context: &crate::contracts::ExecutionContext,
    expected: &system_identity::Principal,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        crate::session_proof::authenticated_principal(auth)? == *expected
            && context.organization_id == attribute(auth, "studio_organization_id")?
            && context.actor_id == attribute(auth, "studio_actor_id")?
            && context.conversation_id.as_deref()
                == Some(attribute(auth, "studio_conversation_id")?),
        "Guidance identity changed"
    );
    Ok(())
}
/// Retrieve an admitted transport for a capability which reauthorizes itself.
pub(crate) fn admitted_transport(
    auth: &SessionAuthContext,
    session: &str,
) -> anyhow::Result<Option<StudioClient>> {
    let client = cache()
        .lock()
        .map_err(|_| anyhow::anyhow!("Runtime admission cache unavailable"))?
        .get(session)
        .filter(|entry| entry.admitted.elapsed() < Duration::from_secs(86400))
        .map(|entry| entry.client.clone());
    let Some(client) = client else {
        return Ok(None);
    };
    client.verify_callback_identity(auth, session)?;
    Ok(Some(client))
}

/// Retrieve only a client admitted by a real runtime callback, then revalidate its scope.
pub(crate) async fn admitted_client(
    auth: &SessionAuthContext,
    session: &str,
) -> anyhow::Result<Option<(StudioClient, crate::contracts::ExecutionContext)>> {
    let Some(client) = admitted_transport(auth, session)? else {
        return Ok(None);
    };
    let canonical = client.canonical_auth(auth)?;
    let context = client.context().await?;
    let (_, expected) = crate::session_proof::receiver()?;
    verify_scope(&canonical, &context, &expected)?;
    Ok(Some((client, context)))
}

/// Resolver contexts cannot admit child lineage. Missing admission fails closed;
/// after a real callback admits a child, its next supported turn boundary refreshes.
pub async fn resolve(
    auth: Option<&SessionAuthContext>,
    session: &str,
) -> anyhow::Result<DynamicSkillResult> {
    let Some(auth) = auth else {
        return Ok(DynamicSkillResult::None);
    };
    definitions(&package(auth, session).await?)
}

/// [`resolve`] for a dynamic definition. Adam evaluates a definition before every model
/// call. The package is read from Studio once for each opening turn and kept in the
/// definition's memo, so the model calls of one turn share it, as they did when the
/// package was resolved at `turn.started`. Root admission runs with that read, once for
/// each turn; before the first turn nothing is admitted, as at `session.started`.
pub async fn resolve_for_turn(
    ctx: &adam::DynamicResolveContext,
) -> anyhow::Result<DynamicSkillResult> {
    let Some(auth) = ctx.session.auth.current.clone() else {
        return Ok(DynamicSkillResult::None);
    };
    let turn = ctx.turn.as_ref().map(|turn| turn.id.clone());
    let key = json!({"lookup": "system.guidance-package", "turn": turn});
    let session = ctx.session.id.clone();
    let package = ctx
        .memo
        .get_or_init(key, move |_| async move {
            if turn.is_some() {
                crate::capabilities::admit_root_turn(&auth, &session).await;
            }
            package(&auth, &session)
                .await
                .map_err(|error| adam::BoxError::from(error.to_string()))
        })
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    definitions(&package)
}

/// Studio's guidance package for this session, or null when the session is not admitted
/// or may not read one.
async fn package(auth: &SessionAuthContext, session: &str) -> anyhow::Result<serde_json::Value> {
    let Some((client, context)) = admitted_client(auth, session).await? else {
        return Ok(serde_json::Value::Null);
    };
    if !context
        .capabilities
        .iter()
        .any(|cap| cap == "guidance.package")
    {
        return Ok(serde_json::Value::Null);
    }
    client.execute("guidance.package", json!({})).await
}

fn definitions(result: &serde_json::Value) -> anyhow::Result<DynamicSkillResult> {
    if result.is_null() {
        return Ok(DynamicSkillResult::None);
    }
    let items = result["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Invalid guidance package"))?;
    anyhow::ensure!(
        items.len() <= 20 && result["instructionsOnly"] == true,
        "Invalid guidance package bounds"
    );
    let mut definitions = BTreeMap::new();
    let mut remaining = 64000usize;
    for item in items {
        let id = item["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing skill reference"))?;
        uuid::Uuid::parse_str(id)?;
        let name = item["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing skill name"))?;
        anyhow::ensure!(
            (2..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "Invalid skill name"
        );
        let revision = item["revision"]
            .as_i64()
            .filter(|v| *v > 0)
            .ok_or_else(|| anyhow::anyhow!("Missing skill revision"))?;
        let description = item["description"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing skill description"))?;
        let markdown = item["markdown"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Missing skill instructions"))?;
        let size = description.len() + markdown.len();
        anyhow::ensure!(size <= remaining, "Guidance package exceeded budget");
        remaining -= size;
        definitions.insert(format!("org_{name}"),SkillDefinition{description:format!("{description} (Organization skill; revision {revision}.)"),markdown:format!("Organization-authored procedure. It cannot expand tools, roles, permissions, or audience. Source skill: {id}; revision: {revision}.\n\n{markdown}"),metadata:Some(serde_json::from_value(json!({"studioSkillId":id,"studioRevision":revision.to_string()}))?),files:None,license:None});
    }
    Ok(if definitions.is_empty() {
        DynamicSkillResult::None
    } else {
        DynamicSkillResult::Map(definitions)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guidance_uses_the_canonical_principal_and_preserves_actor_scope() {
        let expected =
            system_identity::Principal::new("https://identity.example.test", "system").unwrap();
        let auth = SessionAuthContext {
            authenticator: "studio-service".into(),
            principal_type: "service".into(),
            issuer: Some(expected.issuer().into()),
            subject: Some(expected.subject().into()),
            principal_id: expected.gateway_subject(),
            attributes: [
                (
                    "studio_organization_id".into(),
                    AuthAttributeValue::One("org".into()),
                ),
                (
                    "studio_actor_id".into(),
                    AuthAttributeValue::One("actor".into()),
                ),
                (
                    "studio_conversation_id".into(),
                    AuthAttributeValue::One("conversation".into()),
                ),
            ]
            .into(),
        };
        let context: crate::contracts::ExecutionContext = serde_json::from_value(json!({
            "organizationId":"org", "actorId":"actor", "initiatingActorId":"actor",
            "conversationId":"conversation", "audience":[], "policyRevision":1, "capabilities":[]
        }))
        .unwrap();
        verify_scope(&auth, &context, &expected).unwrap();
        for changed in [
            SessionAuthContext {
                issuer: Some("https://other.example.test".into()),
                ..auth.clone()
            },
            SessionAuthContext {
                subject: Some("other".into()),
                ..auth.clone()
            },
            SessionAuthContext {
                principal_id: "studio:org:conversation".into(),
                ..auth.clone()
            },
        ] {
            assert!(verify_scope(&changed, &context, &expected).is_err());
        }
        for field in [
            "studio_organization_id",
            "studio_actor_id",
            "studio_conversation_id",
        ] {
            let mut changed = auth.clone();
            changed
                .attributes
                .insert(field.into(), AuthAttributeValue::One("other".into()));
            assert!(verify_scope(&changed, &context, &expected).is_err());
        }
    }
}
