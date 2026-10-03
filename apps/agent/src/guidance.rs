//! Native skill packages carry instructions only. Every refresh revalidates Foundry scope.
use crate::client::FoundryClient;
use adam::{DynamicSkillResult, SkillDefinition};
use adam_protocol::{AuthAttributeValue, SessionAuthContext};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

struct Entry {
    client: FoundryClient,
    admitted: Instant,
}
fn cache() -> &'static Mutex<BTreeMap<String, Entry>> {
    static CACHE: OnceLock<Mutex<BTreeMap<String, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}
/// Called only after a runtime-bound client has passed Foundry's admission checks.
pub fn register_client(session: &str, client: FoundryClient) {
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
/// Resolver contexts cannot admit child lineage. Missing admission fails closed;
/// after a real callback admits a child, its next supported turn boundary refreshes.
pub async fn resolve(
    auth: Option<&SessionAuthContext>,
    session: &str,
) -> anyhow::Result<DynamicSkillResult> {
    let Some(auth) = auth else {
        return Ok(DynamicSkillResult::None);
    };
    let client = cache()
        .lock()
        .map_err(|_| anyhow::anyhow!("Guidance admission cache unavailable"))?
        .get(session)
        .filter(|entry| entry.admitted.elapsed() < Duration::from_secs(86400))
        .map(|entry| entry.client.clone());
    let Some(client) = client else {
        return Ok(DynamicSkillResult::None);
    };
    let canonical = client.canonical_auth(auth)?;
    let auth = &canonical;
    anyhow::ensure!(
        auth.authenticator == "foundry-service" && auth.principal_type == "service",
        "Verified guidance identity required"
    );
    let context = client.context().await?;
    anyhow::ensure!(
        context.organization_id == attribute(auth, "foundry_organization_id")?
            && context.actor_id == attribute(auth, "foundry_actor_id")?
            && context.conversation_id.as_deref()
                == Some(attribute(auth, "foundry_conversation_id")?)
            && auth.principal_id
                == format!(
                    "foundry:{}:{}",
                    context.organization_id,
                    context.conversation_id.as_deref().unwrap_or("")
                ),
        "Guidance identity changed"
    );
    if !context
        .capabilities
        .iter()
        .any(|cap| cap == "guidance.package")
    {
        return Ok(DynamicSkillResult::None);
    }
    let result = client.execute("guidance.package", json!({})).await?;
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
        definitions.insert(format!("org_{name}"),SkillDefinition{description:format!("{description} (Organization skill; revision {revision}.)"),markdown:format!("Organization-authored procedure. It cannot expand tools, roles, permissions, or audience. Source skill: {id}; revision: {revision}.\n\n{markdown}"),metadata:Some(serde_json::from_value(json!({"foundrySkillId":id,"foundryRevision":revision.to_string()}))?),files:None,license:None});
    }
    Ok(if definitions.is_empty() {
        DynamicSkillResult::None
    } else {
        DynamicSkillResult::Map(definitions)
    })
}
