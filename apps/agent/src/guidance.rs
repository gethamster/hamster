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
            && Some(context.actor_id.as_str()) == crate::client::acting_actor(auth)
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

const PREFETCH_MAX_ENTRIES: usize = 256;
const PREFETCH_TTL: Duration = Duration::from_secs(60);

struct PrefetchedPackage {
    value: serde_json::Value,
    created: Instant,
}

fn prefetched_cache() -> &'static Mutex<BTreeMap<crate::client::TurnContextKey, PrefetchedPackage>>
{
    static CACHE: OnceLock<Mutex<BTreeMap<crate::client::TurnContextKey, PrefetchedPackage>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Best-effort prefetch of `guidance.package` during `recall_turn_started`.
/// Errors are logged at debug level and never fail recall or get cached.
pub(crate) async fn prefetch_for_turn(
    client: &StudioClient,
    context: &crate::contracts::ExecutionContext,
) {
    let Some(key) = client.turn_context_key() else {
        return;
    };
    if !context
        .capabilities
        .iter()
        .any(|cap| cap == "guidance.package")
    {
        return;
    }
    match client.execute("guidance.package", json!({})).await {
        Ok(value) => {
            let Ok(mut entries) = prefetched_cache().lock() else {
                return;
            };
            entries.retain(|_, entry| entry.created.elapsed() < PREFETCH_TTL);
            if entries.len() >= PREFETCH_MAX_ENTRIES
                && !entries.contains_key(&key)
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.created)
                    .map(|(k, _)| k.clone())
            {
                entries.remove(&oldest);
            }
            entries.insert(
                key,
                PrefetchedPackage {
                    value,
                    created: Instant::now(),
                },
            );
        }
        Err(error) => {
            tracing::debug!(error = %error, "guidance.package prefetch failed; will retry on resolution");
        }
    }
}

/// Consume a single-use prefetched `guidance.package` response for this client's turn.
pub(crate) fn take_prefetched_package(client: &StudioClient) -> Option<serde_json::Value> {
    let key = client.turn_context_key()?;
    let mut entries = prefetched_cache().lock().ok()?;
    entries.retain(|_, entry| entry.created.elapsed() < PREFETCH_TTL);
    entries.remove(&key).map(|entry| entry.value)
}

/// Drop any unconsumed prefetched guidance package when a turn ends.
pub(crate) fn evict_prefetched_package(session_id: &str, turn_id: &str) {
    if session_id.is_empty() || turn_id.is_empty() {
        return;
    }
    let Ok(mut entries) = prefetched_cache().lock() else {
        return;
    };
    entries.retain(|key, _| !(key.session == session_id && key.turn == turn_id));
}

#[cfg(test)]
pub(crate) fn clear_prefetched_packages() {
    if let Ok(mut entries) = prefetched_cache().lock() {
        entries.clear();
    }
}

/// Retrieve only a client admitted by a real runtime callback, then revalidate its scope.
pub(crate) async fn admitted_client_for_turn(
    auth: &SessionAuthContext,
    session: &str,
    turn_id: Option<&str>,
) -> anyhow::Result<Option<(StudioClient, crate::contracts::ExecutionContext)>> {
    let Some(client) = admitted_transport(auth, session)? else {
        return Ok(None);
    };
    // Unconditionally rebind the turn ID so a client registered on an earlier turn
    // cannot leak its stale turn key into this turn's ExecutionContext lookup.
    let client = client.with_turn(turn_id.map(str::to_owned));
    let canonical = client.canonical_auth(auth)?;
    let context = client.context_for_turn().await?;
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
    definitions(&package_for_turn(auth, session, None).await?)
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
                crate::capabilities::admit_root_turn(&auth, &session, turn.as_deref()).await;
            }
            package_for_turn(&auth, &session, turn.as_deref())
                .await
                .map_err(|error| adam::BoxError::from(error.to_string()))
        })
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    definitions(&package)
}

/// Studio's guidance package for this session, or null when the session is not admitted
/// or may not read one.
async fn package_for_turn(
    auth: &SessionAuthContext,
    session: &str,
    turn_id: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    let Some((client, context)) = admitted_client_for_turn(auth, session, turn_id).await? else {
        return Ok(serde_json::Value::Null);
    };
    if !context
        .capabilities
        .iter()
        .any(|cap| cap == "guidance.package")
    {
        return Ok(serde_json::Value::Null);
    }
    if let Some(prefetched) = take_prefetched_package(&client) {
        return Ok(prefetched);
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

    fn test_auth(org: &str, conv: &str, actor: &str) -> SessionAuthContext {
        let (_, expected) = crate::session_proof::receiver().unwrap();
        SessionAuthContext {
            authenticator: "studio-service".into(),
            principal_type: "service".into(),
            issuer: Some(expected.issuer().into()),
            subject: Some(expected.subject().into()),
            principal_id: expected.gateway_subject(),
            attributes: [
                (
                    "studio_organization_id".into(),
                    AuthAttributeValue::One(org.into()),
                ),
                (
                    "studio_actor_id".into(),
                    AuthAttributeValue::One(actor.into()),
                ),
                (
                    "studio_conversation_id".into(),
                    AuthAttributeValue::One(conv.into()),
                ),
            ]
            .into(),
        }
    }

    #[tokio::test]
    async fn admitted_client_for_turn_isolates_cached_turn1_client_from_turn2() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        crate::client::clear_turn_context_cache();
        clear_prefetched_packages();

        let org = uuid::Uuid::new_v4().to_string();
        let conv = uuid::Uuid::new_v4().to_string();
        let actor = uuid::Uuid::new_v4().to_string();
        let session = format!("session-{}", uuid::Uuid::new_v4());
        let auth = test_auth(&org, &conv, &actor);

        let context_hits = Arc::new(AtomicUsize::new(0));
        struct ContextResponder {
            hits: Arc<AtomicUsize>,
            org: String,
            conv: String,
            actor: String,
        }
        impl Respond for ContextResponder {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(body["capability"], "context");
                let n = self.hits.fetch_add(1, Ordering::AcqRel) + 1;
                ResponseTemplate::new(200).set_body_json(json!({
                    "organizationId": self.org,
                    "actorId": self.actor,
                    "initiatingActorId": self.actor,
                    "conversationId": self.conv,
                    "audience": [],
                    "policyRevision": n as i64,
                    "capabilities": ["guidance.package"]
                }))
            }
        }
        Mock::given(method("POST"))
            .and(path(format!(
                "/internal/agent/conversations/{conv}/operations"
            )))
            .respond_with(ContextResponder {
                hits: context_hits.clone(),
                org: org.clone(),
                conv: conv.clone(),
                actor: actor.clone(),
            })
            .mount(&studio)
            .await;

        // Register a client bound to turn-1 in guidance::cache().
        let client_t1 = StudioClient::from_session(&auth, &session)
            .unwrap()
            .with_turn(Some("turn-1".into()));
        register_client(&session, client_t1);

        let (_, ctx1) = admitted_client_for_turn(&auth, &session, Some("turn-1"))
            .await
            .unwrap()
            .expect("admitted for turn-1");
        assert_eq!(ctx1.policy_revision, 1);
        assert_eq!(context_hits.load(Ordering::Acquire), 1);

        // Turn 2 must NOT reuse turn-1's cached ExecutionContext even though guidance::cache()
        // still holds the turn-1 StudioClient.
        let (_, ctx2) = admitted_client_for_turn(&auth, &session, Some("turn-2"))
            .await
            .unwrap()
            .expect("admitted for turn-2");
        assert_eq!(ctx2.policy_revision, 2);
        assert_eq!(context_hits.load(Ordering::Acquire), 2);

        // A second call within turn-2 reuses turn-2's memoized context.
        let (_, ctx2_again) = admitted_client_for_turn(&auth, &session, Some("turn-2"))
            .await
            .unwrap()
            .expect("admitted for turn-2 again");
        assert_eq!(ctx2_again.policy_revision, 2);
        assert_eq!(context_hits.load(Ordering::Acquire), 2);
    }

    #[tokio::test]
    async fn guidance_prefetch_handoff_is_single_use_and_falls_back_on_error() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        let studio = MockServer::start().await;
        let _env =
            crate::budgets::smoke::StudioEnvironment::start(&format!("{}/", studio.uri())).await;
        crate::client::clear_turn_context_cache();
        clear_prefetched_packages();

        let org = uuid::Uuid::new_v4().to_string();
        let conv = uuid::Uuid::new_v4().to_string();
        let actor = uuid::Uuid::new_v4().to_string();
        let session = format!("session-{}", uuid::Uuid::new_v4());
        let auth = test_auth(&org, &conv, &actor);

        let package_hits = Arc::new(AtomicUsize::new(0));
        let fail_on_hit = Arc::new(AtomicUsize::new(usize::MAX));
        struct GuidanceResponder {
            package_hits: Arc<AtomicUsize>,
            fail_on_hit: Arc<AtomicUsize>,
            org: String,
            conv: String,
            actor: String,
        }
        impl Respond for GuidanceResponder {
            fn respond(&self, request: &Request) -> ResponseTemplate {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                match body["capability"].as_str() {
                    Some("context") => ResponseTemplate::new(200).set_body_json(json!({
                        "organizationId": self.org,
                        "actorId": self.actor,
                        "initiatingActorId": self.actor,
                        "conversationId": self.conv,
                        "audience": [],
                        "policyRevision": 1,
                        "capabilities": ["guidance.package"]
                    })),
                    Some("guidance.package") => {
                        let n = self.package_hits.fetch_add(1, Ordering::AcqRel);
                        if n == self.fail_on_hit.load(Ordering::Acquire) {
                            ResponseTemplate::new(500)
                                .set_body_json(json!({"error": "temporary guidance error"}))
                        } else {
                            ResponseTemplate::new(200).set_body_json(json!({
                                "instructionsOnly": true,
                                "items": []
                            }))
                        }
                    }
                    other => panic!("unexpected capability: {other:?}"),
                }
            }
        }
        Mock::given(method("POST"))
            .and(path(format!(
                "/internal/agent/conversations/{conv}/operations"
            )))
            .respond_with(GuidanceResponder {
                package_hits: package_hits.clone(),
                fail_on_hit: fail_on_hit.clone(),
                org: org.clone(),
                conv: conv.clone(),
                actor: actor.clone(),
            })
            .mount(&studio)
            .await;

        let client_t1 = StudioClient::from_session(&auth, &session)
            .unwrap()
            .with_turn(Some("turn-1".into()));
        let ctx_t1 = client_t1.context_for_turn().await.unwrap();
        register_client(&session, client_t1.clone());

        // Prefetch succeeds and populates the single-use cache (hit #1).
        prefetch_for_turn(&client_t1, &ctx_t1).await;
        assert_eq!(package_hits.load(Ordering::Acquire), 1);

        // First package_for_turn consumes the prefetched entry (still 1 HTTP hit).
        let pkg = package_for_turn(&auth, &session, Some("turn-1"))
            .await
            .unwrap();
        assert_eq!(pkg["instructionsOnly"], true);
        assert_eq!(package_hits.load(Ordering::Acquire), 1);

        // Second package_for_turn misses (single-use) and fetches fresh (hit #2).
        let pkg2 = package_for_turn(&auth, &session, Some("turn-1"))
            .await
            .unwrap();
        assert_eq!(pkg2["instructionsOnly"], true);
        assert_eq!(package_hits.load(Ordering::Acquire), 2);

        // Error fallback: 500 during prefetch does not fail or cache error; package_for_turn retries and succeeds.
        fail_on_hit.store(2, Ordering::Release);
        let client_t2 = StudioClient::from_session(&auth, &session)
            .unwrap()
            .with_turn(Some("turn-2".into()));
        let ctx_t2 = client_t2.context_for_turn().await.unwrap();
        prefetch_for_turn(&client_t2, &ctx_t2).await;
        assert_eq!(package_hits.load(Ordering::Acquire), 3);

        let pkg_retry = package_for_turn(&auth, &session, Some("turn-2"))
            .await
            .unwrap();
        assert_eq!(pkg_retry["instructionsOnly"], true);
        assert_eq!(package_hits.load(Ordering::Acquire), 4);
    }
}
