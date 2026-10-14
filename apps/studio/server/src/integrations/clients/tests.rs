use super::json_response;
use axum::{Json, Router, body::to_bytes, http::StatusCode, response::IntoResponse, routing::get};
use serde_json::{Value, json};

async fn upstream_error(status: StatusCode, body: Value) -> (StatusCode, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/", get(move || async move { (status, Json(body)) })),
        )
        .await
        .unwrap();
    });
    let response = json_response(reqwest::get(format!("http://{address}/")).await)
        .await
        .unwrap_err()
        .into_response();
    let status = response.status();
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    server.abort();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn ended_agent_session_has_a_distinct_recovery_response() {
    let (status, body) = upstream_error(
        StatusCode::CONFLICT,
        json!({"code":"session_not_active","error":"private upstream detail"}),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(body["code"], "agent_session_ended");
    assert_eq!(
        body["error"],
        "This conversation has ended. Start a new conversation to continue."
    );
}

#[tokio::test]
async fn unconfirmed_agent_errors_preserve_the_original_operation() {
    for (upstream, code, expected) in [
        (
            StatusCode::CONFLICT,
            "session_not_ready",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            StatusCode::CONFLICT,
            "another_conflict",
            StatusCode::CONFLICT,
        ),
        (
            StatusCode::BAD_GATEWAY,
            "session_not_active",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let (status, body) = upstream_error(upstream, json!({"code":code})).await;
        assert_eq!(status, expected);
        assert!(body.get("code").is_none());
    }
}
