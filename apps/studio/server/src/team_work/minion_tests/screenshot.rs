//! The screenshots a delivery's coding session captured reach the thread through the active
//! minion's `team.delivery_screenshot`, whether or not the thread has a pull request, and the
//! minion is never offered `team.screenshot`.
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
    let operate = |capability: &str, arguments: Value| {
        let request = Request::post(format!(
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
            json!({"capability":capability,"arguments":arguments}).to_string(),
        ));
        let app = app.clone();
        async move { anyhow::Ok(app.oneshot(request?).await?) }
    };
    // An agent of a release before e55432c6b offers `thread_screenshot` and `walkthrough_base`
    // only when this list holds `team.screenshot` (`capabilities.rs` at e55432c6b^, lines
    // 378-380 and 538-551).
    let context = operate("context", json!({})).await?;
    assert_eq!(context.status(), StatusCode::OK);
    let context: Value =
        serde_json::from_slice(&axum::body::to_bytes(context.into_body(), usize::MAX).await?)?;
    let offered = context["capabilities"].as_array().unwrap();
    assert!(
        offered.contains(&json!("team.delivery_screenshot")),
        "{offered:?}"
    );
    assert!(!offered.contains(&json!("team.screenshot")), "{offered:?}");

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.resize(2048, 9);
    let item = |operation: &str, index: u64, caption: &str, side: &str| {
        json!({"operationId":operation,"index":index,"kind":"image","caption":caption,
            "side":side,"data":base64::engine::general_purpose::STANDARD.encode(&png)})
    };
    for (index, side) in [(0, "before"), (1, "after")] {
        let response = operate(
            "team.delivery_screenshot",
            item(
                &format!("round-2:screenshot:1:{index}"),
                index,
                &format!("Settings, {side} the change"),
                side,
            ),
        )
        .await?;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the delivery agent attaches screenshot {index}"
        );
    }
    let old_tool = operate(
        "team.screenshot",
        item("walkthrough:2", 2, "From an old agent", "after"),
    )
    .await?;
    assert_eq!(
        old_tool.status(),
        StatusCode::FORBIDDEN,
        "the minion may not call team.screenshot"
    );
    // The label shape of earlier agents would land at index 1 as "The final commit".
    let labelled = operate(
        "team.delivery_screenshot",
        json!({"operationId":"round-2:label","label":"after",
            "data":base64::engine::general_purpose::STANDARD.encode(&png)}),
    )
    .await?;
    assert_eq!(
        labelled.status(),
        StatusCode::BAD_REQUEST,
        "the delivery operation takes only the item shape"
    );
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
        "both images are on the thread's read, paired, and the refused one is not"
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
