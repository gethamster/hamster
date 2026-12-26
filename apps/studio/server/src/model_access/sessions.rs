//! OpenShell obtains short-lived Vertex credentials here; inference bypasses Studio.
use super::*;
use axum::{
    Extension, Form,
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use std::collections::HashMap;

pub(super) async fn issue(
    Extension(config): Extension<Option<config::Config>>,
    Form(form): Form<HashMap<String, String>>,
) -> AppResult<Response> {
    let config = config.ok_or(AppError::Forbidden)?;
    if form.get("grant_type").map(String::as_str) != Some("client_credentials")
        || form.get("client_id") != Some(&config.tenant)
    {
        return Err(AppError::Forbidden);
    }
    let token = form.get("client_secret").ok_or(AppError::Unauthorized)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {token}")
            .parse()
            .map_err(|_| AppError::Unauthorized)?,
    );
    config.authenticate(&headers)?;
    let value = retry_unavailable_once(RETRY_AFTER, || forward("/sessions/vertex", None)).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(value)).into_response())
}

/// The broker answers `503 model_session_unavailable` when its credit check or its Google
/// token source does not answer. Hosted saw a few such seconds at once on 1 Dec 2026, with
/// the calls around them served. One retry after this pause keeps a token refresh from
/// failing on them. Both tries fit the gateway's 30 s token request: each broker call is
/// bounded at 10 s.
const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// `call`, and once more after `pause` when it is unavailable. Any other answer, such as no
/// funds or ended billing, is returned at once.
async fn retry_unavailable_once<T, F, Fut>(pause: std::time::Duration, call: F) -> AppResult<T>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = AppResult<T>>,
{
    match call().await {
        Err(AppError::Unavailable(_)) => {
            tokio::time::sleep(pause).await;
            call().await
        }
        answer => answer,
    }
}

/// The hosted broker; Standalone and local dev name their own with `STUDIO_VERTEX_BROKER_URL`.
const BROKER_ORIGIN: &str = "https://model-broker.platform-models.svc.cluster.local";

/// The broker origin, checked: `https` with any host, or `http` only to a literal loopback
/// address (local dev; the broker does not terminate TLS). A trailing `/` is dropped so the
/// path joins cleanly. `None` for any other value.
fn broker_origin(value: Option<&str>) -> Option<(String, bool)> {
    let origin = value.unwrap_or(BROKER_ORIGIN).trim_end_matches('/');
    let url = url::Url::parse(origin).ok()?;
    if url.path() != "/" || url.query().is_some() || !url.username().is_empty() {
        return None;
    }
    let loopback = match url.host()? {
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
        url::Host::Domain(_) => false,
    };
    match url.scheme() {
        "https" => Some((origin.to_owned(), false)),
        "http" if loopback => Some((origin.to_owned(), true)),
        _ => None,
    }
}

/// Studio's broker authority. A Vertex installation names it `STUDIO_VERTEX_BROKER_AUTHORITY`;
/// any other hosted model provider, such as Bedrock, `STUDIO_MODEL_BROKER_AUTHORITY`.
fn broker_authority(read: impl Fn(&str) -> Option<String>) -> Option<String> {
    read("STUDIO_VERTEX_BROKER_AUTHORITY").or_else(|| read("STUDIO_MODEL_BROKER_AUTHORITY"))
}

/// A request to the model broker with Studio's broker authority, over the platform CA
/// (`STUDIO_VERTEX_BROKER_CA_FILE`), or plain to a loopback broker.
pub(crate) fn broker(path: &str) -> AppResult<reqwest::RequestBuilder> {
    let authority =
        broker_authority(|name| studio_core::env::var(name).ok()).ok_or(AppError::Forbidden)?;
    let (origin, plain) = broker_origin(
        studio_core::env::var("STUDIO_VERTEX_BROKER_URL")
            .ok()
            .as_deref(),
    )
    .ok_or(AppError::Forbidden)?;
    let mut client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10));
    if !plain {
        let ca_file = studio_core::env::var("STUDIO_VERTEX_BROKER_CA_FILE")
            .unwrap_or_else(|_| "/etc/platform/ca.crt".into());
        let ca = std::fs::read(ca_file).map_err(|_| AppError::Forbidden)?;
        for certificate in
            reqwest::Certificate::from_pem_bundle(&ca).map_err(|_| AppError::Forbidden)?
        {
            client = client.add_root_certificate(certificate);
        }
    }
    let client = client.build().map_err(|_| AppError::Forbidden)?;
    Ok(client
        .post(format!("{origin}{path}"))
        .bearer_auth(authority))
}

async fn forward(path: &str, body: Option<&Value>) -> AppResult<Value> {
    let request = broker(path)?;
    let request = if let Some(body) = body {
        request.json(body)
    } else {
        request
    };
    answer(request).await
}

/// The broker's 403 for an instance whose billing has ended carries this as its `error`.
const BILLING_ENDED: &str = "billing_ended";

/// Sends `request` and reads the broker's answer. No funds and ended billing are the
/// broker's word on this instance, so they are not a busy broker to try again.
async fn answer(request: reqwest::RequestBuilder) -> AppResult<Value> {
    let unavailable =
        || AppError::Unavailable("Model credentials are temporarily unavailable.".into());
    let response = request.send().await.map_err(|_| unavailable())?;
    match response.status() {
        reqwest::StatusCode::PAYMENT_REQUIRED => Err(AppError::Invalid(
            "Add funds to start another model session.".into(),
        )),
        reqwest::StatusCode::FORBIDDEN => {
            let body: Value = response.json().await.map_err(|_| unavailable())?;
            if body["error"] == BILLING_ENDED {
                return Err(ModelRefusal::InstallationBillingEnded.into());
            }
            Err(unavailable())
        }
        reqwest::StatusCode::NO_CONTENT => Ok(Value::Null),
        status if status.is_success() => response.json().await.map_err(|_| unavailable()),
        _ => Err(unavailable()),
    }
}

pub(crate) fn usage(span: &Value) {
    if studio_core::env::var("STUDIO_HOSTED_VERTEX_PROVIDER").as_deref() != Ok("1") {
        return;
    }
    let Some(body) = usage_report(span) else {
        return;
    };
    tokio::spawn(async move {
        if forward("/sessions/usage", Some(&body)).await.is_err() {
            tracing::warn!("Model usage reporting failed");
        }
    });
}

/// The usage report for one accepted Vertex inference span. It names no account: the broker
/// charges the installation whose broker authority sends it, so a span cannot point it elsewhere.
fn usage_report(span: &Value) -> Option<Value> {
    let attributes = span["attributes"].as_array()?;
    let value = |key: &str| {
        attributes
            .iter()
            .find(|v| v["key"] == key)
            .map(|v| &v["value"])
    };
    if value("gen_ai.provider.name").and_then(|v| v["stringValue"].as_str())
        != Some("google.vertex.chat")
    {
        return None;
    }
    let tokens = |key: &str| {
        value(key)
            .and_then(|v| v["intValue"].as_str())
            .and_then(|v| v.parse::<u64>().ok())
    };
    let units =
        tokens("gen_ai.usage.input_tokens")?.checked_add(tokens("gen_ai.usage.output_tokens")?)?;
    let time = |key: &str| {
        span[key]
            .as_str()?
            .parse::<i64>()
            .ok()
            .map(chrono::DateTime::from_timestamp_nanos)
    };
    let (start, end) = (time("startTimeUnixNano")?, time("endTimeUnixNano")?);
    let event = Uuid::parse_str(span["traceId"].as_str().unwrap_or_default()).ok()?;
    Some(
        json!({"eventId":event,"units":units,"periodStart":start,"periodEnd":end,"reservationId":null}),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        AppError, ModelRefusal, answer, broker_authority, broker_origin, retry_unavailable_once,
        usage_report,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Hosted AWS sets only the MODEL name; reading only the VERTEX one failed every decision.
    #[test]
    fn the_broker_authority_is_read_under_either_name() {
        let (vertex, model) = (
            "STUDIO_VERTEX_BROKER_AUTHORITY",
            "STUDIO_MODEL_BROKER_AUTHORITY",
        );
        let read = |set: &[&str]| {
            broker_authority(|name| set.contains(&name).then(|| format!("value of {name}")))
        };
        assert_eq!(read(&[model]), Some(format!("value of {model}")));
        assert_eq!(read(&[vertex, model]), Some(format!("value of {vertex}")));
        assert_eq!(read(&[]), None);
    }

    #[tokio::test]
    async fn an_unavailable_broker_is_tried_once_more_and_other_refusals_are_not() {
        let pause = std::time::Duration::ZERO;
        let calls = AtomicU32::new(0);
        let served = retry_unavailable_once(pause, || async {
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Err(AppError::Unavailable("busy".into())),
                _ => Ok(7),
            }
        })
        .await;
        assert_eq!((served.ok(), calls.load(Ordering::SeqCst)), (Some(7), 2));

        let calls = AtomicU32::new(0);
        let unavailable = retry_unavailable_once(pause, || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(AppError::Unavailable("busy".into()))
        })
        .await;
        assert!(matches!(unavailable, Err(AppError::Unavailable(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "no third try");

        let calls = AtomicU32::new(0);
        let unfunded = retry_unavailable_once(pause, || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(AppError::Invalid("Add funds".into()))
        })
        .await;
        assert!(matches!(unfunded, Err(AppError::Invalid(_))));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "no funds is final");
    }

    /// The broker refuses a session for an instance whose billing has ended. The caller reads
    /// that, not a passing fault, and the broker is asked once. Any other 403 is as before.
    #[tokio::test]
    async fn ended_billing_is_named_and_not_tried_again() {
        use axum::{Json, Router, http::StatusCode, routing::post};
        let ended = std::sync::Arc::new(AtomicU32::new(0));
        let seen = ended.clone();
        let app = Router::new()
            .route(
                "/ended",
                post(move || async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error":"billing_ended"})),
                    )
                }),
            )
            .route(
                "/other",
                post(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        Json(json!({"error":"model_session_unavailable"})),
                    )
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let ask = |path: &'static str| {
            let request = client.post(format!("{origin}{path}"));
            async move { answer(request).await }
        };

        let refused = retry_unavailable_once(std::time::Duration::ZERO, || ask("/ended")).await;
        assert!(matches!(
            refused,
            Err(AppError::ModelRefusal(
                ModelRefusal::InstallationBillingEnded
            ))
        ));
        assert_eq!(ended.load(Ordering::SeqCst), 1, "ended billing is final");
        assert!(matches!(ask("/other").await, Err(AppError::Unavailable(_))));
        server.abort();
    }

    #[test]
    fn a_usage_report_names_no_account_a_span_could_choose() {
        let span = json!({"traceId":"0123456789abcdef0123456789abcdef","startTimeUnixNano":"1","endTimeUnixNano":"2",
            "attributes":[{"key":"gen_ai.provider.name","value":{"stringValue":"google.vertex.chat"}},
            {"key":"gen_ai.usage.input_tokens","value":{"intValue":"5"}},
            {"key":"gen_ai.usage.output_tokens","value":{"intValue":"7"}},
            {"key":"app.organization_id","value":{"stringValue":"another-organization"}},
            {"key":"conversation.id","value":{"stringValue":"another-conversation"}}]});
        let report = usage_report(&span).unwrap();
        let mut keys: Vec<_> = report.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "eventId",
                "periodEnd",
                "periodStart",
                "reservationId",
                "units"
            ]
        );
        assert_eq!(report["units"], 12);
        assert!(!report.to_string().contains("another-"));
    }

    #[test]
    fn the_broker_origin_is_https_or_loopback_http() {
        let ok = |v: Option<&str>| broker_origin(v).unwrap();
        assert_eq!(
            ok(None),
            (
                "https://model-broker.platform-models.svc.cluster.local".into(),
                false
            )
        );
        assert_eq!(
            ok(Some("https://127.0.0.1:17324/")),
            ("https://127.0.0.1:17324".into(), false)
        );
        assert_eq!(
            ok(Some("http://127.0.0.1:18324")),
            ("http://127.0.0.1:18324".into(), true)
        );
        assert!(ok(Some("http://[::1]:9")).1);
        for bad in [
            "http://broker.example.com",
            "http://localhost:1",
            "ftp://127.0.0.1",
            "https://h/x",
            "https://u@h",
            "not a url",
        ] {
            assert!(broker_origin(Some(bad)).is_none(), "{bad}");
        }
    }
}
