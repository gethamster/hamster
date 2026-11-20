//! The public Slack Events API route. It is a path on the existing public host and needs no
//! Studio session: every request is authenticated by the install's Slack signing secret, and
//! the route does one thing, turn a verified event into a queued `slack_events` row. It reads
//! no Studio resource and returns no Studio data (scopes/slack-direct-path-v1.md, section 3).
use super::verify;
use crate::{AppState, error::AppResult};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// Slack event envelopes are small; this leaves room for long messages and blocks.
const BODY_LIMIT: usize = 256 * 1024;
/// How long a signing secret read from the secret store is reused, so an acknowledgement does
/// not wait on the secret store for every event.
const SECRET_TTL: Duration = Duration::from_secs(300);

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/slack/events/{org}",
        post(receive).layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

/// What a verified request asks for.
#[derive(Debug, PartialEq)]
pub(crate) enum Envelope {
    /// Slack checks the Request URL when an admin saves it.
    UrlVerification { challenge: String },
    /// One event to queue, keyed by Slack's own id.
    Event { event_id: String, envelope: Value },
    /// Anything else Slack sends (for example `app_rate_limited`); acknowledged, not queued.
    Other,
}

pub(crate) fn classify(body: &[u8]) -> Option<Envelope> {
    let envelope: Value = serde_json::from_slice(body).ok()?;
    Some(match envelope["type"].as_str()? {
        "url_verification" => Envelope::UrlVerification {
            challenge: envelope["challenge"].as_str()?.to_owned(),
        },
        "event_callback" => {
            let event_id = envelope["event_id"].as_str()?.to_owned();
            if event_id.is_empty() || event_id.len() > 128 {
                return None;
            }
            Envelope::Event { event_id, envelope }
        }
        _ => Envelope::Other,
    })
}

async fn receive(
    State(state): State<AppState>,
    Path(org): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match handle(&state, org, &headers, &body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%org, error = %error, "slack event not accepted");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// `org` names the organization whose active install's signing secret checks the request, so
/// the URL in the manifest stays the same when an admin replaces the app's credentials.
async fn handle(
    state: &AppState,
    org: Uuid,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<Response> {
    // No active install looks the same as a wrong signature to the caller.
    let Some((install, reference)) = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id,signing_secret_reference FROM slack_installs WHERE org_id=$1 AND revoked_at IS NULL",
    )
    .bind(org)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    let secret = signing_secret(install, &reference).await?;
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Err(refused) = verify::check(
        secret.as_bytes(),
        header("x-slack-request-timestamp"),
        header("x-slack-signature"),
        body,
        chrono::Utc::now().timestamp(),
    ) {
        tracing::warn!(%install, ?refused, "slack request refused");
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    match classify(body) {
        None => Ok(StatusCode::BAD_REQUEST.into_response()),
        Some(Envelope::UrlVerification { challenge }) => {
            sqlx::query(
                "UPDATE slack_installs SET verified_at=now(), updated_at=now() WHERE id=$1",
            )
            .bind(install)
            .execute(&state.pool)
            .await?;
            Ok(Json(json!({ "challenge": challenge })).into_response())
        }
        Some(Envelope::Event { event_id, envelope }) => {
            // Saved before Slack gets its answer; Slack's retry of the same event changes nothing.
            let queued = sqlx::query(
                "INSERT INTO slack_events(install_id,event_id,envelope) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(install)
            .bind(&event_id)
            .bind(&envelope)
            .execute(&state.pool)
            .await?;
            tracing::info!(%install, %event_id, replay = queued.rows_affected() == 0, "slack event queued");
            Ok(StatusCode::OK.into_response())
        }
        Some(Envelope::Other) => Ok(StatusCode::OK.into_response()),
    }
}

/// The install's signing secret, reused for [`SECRET_TTL`].
// ponytail: process-local cache; one Studio process per instance today. A replaced secret is a
// new reference, so it is read fresh at once.
async fn signing_secret(install: Uuid, reference: &str) -> AppResult<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((at, secret)) = cache.lock().expect("cache lock").get(reference)
        && at.elapsed() < SECRET_TTL
    {
        return Ok(secret.clone());
    }
    let secret = crate::variables::secret_store::read(install, reference).await?;
    cache
        .lock()
        .expect("cache lock")
        .insert(reference.to_owned(), (Instant::now(), secret.clone()));
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_slack_envelopes() {
        assert_eq!(
            classify(br#"{"type":"url_verification","challenge":"abc","token":"x"}"#),
            Some(Envelope::UrlVerification {
                challenge: "abc".into()
            })
        );
        let event = br#"{"type":"event_callback","event_id":"Ev123","event":{"type":"app_mention","text":"hi"}}"#;
        match classify(event) {
            Some(Envelope::Event { event_id, envelope }) => {
                assert_eq!(event_id, "Ev123");
                assert_eq!(envelope["event"]["type"], "app_mention");
            }
            other => panic!("expected an event, got {other:?}"),
        }
        assert_eq!(
            classify(br#"{"type":"app_rate_limited"}"#),
            Some(Envelope::Other)
        );
        assert_eq!(classify(br#"{"type":"event_callback"}"#), None);
        assert_eq!(
            classify(br#"{"type":"event_callback","event_id":""}"#),
            None
        );
        assert_eq!(classify(b"not json"), None);
    }
}
