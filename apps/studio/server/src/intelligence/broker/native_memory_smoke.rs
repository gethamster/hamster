//! Exercise the actual native callback transport and automation capability ceiling.
use super::*;
pub(super) async fn exercise(state: &AppState, context: &ExecutionContext) -> anyhow::Result<()> {
    let conversation = context.conversation_id.unwrap();
    let grant = context.automation_grant_id.unwrap();
    let original: String =
        sqlx::query_scalar("SELECT action FROM intelligence_automation_grants WHERE id=$1")
            .bind(grant)
            .fetch_one(&state.pool)
            .await?;
    for (capability, session, expected, action) in [
        (
            "context",
            "native-routine-smoke",
            StatusCode::OK,
            "agent.invoke",
        ),
        (
            "context",
            "native-routine-smoke",
            StatusCode::OK,
            "work.submit",
        ),
        (
            "context",
            "native-routine-smoke",
            StatusCode::OK,
            "work.feedback",
        ),
        (
            "context",
            "native-routine-smoke",
            StatusCode::OK,
            "knowledge.read",
        ),
        (
            "workspace.action.build",
            "native-routine-smoke",
            StatusCode::FORBIDDEN,
            "work.submit",
        ),
        (
            "workspace.action.answer_question",
            "native-routine-smoke",
            StatusCode::FORBIDDEN,
            "agent.invoke",
        ),
        (
            "memory.recall",
            "native-routine-smoke",
            StatusCode::OK,
            "agent.invoke",
        ),
        (
            "automation.get",
            "native-routine-smoke",
            StatusCode::FORBIDDEN,
            "agent.invoke",
        ),
        (
            "memory.remember",
            "native-routine-smoke",
            StatusCode::FORBIDDEN,
            "agent.invoke",
        ),
        (
            "memory.recall",
            "unbound-root",
            StatusCode::FORBIDDEN,
            "agent.invoke",
        ),
    ] {
        // Synthetic grant changes exercise the actual signed context action ceiling.
        sqlx::query("UPDATE intelligence_automation_grants SET action=$2 WHERE id=$1")
            .bind(grant)
            .bind(action)
            .execute(&state.pool)
            .await?;
        let now = Utc::now().timestamp();
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
            &json!({"iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,
            "sub":format!("studio:{}:{}",context.organization_id,conversation),
            "organization_id":context.organization_id,"actor_id":context.actor_id,
            "conversation_id":conversation,"session_id":session}),
            &jsonwebtoken::EncodingKey::from_secret(
                studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
            ),
        )?;
        let response = crate::intelligence::router()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/internal/agent/conversations/{conversation}/operations"
                    ))
                    .header("content-type", "application/json")
                    .header("x-adam-tool-assertion", token)
                    .header(
                        "authorization",
                        format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                    )
                    .body(Body::from(
                        json!({"capability":capability,"arguments":{"limit":20}}).to_string(),
                    ))?,
            )
            .await?;
        assert_eq!(
            response.status(),
            expected,
            "native automation {capability} must use the actual transport ceiling"
        );
        if expected == StatusCode::OK {
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
            if capability == "context" {
                let capabilities = body["capabilities"].as_array().unwrap();
                assert_eq!(
                    capabilities.iter().any(|v| v == "workspace.action.build"),
                    matches!(action, "agent.invoke" | "work.submit")
                );
                assert_eq!(
                    capabilities
                        .iter()
                        .any(|v| v == "workspace.action.answer_question"),
                    action == "agent.invoke"
                );
                assert!(
                    !body["capabilities"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|v| v == "automation.get"),
                    "An admitted invocation must not expose another conversation’s human-request lookup"
                );
            } else {
                assert_eq!(body["items"], json!([]));
            }
        }
    }
    sqlx::query("UPDATE intelligence_automation_grants SET action=$2 WHERE id=$1")
        .bind(grant)
        .bind(original)
        .execute(&state.pool)
        .await?;
    let invocation: Uuid = sqlx::query_scalar("SELECT id FROM intelligence_invocations WHERE grant_id=$1 AND work_ref->>'conversationId'=$2 AND work_ref->>'sessionId'='native-routine-smoke'")
        .bind(grant).bind(conversation.to_string()).fetch_one(&state.pool).await?;
    for read_only in [json!(false), json!("true"), json!(true)] {
        sqlx::query("UPDATE intelligence_invocations SET arguments=arguments || jsonb_build_object('readOnly',$2::jsonb) WHERE id=$1")
            .bind(invocation).bind(&read_only).execute(&state.pool).await?;
        let (status, body) = native(state, context, "context", json!({"readOnly":false})).await?;
        if read_only.is_string() {
            assert_eq!(status, StatusCode::BAD_REQUEST);
            continue;
        }
        assert_eq!(status, StatusCode::OK);
        let caps = body["capabilities"].as_array().unwrap();
        for mutation in [
            "workspace.command",
            "knowledge.publish",
            "guidance.put",
            "organization.create_project",
        ] {
            assert_eq!(
                caps.iter().any(|v| v == mutation),
                !read_only.as_bool().unwrap()
                    && crate::intelligence::automation_permits("agent.invoke", mutation)
            );
            if read_only == true {
                let (status, _) = native(
                    state,
                    context,
                    mutation,
                    json!({"action":"build","readOnly":false}),
                )
                .await?;
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "Server-frozen readOnly must deny {mutation} even if model requests false"
                );
            }
        }
        if read_only == true {
            assert!(caps.iter().any(|v| v == "invocation.finish"));
            assert!(!caps.iter().any(|v| v == "workspace.action.build"));
            assert_eq!(
                native(state, context, "invocation.get", json!({"id":invocation}))
                    .await?
                    .0,
                StatusCode::OK
            );
            assert_eq!(
                native(
                    state,
                    context,
                    "invocation.get",
                    json!({"id":Uuid::new_v4()})
                )
                .await?
                .0,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                native(state, context, "memory.recall", json!({"limit":20}))
                    .await?
                    .0,
                StatusCode::OK
            );
        }
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_model_calls")
            .fetch_one(&state.pool)
            .await?,
        0
    );
    Ok(())
}

pub(super) async fn native(
    state: &AppState,
    context: &ExecutionContext,
    capability: &str,
    arguments: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let conversation = context.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,"sub":format!("studio:{}:{}",context.organization_id,conversation),"organization_id":context.organization_id,"actor_id":context.actor_id,"conversation_id":conversation,"session_id":"native-routine-smoke"}),
        &jsonwebtoken::EncodingKey::from_secret(
            studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("content-type", "application/json")
                .header("x-adam-tool-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":capability,"arguments":arguments}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let value = serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await?)?;
    Ok((status, value))
}
