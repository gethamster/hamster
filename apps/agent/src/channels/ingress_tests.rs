//! Public Adam SDK dispatch + owning HTTP fixture. No live Slack, provider or inbox-engine claim.
use super::*;
use adam::channel::{
    runtime::{EventStream, ResolvedContinuation, RunHandle, RunInput, Runtime},
    session::{SessionHandleMetadata, create_session},
};
use adam_protocol::{GetEventStreamOptions, SessionCommand, SessionCommandResult};
use std::sync::{Arc, Mutex};

struct NativeSurface {
    fence: Arc<Mutex<Value>>,
    sends: Mutex<Vec<SendCommand>>,
}
#[async_trait::async_trait]
impl Runtime for NativeSurface {
    async fn create_session(&self, _: RunInput) -> Result<RunHandle, adam::BoxError> {
        panic!("Ingress cannot create a replacement");
    }
    async fn dispatch_continuation(
        &self,
        _: &str,
        _: SessionCommand,
    ) -> Result<SessionCommandResult, adam::BoxError> {
        panic!("Ingress must retain exact session");
    }
    async fn dispatch_session(
        &self,
        id: &str,
        command: SessionCommand,
    ) -> Result<SessionCommandResult, adam::BoxError> {
        let SessionCommand::Send(send) = command else {
            panic!("Unexpected mutation");
        };
        let stored = self.fence.lock().unwrap();
        assert_eq!(
            stored["sessionId"], id,
            "Owning fence must precede native effect"
        );
        assert_eq!(
            stored["delivery"],
            serde_json::to_value(&send.delivery).unwrap()
        );
        assert_eq!(stored["commandId"], send.delivery_id.as_deref().unwrap());
        assert_ne!(
            send.delivery_id.as_deref(),
            send.delivery.as_ref().map(|d| d.delivery_id.as_str()),
            "SDK stream identity is distinct from caller command identity"
        );
        let result = SessionCommandResult::Send(SessionSendCommandResult::Accepted {
            session_id: id.into(),
            delivery_id: send.delivery.as_ref().map(|d| d.delivery_id.clone()),
        });
        self.sends.lock().unwrap().push(send);
        Ok(result)
    }
    async fn resolve_continuation(
        &self,
        _: &str,
    ) -> Result<Option<ResolvedContinuation>, adam::BoxError> {
        panic!("No replacement owner lookup");
    }
    async fn get_event_stream(
        &self,
        _: &str,
        _: GetEventStreamOptions,
    ) -> Result<EventStream, adam::BoxError> {
        panic!("Owner reads history in Foundry");
    }
    async fn get_stream_tail_index(&self, _: &str) -> Result<i64, adam::BoxError> {
        panic!("Owner reads history in Foundry");
    }
}
struct Environment(Vec<(&'static str, Option<String>)>);
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, prior) in &self.0 {
            unsafe {
                match prior {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

#[tokio::test]
async fn sdk_slack_dispatch_preserves_precommitted_metadata_and_never_replays_effect() {
    let fence = Arc::new(Mutex::new(Value::Null));
    let stored = fence.clone();
    let app = axum::Router::new().route(
        "/internal/agent/broker",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let stored = stored.clone();
                async move {
                    let mut validation =
                        jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
                    validation.set_issuer(&["system-agent"]);
                    validation.set_audience(&["foundry-broker"]);
                    let claims = jsonwebtoken::decode::<Value>(
                        headers
                            .get("x-system-broker-assertion")
                            .unwrap()
                            .to_str()
                            .unwrap(),
                        &jsonwebtoken::DecodingKey::from_secret(
                            b"fixture-only-broker-assertion-key-32bytes",
                        ),
                        &validation,
                    )
                    .unwrap()
                    .claims;
                    assert_eq!(claims["runtime_url"], "http://localhost:17521/");
                    assert_eq!(claims["application_id"], "system-agent");
                    assert_eq!(claims["application_revision"], "synthetic-package-b");
                    assert_eq!(body["capability"], "channel.dispatching");
                    let mut args = body["arguments"].clone();
                    let mut original = stored.lock().unwrap();
                    let allowed = original.is_null();
                    if allowed {
                        *original = args.clone();
                    }
                    args["sendAllowed"] = json!(allowed);
                    axum::Json(args)
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _environment = Environment(
        [
            "ADAM_FOUNDRY_TOOLS_URL",
            "ADAM_FOUNDRY_SERVICE_SECRET",
            "ADAM_PUBLIC_URL",
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
        ]
        .into_iter()
        .map(|k| (k, std::env::var(k).ok()))
        .collect(),
    );
    unsafe {
        std::env::set_var("ADAM_PUBLIC_URL", "http://localhost:17521/");
        std::env::set_var(
            "ADAM_FOUNDRY_ORGANIZATION_EXECUTION_JSON",
            json!({
                "synthetic-org":{"applicationId":"system-agent","revision":"synthetic-package-b"},
            })
            .to_string(),
        );
        std::env::set_var("ADAM_FOUNDRY_TOOLS_URL", format!("http://{address}"));
        std::env::set_var(
            "ADAM_FOUNDRY_SERVICE_SECRET",
            "fixture-only-broker-assertion-key-32bytes",
        );
    }
    let runtime = Arc::new(NativeSurface {
        fence: fence.clone(),
        sends: Mutex::new(Vec::new()),
    });
    let session = create_session(
        "original-native-session",
        runtime.clone(),
        SessionHandleMetadata::default(),
    );
    let auth = SessionAuthContext {
        authenticator: "foundry-service".into(),
        principal_type: "service".into(),
        principal_id: "fixture".into(),
        subject: None,
        issuer: None,
        attributes: Default::default(),
    };
    let binding = json!({"id":"original-ingress-command","sessionId":session.id});
    let first = dispatch(
        &session,
        "original-ingress-command",
        auth.clone(),
        UserContent::text("fixture"),
        vec![],
        binding.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        first["deliveryId"],
        fence.lock().unwrap()["delivery"]["deliveryId"]
    );
    assert!(
        dispatch(
            &session,
            "original-ingress-command",
            auth,
            UserContent::text("fixture"),
            vec![],
            binding
        )
        .await
        .is_err()
    );
    assert_eq!(runtime.sends.lock().unwrap().len(), 1);
    server.abort();
}
