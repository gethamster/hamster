//! The exact accepted finish must not need a further inference reservation to close.
use super::*;
use std::sync::LazyLock;

const INVOCATION: &str = "44444444-4444-4444-8444-444444444444";
const GRANT: &str = "55555555-5555-4555-8555-555555555555";
static CURRENT: LazyLock<Mutex<(Value, Value, bool)>> =
    LazyLock::new(|| Mutex::new((Value::Null, Value::Null, false)));

pub(super) async fn operation(
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_issuer(&["adam"]);
    validation.set_audience(&["foundry-tools"]);
    let claims = jsonwebtoken::decode::<Value>(
        headers["x-adam-tool-assertion"].to_str().unwrap(),
        &jsonwebtoken::DecodingKey::from_secret(SECRET.as_bytes()),
        &validation,
    )
    .unwrap()
    .claims;
    assert_eq!(claims["organization_id"], ORGANIZATION);
    assert_eq!(claims["conversation_id"], CONVERSATION);
    assert_eq!(claims["actor_id"], ACTOR);
    assert_eq!(claims["session_id"], "root");
    let current = CURRENT.lock().unwrap();
    if current.2 {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"revoked fixture authority"})),
        );
    }
    let result = match body["capability"].as_str().unwrap() {
        "context" => current.0.clone(),
        "invocation.get" => {
            assert_eq!(body["arguments"]["id"], INVOCATION);
            current.1.clone()
        }
        other => panic!("unexpected completion capability {other}"),
    };
    (StatusCode::OK, Json(result))
}

fn input() -> Value {
    json!({"invocationId":INVOCATION,"operationId":"finish-owning-report",
        "summary":"Supervision is complete; existing work remains blocked and unpublished.",
        "sourceRefs":[{"resourceId":CONVERSATION,"version":7}],"receiptRefs":[]})
}
fn request() -> ModelRequest {
    ModelRequest::new(vec![
        serde_json::from_value(json!({"role":"assistant","content":[{
            "type":"tool-call","toolCallId":"finish-call","toolName":"system_invocation_finish","input":input()
        }]})).unwrap(),
        serde_json::from_value(json!({"role":"tool","content":[{
            "type":"tool-result","toolCallId":"finish-call","toolName":"system_invocation_finish",
            "output":{"type":"json","value":{"invocationId":INVOCATION,"operationId":"finish-owning-report","state":"completion_pending"}}
        }]})).unwrap(),
    ])
}
fn current() -> (Value, Value, bool) {
    let context = json!({"organizationId":ORGANIZATION,"actorId":ACTOR,"initiatingActorId":ACTOR,
        "conversationId":CONVERSATION,"audience":[ACTOR],"projectId":null,"resourceId":CONVERSATION,
        "policyRevision":7,"automationGrantId":GRANT,"externalGrantId":null,
        "capabilities":["invocation.get","invocation.finish"]});
    let mut saved = input();
    saved["policyRevision"] = json!(7);
    saved["audience"] = json!([ACTOR]);
    let record = json!({"id":INVOCATION,"state":"running","orgId":ORGANIZATION,"grantId":GRANT,
        "action":"agent.invoke","workRef":{"conversationId":CONVERSATION,"sessionId":"root","completionRequest":saved}});
    (context, record, false)
}
fn reset(peer: &SharedPeer) {
    let mut ceiling = policy("bounded_calls");
    ceiling["invocationId"] = json!(INVOCATION);
    peer.lock().unwrap().reset(ceiling);
    peer.lock().unwrap().cap = 0;
    *CURRENT.lock().unwrap() = current();
}

pub(super) async fn accepted_finish_closes_without_another_reservation(
    model: &SharedModel,
    peer: &SharedPeer,
) -> anyhow::Result<()> {
    reset(peer);
    let parts = run_request(model, context(None, Some(auth()), None), request()).await?;
    assert!(
        matches!(parts.as_slice(), [Ok(ModelStreamPart::TextStart { .. }), Ok(ModelStreamPart::TextDelta { delta, .. }), Ok(ModelStreamPart::TextEnd { .. }), Ok(ModelStreamPart::Finish { finish_reason: adam::model::FinishReason::Stop, usage, provider_metadata: None })] if *usage == Default::default() && delta == adam_tasks::EMPTY_DELIVERY_SENTINEL)
    );
    assert!(calls(peer, "budget.reserve").is_empty());
    assert!(calls(peer, "budget.settle").is_empty());
    assert!(peer.lock().unwrap().sends.is_empty());
    native_normal_closure(model, peer).await?;

    for (path, bad) in [
        ("/state", json!("failed")),
        ("/grantId", json!("other-grant")),
        ("/workRef/sessionId", json!("other-session")),
        (
            "/workRef/completionRequest/operationId",
            json!("other-operation"),
        ),
        ("/workRef/completionRequest/sourceRefs/0/version", json!(8)),
        ("/workRef/completionRequest/policyRevision", json!(8)),
        ("/workRef/completionRequest/audience", json!([])),
    ] {
        reset(peer);
        *CURRENT.lock().unwrap().1.pointer_mut(path).unwrap() = bad;
        assert!(
            run_request(model, context(None, Some(auth()), None), request())
                .await
                .is_err(),
            "{path}"
        );
        assert!(calls(peer, "budget.reserve").is_empty(), "{path}");
        assert!(peer.lock().unwrap().sends.is_empty(), "{path}");
    }
    for key in ["cancelConfirmed", "nativeRuntimeTerminal"] {
        reset(peer);
        CURRENT.lock().unwrap().1["workRef"][key] = json!(true);
        assert!(
            run_request(model, context(None, Some(auth()), None), request())
                .await
                .is_err(),
            "{key}"
        );
        assert!(calls(peer, "budget.reserve").is_empty());
    }
    reset(peer);
    CURRENT.lock().unwrap().2 = true;
    assert!(
        run_request(model, context(None, Some(auth()), None), request())
            .await
            .is_err()
    );
    assert!(calls(peer, "budget.reserve").is_empty());
    reset(peer);
    let mut aborted = request();
    let token = adam::CancelToken::new();
    token.cancel();
    aborted.abort = Some(token);
    assert!(
        run_request(model, context(None, Some(auth()), None), aborted)
            .await
            .is_err()
    );
    assert!(calls(peer, "budget.reserve").is_empty());
    reset(peer);
    peer.lock().unwrap().policy["deadlineUnixMs"] = json!(1);
    assert!(
        run_request(model, context(None, Some(auth()), None), request())
            .await
            .is_err()
    );
    assert!(calls(peer, "budget.reserve").is_empty());

    // Unrelated, malformed and error-shaped history must follow the ordinary metered path.
    for (path, bad) in [
        ("/messages/1/content/0/toolCallId", json!("other-call")),
        ("/messages/1/content/0/output/value/state", json!("running")),
        (
            "/messages/1/content/0/output/value/invocationId",
            json!("other-invocation"),
        ),
        ("/messages/1/content/0/output/type", json!("error-json")),
        (
            "/messages/1/content/0/output/value",
            json!({"invocationId":INVOCATION,"operationId":"finish-owning-report","state":"completion_pending","isError":true}),
        ),
        (
            "/messages/1/content/0/output/value",
            json!({"invocationId":INVOCATION,"operationId":"finish-owning-report","state":"completion_pending","error":"failed fixture"}),
        ),
        ("/messages/0/content/0/input/sourceRefs", json!([])),
    ] {
        reset(peer);
        let mut value = json!({"messages":request().messages});
        *value.pointer_mut(path).unwrap() = bad;
        let altered = ModelRequest::new(serde_json::from_value(value["messages"].clone())?);
        assert!(
            run_request(model, context(None, Some(auth()), None), altered)
                .await
                .is_err(),
            "{path}"
        );
        assert_eq!(calls(peer, "budget.reserve").len(), 1, "{path}");
        assert!(peer.lock().unwrap().sends.is_empty());
    }
    reset(peer);
    let mut later = request();
    later
        .messages
        .push(ModelMessage::user_text("new unrelated work"));
    assert!(
        run_request(model, context(None, Some(auth()), None), later)
            .await
            .is_err()
    );
    assert_eq!(calls(peer, "budget.reserve").len(), 1);
    Ok(())
}

async fn native_normal_closure(model: &SharedModel, peer: &SharedPeer) -> anyhow::Result<()> {
    use adam_harness::{HarnessSession, SessionAgent, ToolLoopHarness, ToolLoopHarnessConfig};
    reset(peer);
    let reference = reference_for_id("openai/native-budget-fixture");
    let ctx = context(None, Some(auth()), None);
    ctx.lock().set(
        &adam::context::keys::STATIC_MODEL_REFERENCE_KEY,
        Some(reference.clone()),
    );
    let resolved = model.clone();
    let resolve = Arc::new(move |_, _| {
        let model = resolved.clone();
        Box::pin(async move { Ok(model) })
            as adam::BoxFuture<'static, adam_harness::HarnessResult<SharedModel>>
    });
    let captured = Arc::new(Mutex::new(Vec::new()));
    let events = captured.clone();
    let mut config = ToolLoopHarnessConfig::new(
        adam_protocol::RunMode::Conversation,
        Default::default(),
        resolve,
    );
    config.handle_event = Some(Arc::new(move |event, _| {
        events
            .lock()
            .unwrap()
            .push(serde_json::to_value(event).unwrap());
        Box::pin(async { Ok(()) })
    }));
    let session = HarnessSession {
        session_id: "root".into(),
        continuation_token: "accepted-maintenance-report".into(),
        agent: SessionAgent {
            model_reference: Some(reference),
            ..Default::default()
        },
        history: request().messages,
        compaction: adam_harness::CompactionConfig {
            threshold: 100_000,
            recent_window_size: 10,
            ..Default::default()
        },
        state: Some(serde_json::from_value(json!({"eve.harness.emission":{
            "sessionStarted":true,"turnId":"turn_0","sequence":0,"stepIndex":3
        }}))?),
        ..Default::default()
    };
    let before = session.history.clone();
    let result =
        adam::context::scoped(ctx, ToolLoopHarness::new(config).run_step(session, None)).await?;
    assert!(
        result.next.is_park(),
        "{:?}; {:?}",
        result.next,
        captured.lock().unwrap()
    );
    assert_eq!(result.session.history, before);
    let events = captured.lock().unwrap();
    let completed = events
        .iter()
        .position(|event| event["type"] == "turn.completed")
        .expect("native normal turn completion");
    let waiting = events
        .iter()
        .position(|event| event["type"] == "session.waiting")
        .expect("native normal waiting");
    assert!(completed < waiting);
    assert_eq!(events[waiting]["data"]["wait"], "next-user-message");
    assert!(!events.iter().any(|event| matches!(
        event["type"].as_str(),
        Some("turn.failed" | "session.failed" | "turn.cancelled")
    )));
    assert!(calls(peer, "budget.reserve").is_empty());
    assert!(calls(peer, "budget.settle").is_empty());
    assert!(peer.lock().unwrap().sends.is_empty());
    Ok(())
}
