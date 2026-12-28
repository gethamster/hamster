//! Decision-model calls for Studio (TypeSafe's Jev). Studio sends Jev's native request with
//! its broker authority; the broker holds the one platform key and adds it, so no tenant
//! ever holds the key. The upstream is OpenRouter (feature note §12: Jev through OpenRouter,
//! zero data retention, no router-side fallback); no instance calls OpenRouter or TypeSafe
//! itself. Each answered call stores a billing receipt for the calling
//! instance, which the delivery round sends to the billing authority.
use crate::{
    config::Tenant,
    outbox::{Outbox, Settled},
    proxy::Broker,
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};
use tokio::time::Instant;

const OPENROUTER: &str = "https://openrouter.ai/api/v1/systemone";
/// Models a decision may name, as (TypeSafe id, OpenRouter id). Studio may send either; the
/// broker sends OpenRouter's. Thresholds in Studio belong to a version, so a moving
/// alias (`jev-latest`, `~typesafe/jev-latest`) is refused.
const MODELS: &[(&str, &str)] = &[("jev-1.14.0", "typesafe/jev-1.14")];
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
/// The platform key: Hamster pays OpenRouter, so each call is credit-checked and billed.
const OPENROUTER_KEY_ENV: &str = "MODEL_BROKER_OPENROUTER_API_KEY";
/// An install's own key (Standalone, local dev): the operator pays OpenRouter, so a call has
/// no credit check and no receipt, like a team key. Used only on a broker with no platform key
/// and no billing authority; otherwise the route answers `not_configured`, and a tenant with an
/// `openrouter` connection is left out.
const INSTALL_KEY_ENV: &str = "MODEL_BROKER_INSTALL_OPENROUTER_API_KEY";
/// A long-lived broker secret, generated once and never rotated with any OpenRouter key, that
/// keys each tenant's anonymous OpenRouter app id. Without it (or shorter than 32 visible
/// bytes) calls carry no attribution headers and the broker warns once; decisions still work.
const SALT_ENV: &str = "MODEL_BROKER_ATTRIBUTION_SALT";
/// The response header that names the call's billing receipt, so Studio can keep it with
/// the decision.
pub(crate) const EVENT_HEADER: &str = "x-billing-event-id";
/// The request header that carries a team's own OpenRouter key. With it, the broker uses that
/// key instead of the platform key; the team pays OpenRouter, so there is no credit check and
/// no receipt.
pub(crate) const TEAM_KEY_HEADER: &str = "x-openrouter-key";
/// The request header that carries the call's attribution as a JSON object. It is a header, not
/// a body field, so a broker from before attribution, which forwards the body as sent, never
/// sends it upstream.
pub(crate) const ATTRIBUTION_HEADER: &str = "x-decision-attribution";
/// The response header that names the upstream that answered: `openrouter`.
pub(crate) const UPSTREAM_HEADER: &str = "x-decision-upstream";

/// Where a decision call goes, and with which key.
pub(crate) struct Upstream<'a> {
    pub endpoint: &'a str,
    pub key: &'a str,
    /// The platform key: credit-checked and charged. An install key is not.
    pub billed: bool,
}

/// The broker's own key and whether its calls are billed. Never infers "unbilled" from a
/// missing billing setting: the install key must be named, and is refused next to a platform
/// key or a billing authority, so a hosted broker cannot give free calls by mistake.
fn own_key(
    platform: Option<String>,
    install: Option<String>,
    billing_url: bool,
) -> Option<(String, bool)> {
    match (platform, install) {
        (Some(key), None) => Some((key, true)),
        (None, Some(key)) if !billing_url => Some((key, false)),
        (None, None) => None,
        _ => {
            tracing::warn!(
                "{INSTALL_KEY_ENV} is set beside a platform key or a billing authority; no OpenRouter call uses either key"
            );
            None
        }
    }
}

/// [`own_key`] from the broker's environment.
fn configured_key() -> Option<(String, bool)> {
    own_key(
        std::env::var(OPENROUTER_KEY_ENV).ok(),
        std::env::var(INSTALL_KEY_ENV).ok(),
        std::env::var_os("MODEL_SESSION_BILLING_URL").is_some(),
    )
}

/// The key of an `openrouter` connection's model calls, and whether they are billed: the
/// same rule as for a decision call.
pub(crate) fn model_key() -> anyhow::Result<(crate::contract::ProviderCredential, bool)> {
    let (key, billed) = configured_key()
        .filter(|(key, _)| usable(key))
        .ok_or_else(|| anyhow::anyhow!("invalid OpenRouter key configuration"))?;
    Ok((crate::contract::ProviderCredential(key), billed))
}
fn usable(key: &str) -> bool {
    (16..=512).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
}
pub(crate) fn platform_headers(tenant: &str) -> reqwest::header::HeaderMap {
    attribution_headers(std::env::var(SALT_ENV).ok().as_deref(), tenant)
}
pub(crate) async fn decide(
    State(broker): State<Broker>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let own = configured_key();
    let upstream = own.as_ref().map(|(key, billed)| Upstream {
        endpoint: OPENROUTER,
        key,
        billed: *billed,
    });
    let salt = std::env::var(SALT_ENV).ok();
    relay(&broker, &headers, &bytes, upstream, salt.as_deref()).await
}

pub(crate) async fn relay(
    broker: &Broker,
    headers: &HeaderMap,
    bytes: &[u8],
    upstream: Option<Upstream<'_>>,
    salt: Option<&str>,
) -> Response {
    let refuse = |status: StatusCode, error: &str| {
        (status, axum::Json(json!({"error": error}))).into_response()
    };
    let Ok(tenant) = crate::sessions::tenant(broker, headers) else {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let team = match headers.get(TEAM_KEY_HEADER).map(|v| v.to_str()) {
        None => None,
        Some(Ok(key)) if usable(key) => Some(key),
        Some(_) => return refuse(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    let endpoint = upstream.as_ref().map_or(OPENROUTER, |u| u.endpoint);
    let upstream = match team {
        Some(key) => Some(Upstream {
            endpoint,
            key,
            billed: false,
        }),
        None => upstream.filter(|u| usable(u.key)),
    };
    let Some(upstream) = upstream else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "not_configured");
    };
    if team.is_none() && !upstream.billed && tenant.billing.is_some() {
        tracing::warn!(tenant = %tenant.binding.id, "{INSTALL_KEY_ENV} is set for a billed tenant; decision calls answer not_configured");
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "not_configured");
    }
    let attribution = match headers.get(ATTRIBUTION_HEADER).map(|v| v.to_str()) {
        None => attribution(&Value::Null),
        Some(Ok(text)) => serde_json::from_str(text)
            .ok()
            .as_ref()
            .and_then(attribution),
        Some(Err(_)) => None,
    };
    let (Some(request), Some(attribution)) = (
        (bytes.len() <= MAX_INPUT_BYTES)
            .then(|| upstream_body(bytes))
            .flatten(),
        attribution,
    ) else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let _capacity = match crate::proxy::throttle(&tenant) {
        Ok(permit) => permit,
        Err(status) => return refuse(status, "rate_limited"),
    };
    if upstream.billed
        && let Err((status, error)) = gate(&tenant).await
    {
        return refuse(status, error);
    }
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    let Some(client) = CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
    else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    };
    let response = match client
        .post(upstream.endpoint)
        .bearer_auth(upstream.key)
        .headers(attribution_headers(salt, &tenant.binding.id))
        .json(&request)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return refuse(StatusCode::BAD_GATEWAY, "upstream_unavailable"),
    };
    let status = response.status();
    let body = match response.bytes().await {
        Ok(body) if body.len() <= MAX_OUTPUT_BYTES => body,
        _ => return refuse(StatusCode::BAD_GATEWAY, "upstream_unavailable"),
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return refuse(StatusCode::BAD_GATEWAY, "upstream_unavailable");
    };
    let event = match nanos(&body["usage"]) {
        _ if !upstream.billed => None,
        Some(nanos) if status.is_success() => charge(&tenant, nanos, attribution).await,
        None if status.is_success() => {
            tracing::warn!(tenant = %tenant.binding.id, "An answered decision call reported no usage; the call needs reconciliation");
            None
        }
        _ => None,
    };
    let status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let headers = [
        ("cache-control", "no-store"),
        (UPSTREAM_HEADER, "openrouter"),
    ];
    let mut response = (status, headers, axum::Json(body)).into_response();
    if let Some(event) = event.and_then(|e| e.to_string().parse().ok()) {
        response.headers_mut().insert(EVENT_HEADER, event);
    }
    response
}

/// HMAC-SHA256 (RFC 2104). The broker has no HMAC dependency; this is the whole construction.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// The tenant's anonymous OpenRouter app id: 16 hex characters of HMAC-SHA256(salt, tenant id).
/// Stable per tenant across OpenRouter key rotations; names no tenant, organization or project,
/// and no one without the salt can link it to a tenant id. On Standalone and local dev the
/// tenant id is the install's own, so this is an opaque install id.
fn app_id(salt: &str, tenant: &str) -> String {
    hex::encode(&hmac_sha256(salt.as_bytes(), tenant.as_bytes())[..8])
}

/// The attribution headers for `tenant`, or none (one warning per process) without a usable
/// salt: a missing salt costs attribution, never a decision.
fn attribution_headers(salt: Option<&str>, tenant: &str) -> reqwest::header::HeaderMap {
    match salt.filter(|s| s.len() >= 32 && s.bytes().all(|b| b.is_ascii_graphic())) {
        Some(salt) => app_headers(&app_id(salt, tenant)),
        None => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    "{SALT_ENV} is missing or too short; OpenRouter calls carry no app attribution"
                )
            });
            reqwest::header::HeaderMap::new()
        }
    }
}

/// OpenRouter's app attribution for one tenant (openrouter.ai/docs/app-attribution): the
/// referer is the app's identity, so each tenant is its own app; `hidden` keeps a new app out
/// of the public rankings, marketplace and app pages.
fn app_headers(id: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in [
        ("http-referer", format!("https://{id}.apps.tryhamster.com/")),
        ("x-openrouter-title", format!("tenant-{id}")),
        ("x-openrouter-app-visibility", "hidden".to_owned()),
    ] {
        if let Ok(value) = value.parse() {
            headers.insert(name, value);
        }
    }
    headers
}

/// The instance's prepaid credits allow a call, checked exactly as for a Vertex session. No
/// credit is `402 payment_required`, credit that running calls hold `429 credit_held`, ended
/// billing `403 billing_ended`, any other refusal `403 billing_refused`, and no billing
/// authority, or one that does not answer, `503 billing_unavailable`. In each case nothing is
/// sent upstream or charged.
// ponytail: one authority round trip per call; cache an allow for a few seconds per tenant if
// it shows in decision latency.
async fn gate(tenant: &Tenant) -> Result<(), (StatusCode, &'static str)> {
    use crate::authority::BillingDenied;
    crate::sessions::credits(tenant).await.map_err(|denied| {
        let error = match denied {
            BillingDenied::NoCredit => "payment_required",
            BillingDenied::CreditHeld => crate::contract::CLASS_CREDIT_HELD,
            BillingDenied::Ended => crate::contract::CLASS_BILLING_ENDED,
            BillingDenied::Refused => "billing_refused",
            BillingDenied::Unavailable => "billing_unavailable",
        };
        (denied.status(), error)
    })
}

/// The request OpenRouter gets: only `model`, `state` and `questions` from the caller, the
/// model as OpenRouter names it, and the broker's own routing (zero data retention, no
/// fallback to another provider, which could be a language model). `None` when the body is
/// not a JSON object naming a pinned model, with a state and questions.
fn upstream_body(bytes: &[u8]) -> Option<Value> {
    let value = serde_json::from_slice::<Value>(bytes).ok()?;
    let model = value["model"].as_str()?;
    let &(_, routed) = MODELS
        .iter()
        .find(|(typesafe, routed)| model == *typesafe || model == *routed)?;
    if !value["state"].is_string() || !value["questions"].is_object() {
        return None;
    }
    Some(json!({
        "model": routed,
        "state": value["state"],
        "questions": value["questions"],
        "provider": {"zdr": true, "allow_fallbacks": false},
    }))
}

/// The caller's tags for the receipt (the attribution header): `organization`, `project`, `channel` and `tier`, each a
/// string of 1 to 512 bytes or absent. A Studio from before attribution sends none, so every tag is null.
/// Any other key, or any other value, is malformed.
fn attribution(value: &Value) -> Option<Value> {
    const TAGS: [&str; 4] = ["organization", "project", "channel", "tier"];
    let empty = serde_json::Map::new();
    let tags = match value {
        Value::Null => &empty,
        Value::Object(tags) => tags,
        _ => return None,
    };
    if tags.keys().any(|key| !TAGS.contains(&key.as_str())) {
        return None;
    }
    let mut out = serde_json::Map::new();
    for tag in TAGS {
        let tag_value = match &tags.get(tag) {
            None | Some(Value::Null) => Value::Null,
            Some(Value::String(text)) if (1..=512).contains(&text.len()) => json!(text),
            Some(_) => return None,
        };
        out.insert(tag.into(), tag_value);
    }
    Some(Value::Object(out))
}

/// What the call cost, in billionths of a USD: OpenRouter's `usage.cost`, else the
/// input tokens at Jev 1.14's catalog price. `None` when the answer reports neither.
fn nanos(usage: &Value) -> Option<u64> {
    // OpenRouter catalog, typesafe/jev-1.14 (snapshot typesafe/jev-1.14-20261014), 24 Nov 2026:
    // $0.000000042 per input token, output free.
    const NANOS_PER_INPUT_TOKEN: u64 = 42;
    match usage["cost"].as_f64() {
        Some(cost) if (0.0..1_000.0).contains(&cost) => Some((cost * 1e9).round() as u64),
        _ => usage["input_tokens"]
            .as_u64()
            .and_then(|tokens| tokens.checked_mul(NANOS_PER_INPUT_TOKEN)),
    }
}

/// Stores the receipt of one answered call for `tenant`: meter `decision`, the cost in
/// billionths of a USD as units, and the caller's attribution. Delivery is left to the round,
/// so the answer is not held. `None` when the tenant has no decision outbox or the receipt could not be stored;
/// the call is answered either way.
async fn charge(tenant: &Tenant, nanos: u64, attribution: Value) -> Option<uuid::Uuid> {
    let Some(outbox) = tenant.decisions.as_ref() else {
        tracing::warn!(tenant = %tenant.binding.id, "A billed decision call has no receipt outbox; the call needs reconciliation");
        return None;
    };
    let event = uuid::Uuid::new_v4();
    let value = receipt(
        &tenant.binding.id,
        event,
        nanos,
        attribution,
        chrono::Utc::now(),
    );
    match outbox
        .put(&event.to_string(), &value, |existing| existing == &value)
        .await
    {
        Ok(()) => Some(event),
        Err(_) => {
            tracing::warn!(tenant = %tenant.binding.id, %event, "Decision billing receipt could not be stored; the call needs reconciliation");
            None
        }
    }
}

/// The billing authority's usage record: exactly its fields.
fn receipt(
    resource: &str,
    event: uuid::Uuid,
    nanos: u64,
    attribution: Value,
    at: chrono::DateTime<chrono::Utc>,
) -> Value {
    json!({"resourceId":resource,"eventId":event,"meter":"decision",
        "connectionOwnership":"platform","units":nanos,"periodStart":at,"periodEnd":at,
        "attribution":attribution})
}

/// Where a tenant's decision receipts wait: beside its completion receipts under the
/// broker's outbox root, else beside its billing receipts.
pub(crate) fn directory(
    tenant_id: &str,
    billing: Option<&Path>,
    root: Option<&Path>,
) -> Option<PathBuf> {
    match root {
        Some(root) => Some(
            root.join("decisions")
                .join(format!("{:x}", Sha256::digest(tenant_id.as_bytes()))),
        ),
        None => billing.map(|billing| billing.join("decisions")),
    }
}

pub(crate) fn open(
    dir: &Path,
    tenant: &str,
    outboxes: &crate::outbox::Outboxes,
) -> anyhow::Result<std::sync::Arc<Outbox>> {
    // Removed once delivered: the billing authority records an event id once, and archived
    // receipts would fill the broker's small outbox volume.
    outboxes.get(dir, tenant, Settled::Remove)
}

/// Sends the tenant's stored decision receipts to its billing authority, until `until`.
pub(crate) async fn deliver_pending(tenant: &Tenant, until: Instant) {
    let (Some(outbox), Ok(billing)) = (&tenant.decisions, crate::sessions::billing(tenant)) else {
        return;
    };
    let delivered = outbox
        .flush(
            |receipt| receipt["resourceId"] == tenant.binding.id.as_str(),
            |receipt| async move {
                let _: Value = billing
                    .post("/api/internal/billing/usage", &receipt)
                    .await?;
                Ok(())
            },
            until,
        )
        .await;
    if let Err(error) = delivered
        && !crate::authority::is_refusal(&error)
    {
        tracing::warn!("Decision billing receipt delivery requires retry");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::sync::Arc;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path},
    };

    const KEY: &str = "upstream-test-key-0123456789";
    const SALT: &str = "attribution-test-salt-0123456789abcdef";

    fn headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        headers
    }

    fn request(model: &str) -> Vec<u8> {
        serde_json::to_vec(
            &json!({"model":model,"state":"s","questions":{"q":{"type":"noul"}},
            // A caller's own routing never reaches the upstream.
            "provider":{"allow_fallbacks":true,"order":["anyone"]}}),
        )
        .unwrap()
    }

    fn sent(model: &str) -> Value {
        json!({"model":model,"state":"s","questions":{"q":{"type":"noul"}},
            "provider":{"zdr":true,"allow_fallbacks":false}})
    }

    fn answer() -> Value {
        json!({"id":"gen-dec-1","model":"typesafe/jev-1.14-20261014","provider":"TypeSafe",
            "answers":{"q":{"type":"noul","noul":0.9}},
            "usage":{"input_tokens":1460,"output_tokens":20,"cost":0.0000613}})
    }

    /// The fixture's tenant, billed by `billing` with decision receipts in `directory`.
    fn billed(fixture: &crate::tests::Fixture, billing: &MockServer, directory: &Path) {
        let table = fixture.broker.table();
        let tenant = &table.tenants[0];
        let mut copy = Tenant::fixture(&tenant.binding.id, fixture.studio.uri());
        copy.billing = Some(Arc::new(crate::billing::Billing {
            authority: crate::authority::Authority {
                client: reqwest::Client::new(),
                base: billing.uri(),
                token: zeroize::Zeroizing::new("billing-fixture".into()),
            },
            outbox: Arc::new(Outbox::open(directory.join("billing"), Settled::Archive).unwrap()),
            tenant: tenant.binding.id.clone(),
        }));
        copy.decisions = Some(Arc::new(
            Outbox::open(directory.join("decisions"), Settled::Remove).unwrap(),
        ));
        *fixture.broker.state.write().unwrap() = Arc::new(crate::reload::State {
            table: Arc::new(crate::config::Table {
                inputs: Default::default(),
                tenants: vec![Arc::new(copy)],
                skipped: Vec::new(),
            }),
            rejected_sha256: None,
        });
    }

    /// The instance has credits: the billing authority allows a model session.
    async fn credits(billing: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/model-session"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"allowed":true})))
            .mount(billing)
            .await;
    }

    async fn call(
        fixture: &crate::tests::Fixture,
        token: &str,
        body: &[u8],
        upstream: Option<Upstream<'_>>,
    ) -> (StatusCode, Option<String>, Value) {
        send(fixture, headers(token), body, upstream).await
    }

    /// As Studio calls: its authority and the call's attribution.
    fn tagged(tags: &Value) -> HeaderMap {
        let mut headers = headers("authority-only");
        headers.insert(ATTRIBUTION_HEADER, tags.to_string().parse().unwrap());
        headers
    }

    async fn send(
        fixture: &crate::tests::Fixture,
        headers: HeaderMap,
        body: &[u8],
        upstream: Option<Upstream<'_>>,
    ) -> (StatusCode, Option<String>, Value) {
        let response = relay(&fixture.broker, &headers, body, upstream, Some(SALT)).await;
        let status = response.status();
        if status.is_success() {
            assert!(response.headers().contains_key(UPSTREAM_HEADER));
        }
        let event = response
            .headers()
            .get(EVENT_HEADER)
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, event, serde_json::from_slice(&bytes).unwrap())
    }

    fn pending(directory: &Path) -> Vec<Value> {
        std::fs::read_dir(directory.join("decisions"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap())
            .collect()
    }

    /// Studio's pinned TypeSafe id reaches OpenRouter as OpenRouter's id, with zero data
    /// retention, no fallback and the platform key only; the answer comes back as sent, and a
    /// receipt for the calling instance waits with the call's input tokens.
    #[tokio::test]
    async fn a_decision_reaches_openrouter_pinned_without_fallback_and_stores_a_receipt() {
        let fixture = crate::tests::Fixture::new().await;
        let (upstream, billing) = (MockServer::start().await, MockServer::start().await);
        let directory = tempfile::tempdir().unwrap();
        billed(&fixture, &billing, directory.path());
        credits(&billing).await;
        Mock::given(method("POST"))
            .and(path("/api/v1/systemone"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .and(body_json(sent("typesafe/jev-1.14")))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(2)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let openrouter = || {
            Some(Upstream {
                endpoint: &endpoint,
                key: KEY,
                billed: true,
            })
        };
        // Studio's call carries its four tags; a Studio from before attribution sends none.
        let tags = json!({"organization":"org-1","project":"project-1","channel":"C1","tier":"ambient_engagement"});
        for (headers, model) in [
            (tagged(&tags), "jev-1.14.0"),
            (headers("authority-only"), "typesafe/jev-1.14"),
        ] {
            let (status, event, body) =
                send(&fixture, headers, &request(model), openrouter()).await;
            assert_eq!((status, &body), (StatusCode::OK, &answer()));
            assert!(event.is_some(), "the receipt is named");
        }
        let mut receipts = pending(directory.path());
        assert_eq!(receipts.len(), 2);
        receipts.sort_by_key(|r| r["attribution"]["tier"].is_null());
        assert_eq!(receipts[0]["attribution"], tags);
        assert_eq!(
            receipts[1]["attribution"],
            json!({"organization":null,"project":null,"channel":null,"tier":null})
        );
        for receipt in &receipts {
            let mut keys: Vec<&str> = receipt
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "attribution",
                    "connectionOwnership",
                    "eventId",
                    "meter",
                    "periodEnd",
                    "periodStart",
                    "resourceId",
                    "units"
                ],
                "exactly the billing authority's fields"
            );
            assert_eq!(receipt["resourceId"], "one");
            assert_eq!(
                (receipt["meter"].as_str(), receipt["units"].as_u64()),
                (Some("decision"), Some(61_300)),
                "OpenRouter's usage.cost ($0.0000613) in billionths of a USD"
            );
            assert_eq!(receipt["connectionOwnership"], "platform");
        }
        assert_ne!(receipts[0]["eventId"], receipts[1]["eventId"]);
    }

    /// Cost is OpenRouter's `usage.cost`; without it, the input tokens at the catalog price.
    /// Attribution is four strings of 1 to 512 bytes or nothing; anything else is refused.
    #[test]
    fn cost_and_attribution() {
        assert_eq!(
            nanos(&json!({"cost":0.0000613,"input_tokens":1})),
            Some(61_300)
        );
        assert_eq!(nanos(&json!({"input_tokens":1460})), Some(61_320));
        assert_eq!(nanos(&json!({"cost":-1.0})), None);
        assert_eq!(nanos(&json!({})), None);
        let tags = attribution(&json!({"tier":"addressee"})).unwrap();
        assert_eq!(tags["tier"], "addressee");
        assert!(tags["organization"].is_null());
        for bad in [
            json!("org"),
            json!({"user":"u1"}),
            json!({"channel":""}),
            json!({"channel":7}),
            json!({"channel":"x".repeat(513)}),
        ] {
            assert!(attribution(&bad).is_none(), "{bad}");
        }
    }

    /// Malformed attribution is refused before anything goes upstream or is charged.
    #[tokio::test]
    async fn malformed_attribution_never_reaches_openrouter() {
        let fixture = crate::tests::Fixture::new().await;
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(0)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let mut headers = headers("authority-only");
        headers.insert(ATTRIBUTION_HEADER, "not json".parse().unwrap());
        let upstream = Upstream {
            endpoint: &endpoint,
            key: KEY,
            billed: true,
        };
        let (status, _, body) =
            send(&fixture, headers, &request("jev-1.14.0"), Some(upstream)).await;
        assert_eq!(
            (status, body),
            (StatusCode::BAD_REQUEST, json!({"error":"invalid_request"}))
        );
    }

    /// A team's own OpenRouter key replaces the platform key, with no credit check and no
    /// receipt: the team pays OpenRouter. A malformed team key is refused before any call.
    #[tokio::test]
    async fn a_team_key_is_used_instead_and_never_charged() {
        let fixture = crate::tests::Fixture::new().await;
        let (upstream, billing) = (MockServer::start().await, MockServer::start().await);
        let directory = tempfile::tempdir().unwrap();
        billed(&fixture, &billing, directory.path());
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/model-session"))
            .respond_with(ResponseTemplate::new(409))
            .expect(0)
            .mount(&billing)
            .await;
        let team = "team-openrouter-key-0123456789";
        Mock::given(method("POST"))
            .and(path("/api/v1/systemone"))
            .and(header("authorization", format!("Bearer {team}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(1)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        for (key, want) in [(team, StatusCode::OK), ("short", StatusCode::BAD_REQUEST)] {
            let mut headers = headers("authority-only");
            headers.insert(TEAM_KEY_HEADER, key.parse().unwrap());
            let response = relay(
                &fixture.broker,
                &headers,
                &request("jev-1.14.0"),
                Some(Upstream {
                    endpoint: &endpoint,
                    key: KEY,
                    billed: true,
                }),
                // No salt: no attribution, the call still goes through.
                None,
            )
            .await;
            assert_eq!(response.status(), want);
            assert!(response.headers().get(EVENT_HEADER).is_none());
        }
        assert!(pending(directory.path()).is_empty(), "nothing is charged");
        billing.verify().await;
    }

    /// An install's own key (Standalone, local dev) reaches OpenRouter with no credit check
    /// and no receipt, though the tenant has a receipt directory. The same key on a billed
    /// tenant, or beside a platform key or a billing authority, is refused.
    #[tokio::test]
    async fn an_install_key_is_never_charged_and_never_beside_billing() {
        let fixture = crate::tests::Fixture::new().await;
        let directory = tempfile::tempdir().unwrap();
        let table = fixture.broker.table();
        let tenant_id = table.tenants[0].binding.id.clone();
        let mut copy = Tenant::fixture(&tenant_id, fixture.studio.uri());
        copy.decisions = Some(Arc::new(
            Outbox::open(directory.path().join("decisions"), Settled::Remove).unwrap(),
        ));
        *fixture.broker.state.write().unwrap() = Arc::new(crate::reload::State {
            table: Arc::new(crate::config::Table {
                inputs: Default::default(),
                tenants: vec![Arc::new(copy)],
                skipped: Vec::new(),
            }),
            rejected_sha256: None,
        });
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/systemone"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .and(body_json(sent("typesafe/jev-1.14")))
            .and(header("x-openrouter-app-visibility", "hidden"))
            .and(header(
                "x-openrouter-title",
                format!("tenant-{}", app_id(SALT, &tenant_id)).as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(1)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let install = || {
            Some(Upstream {
                endpoint: &endpoint,
                key: KEY,
                billed: false,
            })
        };
        let (status, event, body) = call(
            &fixture,
            "authority-only",
            &request("jev-1.14.0"),
            install(),
        )
        .await;
        assert_eq!((status, event), (StatusCode::OK, None), "{body}");
        assert!(pending(directory.path()).is_empty(), "nothing is charged");

        // A billed tenant never runs on the install key.
        let billing = MockServer::start().await;
        billed(&fixture, &billing, directory.path());
        let (status, _, body) = call(
            &fixture,
            "authority-only",
            &request("jev-1.14.0"),
            install(),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body, json!({"error":"not_configured"}));
        upstream.verify().await;

        let key = |v: &str| Some(v.to_owned());
        assert_eq!(own_key(key("p"), None, true), Some(("p".into(), true)));
        assert_eq!(own_key(None, key("i"), false), Some(("i".into(), false)));
        assert_eq!(own_key(key("p"), key("i"), false), None);
        assert_eq!(own_key(None, key("i"), true), None);
        assert_eq!(own_key(None, None, false), None);
    }

    /// Credits are checked before every call, as for a Vertex session. An instance whose
    /// credits are spent (a refusal), whose billing authority is down, or that has no billing
    /// authority never reaches OpenRouter and is never charged.
    #[tokio::test]
    async fn no_credits_or_no_billing_never_reaches_openrouter() {
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(0)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let openrouter = || {
            Some(Upstream {
                endpoint: &endpoint,
                key: KEY,
                billed: true,
            })
        };
        // No billing authority at all.
        let unbilled = crate::tests::Fixture::new().await;
        let (status, event, body) = call(
            &unbilled,
            "authority-only",
            &request("jev-1.14.0"),
            openrouter(),
        )
        .await;
        assert_eq!((status, event), (StatusCode::SERVICE_UNAVAILABLE, None));
        assert_eq!(body, json!({"error":"billing_unavailable"}));
        for (answer, code, want, error) in [
            (402, "", StatusCode::PAYMENT_REQUIRED, "payment_required"),
            (
                409,
                "no_credit",
                StatusCode::PAYMENT_REQUIRED,
                "payment_required",
            ),
            (
                409,
                "credit_held",
                StatusCode::TOO_MANY_REQUESTS,
                "credit_held",
            ),
            (
                409,
                "",
                StatusCode::SERVICE_UNAVAILABLE,
                "billing_unavailable",
            ),
            (403, "billing_ended", StatusCode::FORBIDDEN, "billing_ended"),
            (
                403,
                "another_reason",
                StatusCode::FORBIDDEN,
                "billing_refused",
            ),
            (
                500,
                "billing_ended",
                StatusCode::SERVICE_UNAVAILABLE,
                "billing_unavailable",
            ),
        ] {
            let fixture = crate::tests::Fixture::new().await;
            let billing = MockServer::start().await;
            let directory = tempfile::tempdir().unwrap();
            billed(&fixture, &billing, directory.path());
            Mock::given(method("POST"))
                .and(path("/api/internal/billing/model-session"))
                .and(body_json(json!({"resourceId":"one"})))
                .respond_with(ResponseTemplate::new(answer).set_body_json(json!({"code":code})))
                .expect(1)
                .mount(&billing)
                .await;
            let (status, event, body) = call(
                &fixture,
                "authority-only",
                &request("jev-1.14.0"),
                openrouter(),
            )
            .await;
            assert_eq!((status, event), (want, None));
            assert_eq!(body, json!({"error":error}));
            assert!(pending(directory.path()).is_empty(), "nothing is charged");
            billing.verify().await;
        }
    }

    /// A receipt the authority does not take stays and is sent again as stored, so the
    /// authority's replay check (same event, period and units) holds; once taken it is never
    /// sent again. An upstream refusal is never charged.
    #[tokio::test]
    async fn a_receipt_is_delivered_once_as_stored_and_a_refused_call_is_free() {
        let fixture = crate::tests::Fixture::new().await;
        let (upstream, billing) = (MockServer::start().await, MockServer::start().await);
        let directory = tempfile::tempdir().unwrap();
        billed(&fixture, &billing, directory.path());
        credits(&billing).await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let openrouter = || {
            Some(Upstream {
                endpoint: &endpoint,
                key: KEY,
                billed: true,
            })
        };
        let refused = Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(402)
                    .set_body_json(json!({"error":{"code":402,"message":"no credits"}})),
            )
            .mount_as_scoped(&upstream)
            .await;
        let (status, event, _) = call(
            &fixture,
            "authority-only",
            &request("jev-1.14.0"),
            openrouter(),
        )
        .await;
        assert_eq!((status, event), (StatusCode::PAYMENT_REQUIRED, None));
        drop(refused);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .mount(&upstream)
            .await;
        call(
            &fixture,
            "authority-only",
            &request("jev-1.14.0"),
            openrouter(),
        )
        .await;
        let stored = pending(directory.path());
        assert_eq!(stored.len(), 1);
        let table = fixture.broker.table();
        let tenant = &table.tenants[0];
        let later = || Instant::now() + Duration::from_secs(60);
        let down = Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount_as_scoped(&billing)
            .await;
        deliver_pending(tenant, later()).await;
        drop(down);
        assert_eq!(pending(directory.path()), stored, "kept as stored");
        Mock::given(method("POST"))
            .and(path("/api/internal/billing/usage"))
            .and(header("authorization", "Bearer billing-fixture"))
            .and(body_json(stored[0].clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"recorded":true})))
            .expect(1)
            .mount(&billing)
            .await;
        deliver_pending(tenant, later()).await;
        deliver_pending(tenant, later()).await;
        assert!(pending(directory.path()).is_empty());
        billing.verify().await;
    }

    #[tokio::test]
    async fn unknown_callers_unpinned_models_and_a_missing_key_never_reach_the_upstream() {
        let fixture = crate::tests::Fixture::new().await;
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let good = request("jev-1.14.0");
        for (token, body, key, want) in [
            (
                "someone-else",
                good.clone(),
                Some(KEY),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "authority-only",
                good.clone(),
                None,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "authority-only",
                good.clone(),
                Some("short"),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (
                "authority-only",
                request("jev-latest"),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                request("~typesafe/jev-latest"),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                request("typesafe/jev-1.14.0"),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                request("jev-1.14"),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                b"not json".to_vec(),
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
            (
                "authority-only",
                vec![b' '; MAX_INPUT_BYTES + 1],
                Some(KEY),
                StatusCode::BAD_REQUEST,
            ),
        ] {
            let upstream = key.map(|key| Upstream {
                endpoint: &endpoint,
                key,
                billed: true,
            });
            let (status, _, body) = call(&fixture, token, &body, upstream).await;
            assert_eq!(status, want, "{body}");
            assert!(!body.to_string().contains(KEY));
        }
    }

    /// One real call to OpenRouter with the platform key, a billing stub that allows it, and
    /// Studio's tags: Jev answers, and the receipt is the call's actual `usage.cost`.
    #[tokio::test]
    #[ignore = "requires MODEL_BROKER_OPENROUTER_API_KEY; makes one paid OpenRouter call"]
    async fn live_openrouter_decision() {
        let key = std::env::var(OPENROUTER_KEY_ENV).unwrap();
        let fixture = crate::tests::Fixture::new().await;
        let billing = MockServer::start().await;
        let directory = tempfile::tempdir().unwrap();
        billed(&fixture, &billing, directory.path());
        credits(&billing).await;
        let body = json!({"model":"jev-1.14.0",
            "state":"#eng: Alice: does anyone know why the Stripe webhook retries twice?",
            "questions":{"rel":{"type":"noul","instructions":"Is the conversation about payments?","criteria":{"true":"It is about payments.","false":"It is not about payments."}}}});
        let tags = json!({"organization":"live","project":"live","channel":"C-live","tier":"ambient_engagement"});
        let upstream = Upstream {
            endpoint: OPENROUTER,
            key: &key,
            billed: true,
        };
        let (status, event, answer) = send(
            &fixture,
            tagged(&tags),
            &serde_json::to_vec(&body).unwrap(),
            Some(upstream),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(event.is_some(), "{answer}");
        let receipt = &pending(directory.path())[0];
        let cost = answer["usage"]["cost"]
            .as_f64()
            .expect("OpenRouter reports usage.cost");
        assert_eq!(receipt["units"].as_u64(), Some((cost * 1e9).round() as u64));
        assert_eq!(receipt["attribution"]["channel"], "C-live");
        println!("answer: {answer}\nreceipt: {receipt}");
    }

    #[tokio::test]
    async fn the_broker_serves_the_route_and_without_a_key_answers_not_configured() {
        use tower::ServiceExt;
        assert!(std::env::var(OPENROUTER_KEY_ENV).is_err());
        let fixture = crate::tests::Fixture::new().await;
        let request = axum::http::Request::post("/sessions/decision")
            .header("authorization", "Bearer authority-only")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(request("jev-1.14.0")))
            .unwrap();
        let response = fixture
            .broker
            .clone()
            .router()
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = to_bytes(response.into_body(), 1 << 16).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":"not_configured"})
        );
    }

    /// The app id is HMAC-SHA256 (RFC 4231 case 2), stable per tenant whatever the OpenRouter
    /// key, differs between tenants and salts, and names neither; the headers carry only it and
    /// the hidden flag. Without a usable salt there are no headers.
    #[test]
    fn the_openrouter_app_is_anonymous_per_tenant_and_hidden() {
        assert_eq!(
            hex::encode(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let id = app_id(SALT, "team-acme-1234");
        assert_eq!(id, app_id(SALT, "team-acme-1234"));
        assert_ne!(id, app_id(SALT, "team-other-5678"));
        assert_ne!(
            id,
            app_id("another-salt-0123456789abcdef01234", "team-acme-1234")
        );
        assert!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        let headers = attribution_headers(Some(SALT), "team-acme-1234");
        assert_eq!(headers.len(), 3);
        assert_eq!(headers["x-openrouter-app-visibility"], "hidden");
        assert_eq!(
            headers["http-referer"],
            format!("https://{id}.apps.tryhamster.com/").as_str()
        );
        for value in headers.values() {
            let value = value.to_str().unwrap();
            assert!(
                !value.contains("acme") && !value.contains("salt"),
                "{value}"
            );
        }
        assert!(attribution_headers(None, "team-acme-1234").is_empty());
        assert!(attribution_headers(Some("short"), "team-acme-1234").is_empty());
    }

    #[test]
    fn decision_receipts_wait_in_their_own_directory() {
        let root = Path::new("/var/lib/outbox");
        let dir = directory("one", None, Some(root)).unwrap();
        assert!(dir.starts_with("/var/lib/outbox/decisions"));
        assert_ne!(
            Some(dir),
            crate::completions::directory("one", None, Some(root))
        );
        assert_eq!(
            directory("one", Some(Path::new("/run/billing")), None),
            Some(PathBuf::from("/run/billing/decisions"))
        );
        assert_eq!(directory("one", None, None), None);
    }
}
