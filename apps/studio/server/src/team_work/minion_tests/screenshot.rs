//! The screenshots a delivery's coding session captured reach the thread through the active
//! minion's `team.screenshot`, whether or not the thread has a pull request.
use super::*;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use base64::Engine;
use tower::ServiceExt;

/// The thread has no pull request (its repository is Studio's own Git, or has none): the
/// images go to the thread all the same, with their captions and Before / After sides, and
/// only its readers can fetch them.
#[allow(clippy::too_many_arguments)]
pub(super) async fn without_a_pull_request(
    state: &AppState,
    org: Uuid,
    thread: Uuid,
    conversation: Uuid,
    actor: Uuid,
    grant: Uuid,
    outsider: Uuid,
    binding: Uuid,
    generation: &Value,
    (key, bearer): (&str, &str),
) -> anyhow::Result<()> {
    let app = crate::router(state.clone());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(2048, 9);
    for (index, side) in [(0, "before"), (1, "after")] {
        let arguments = json!({"operationId":format!("round-2:screenshot:{index}"),"index":index,
            "kind":"image","caption":format!("Settings, {side} the change"),"side":side,
            "data":base64::engine::general_purpose::STANDARD.encode(&png)});
        let response = app
            .clone()
            .oneshot(
                Request::post(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("content-type", "application/json")
                .header(
                    "x-adam-tool-assertion",
                    assertion(key, org, conversation, actor, grant),
                )
                .header("authorization", format!("Bearer {bearer}"))
                .header(BINDING_HEADER, binding.to_string())
                .body(Body::from(
                    json!({"capability":"team.screenshot","arguments":arguments}).to_string(),
                ))?,
            )
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the delivery agent attaches screenshot {index}"
        );
    }
    let shown = status(state, actor, org, thread).await?;
    assert!(shown["pullRequest"].is_null(), "{}", shown["pullRequest"]);
    let attached: Vec<&Value> = shown["screenshots"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|shot| &shot["generation"] == generation)
        .collect();
    assert_eq!(
        attached
            .iter()
            .map(|shot| (&shot["index"], &shot["caption"], &shot["side"]))
            .collect::<Vec<_>>(),
        [
            (
                &json!(0),
                &json!("Settings, before the change"),
                &json!("before")
            ),
            (
                &json!(1),
                &json!("Settings, after the change"),
                &json!("after")
            ),
        ],
        "both images are on the thread's read, paired"
    );
    let attached: Uuid = attached[0]["id"].as_str().unwrap().parse()?;
    let fetch = |user_id: Uuid| {
        super::super::super::screenshot::download(
            axum::extract::State(state.clone()),
            crate::auth::CurrentUser {
                user_id,
                session_id: Uuid::new_v4(),
            },
            axum::extract::Path((thread, attached)),
        )
    };
    let served = fetch(actor)
        .await
        .map_err(|error| anyhow::anyhow!("a thread reader fetches it: {error:?}"))?;
    let served = axum::body::to_bytes(served.into_body(), usize::MAX).await?;
    assert_eq!(served.as_ref(), png.as_slice(), "the stored bytes, exactly");
    assert!(
        matches!(fetch(outsider).await, Err(AppError::NotFound)),
        "a person who cannot read the thread cannot fetch it"
    );
    Ok(())
}
