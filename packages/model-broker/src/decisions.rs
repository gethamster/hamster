//! Decision-model calls for Studio (TypeSafe's Jev). Studio sends Jev's native request with
//! its broker authority; the broker holds the one platform key and adds it, so no tenant
//! ever holds the key. The default upstream is OpenRouter (feature note §12: Jev through
//! OpenRouter, zero data retention, no router-side fallback); TypeSafe direct is used when
//! only a TypeSafe key is set. Each answered call stores a billing receipt for the calling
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
const TYPESAFE: &str = "https://api.typesafe.ai/v1/systemone";
/// Models a decision may name, as (TypeSafe id, OpenRouter id). Studio may send either; the
/// broker sends the upstream's own. Thresholds in Studio belong to a version, so a moving
/// alias (`jev-latest`, `~typesafe/jev-latest`) is refused.
const MODELS: &[(&str, &str)] = &[("jev-1.14.0", "typesafe/jev-1.14")];
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(5);
/// The operator sets one of these on the broker; OpenRouter wins when both are set. Without
/// either the route answers `not_configured`.
const OPENROUTER_KEY_ENV: &str = "MODEL_BROKER_OPENROUTER_API_KEY";
const TYPESAFE_KEY_ENV: &str = "MODEL_BROKER_TYPESAFE_API_KEY";
/// The response header that names the call's billing receipt, so Studio can keep it with
/// the decision.
pub(crate) const EVENT_HEADER: &str = "x-billing-event-id";
/// The response header that names the upstream that answered: `openrouter` or `typesafe`.
pub(crate) const UPSTREAM_HEADER: &str = "x-decision-upstream";

/// Where a decision call goes, and with which key.
pub(crate) struct Upstream<'a> {
    pub endpoint: &'a str,
    pub key: &'a str,
    pub openrouter: bool,
}

pub(crate) async fn decide(
    State(broker): State<Broker>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let openrouter = std::env::var(OPENROUTER_KEY_ENV).ok();
    let typesafe = std::env::var(TYPESAFE_KEY_ENV).ok();
    let upstream = match (openrouter.as_deref(), typesafe.as_deref()) {
        (Some(key), _) => Some(Upstream {
            endpoint: OPENROUTER,
            key,
            openrouter: true,
        }),
        (None, Some(key)) => Some(Upstream {
            endpoint: TYPESAFE,
            key,
            openrouter: false,
        }),
        (None, None) => None,
    };
    relay(&broker, &headers, &bytes, upstream).await
}

pub(crate) async fn relay(
    broker: &Broker,
    headers: &HeaderMap,
    bytes: &[u8],
    upstream: Option<Upstream<'_>>,
) -> Response {
    let refuse = |status: StatusCode, error: &str| {
        (status, axum::Json(json!({"error": error}))).into_response()
    };
    let Ok(tenant) = crate::sessions::tenant(broker, headers) else {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let Some(upstream) = upstream.filter(|u| {
        (16..=512).contains(&u.key.len()) && u.key.bytes().all(|b| b.is_ascii_graphic())
    }) else {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "not_configured");
    };
    let Some(request) = (bytes.len() <= MAX_INPUT_BYTES)
        .then(|| upstream_body(bytes, upstream.openrouter))
        .flatten()
    else {
        return refuse(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let _capacity = match crate::proxy::throttle(&tenant).await {
        Ok(permit) => permit,
        Err(status) => return refuse(status, "rate_limited"),
    };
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
    let event = match body["usage"]["input_tokens"].as_u64() {
        Some(tokens) if status.is_success() => charge(&tenant, tokens).await,
        _ => None,
    };
    let status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let name = if upstream.openrouter {
        "openrouter"
    } else {
        "typesafe"
    };
    let headers = [("cache-control", "no-store"), (UPSTREAM_HEADER, name)];
    let mut response = (status, headers, axum::Json(body)).into_response();
    if let Some(event) = event.and_then(|e| e.to_string().parse().ok()) {
        response.headers_mut().insert(EVENT_HEADER, event);
    }
    response
}

/// The request the upstream gets: only `model`, `state` and `questions` from the caller, the
/// model as the upstream names it, and on OpenRouter the broker's own routing (zero data
/// retention, no fallback to another provider, which could be a language model). `None`
/// when the body is not a JSON object naming a pinned model, with a state and questions.
fn upstream_body(bytes: &[u8], openrouter: bool) -> Option<Value> {
    let value = serde_json::from_slice::<Value>(bytes).ok()?;
    let model = value["model"].as_str()?;
    let &(typesafe, routed) = MODELS
        .iter()
        .find(|(typesafe, routed)| model == *typesafe || model == *routed)?;
    if !value["state"].is_string() || !value["questions"].is_object() {
        return None;
    }
    let mut body = json!({
        "model": if openrouter { routed } else { typesafe },
        "state": value["state"],
        "questions": value["questions"],
    });
    if openrouter {
        body["provider"] = json!({"zdr": true, "allow_fallbacks": false});
    }
    Some(body)
}

/// Stores the receipt of one answered call for `tenant`: meter `inference`, the input
/// tokens as units (output is free). Delivery is left to the round, so the answer is not
/// held. `None` when the tenant has no billing or no decision outbox, or the receipt could
/// not be stored; the call is answered either way.
async fn charge(tenant: &Tenant, tokens: u64) -> Option<uuid::Uuid> {
    let outbox = tenant.decisions.as_ref()?;
    crate::sessions::billing(tenant).ok()?;
    let event = uuid::Uuid::new_v4();
    let value = receipt(&tenant.binding.id, event, tokens, chrono::Utc::now());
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
    tokens: u64,
    at: chrono::DateTime<chrono::Utc>,
) -> Value {
    json!({"resourceId":resource,"eventId":event,"meter":"inference",
        "connectionOwnership":"platform","units":tokens,"periodStart":at,"periodEnd":at})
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

    fn sent(model: &str, openrouter: bool) -> Value {
        let mut body = json!({"model":model,"state":"s","questions":{"q":{"type":"noul"}}});
        if openrouter {
            body["provider"] = json!({"zdr":true,"allow_fallbacks":false});
        }
        body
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

    async fn call(
        fixture: &crate::tests::Fixture,
        token: &str,
        body: &[u8],
        upstream: Option<Upstream<'_>>,
    ) -> (StatusCode, Option<String>, Value) {
        let response = relay(&fixture.broker, &headers(token), body, upstream).await;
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
        Mock::given(method("POST"))
            .and(path("/api/v1/systemone"))
            .and(header("authorization", format!("Bearer {KEY}").as_str()))
            .and(body_json(sent("typesafe/jev-1.14", true)))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(2)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let openrouter = || {
            Some(Upstream {
                endpoint: &endpoint,
                key: KEY,
                openrouter: true,
            })
        };
        for model in ["jev-1.14.0", "typesafe/jev-1.14"] {
            let (status, event, body) =
                call(&fixture, "authority-only", &request(model), openrouter()).await;
            assert_eq!((status, &body), (StatusCode::OK, &answer()));
            assert!(event.is_some(), "the receipt is named");
        }
        let receipts = pending(directory.path());
        assert_eq!(receipts.len(), 2);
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
                (Some("inference"), Some(1460))
            );
            assert_eq!(receipt["connectionOwnership"], "platform");
        }
        assert_ne!(receipts[0]["eventId"], receipts[1]["eventId"]);
    }

    /// With only a TypeSafe key, OpenRouter's id reaches TypeSafe as TypeSafe's, with no
    /// OpenRouter routing.
    #[tokio::test]
    async fn typesafe_direct_gets_its_own_model_id() {
        let fixture = crate::tests::Fixture::new().await;
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .and(body_json(sent("jev-1.14.0", false)))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer()))
            .expect(1)
            .mount(&upstream)
            .await;
        let endpoint = format!("{}/v1/systemone", upstream.uri());
        let upstream = Upstream {
            endpoint: &endpoint,
            key: KEY,
            openrouter: false,
        };
        let (status, event, _) = call(
            &fixture,
            "authority-only",
            &request("typesafe/jev-1.14"),
            Some(upstream),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            event.is_none(),
            "an instance with no billing stores no receipt"
        );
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
        let endpoint = format!("{}/api/v1/systemone", upstream.uri());
        let openrouter = || {
            Some(Upstream {
                endpoint: &endpoint,
                key: KEY,
                openrouter: true,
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
                openrouter: true,
            });
            let (status, _, body) = call(&fixture, token, &body, upstream).await;
            assert_eq!(status, want, "{body}");
            assert!(!body.to_string().contains(KEY));
        }
    }

    #[tokio::test]
    async fn the_broker_serves_the_route_and_without_a_key_answers_not_configured() {
        use tower::ServiceExt;
        assert!(
            std::env::var(OPENROUTER_KEY_ENV).is_err() && std::env::var(TYPESAFE_KEY_ENV).is_err()
        );
        let fixture = crate::tests::Fixture::new().await;
        let request = axum::http::Request::post("/sessions/typesafe")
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
