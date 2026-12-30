//! `workspace_setup_help`: setup links and steps, for the repository the person named.
//!
//! `repository` is served from `studio-agent-api` level 49. A Studio from before refuses it as
//! an unknown field (400), so on that refusal the agent asks again without it, once. That
//! Studio then answers as it always did.
use crate::client::CapabilityError;
use serde_json::Value;
use std::future::Future;

/// Reads the guide with `execute`, falling back to the older form on an older Studio.
pub(crate) async fn read<F, Fut>(args: Value, execute: F) -> anyhow::Result<Value>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    match execute(args.clone()).await {
        Err(error) if args.get("repository").is_some() && refuses_repository(&error) => {
            let mut older = args;
            if let Some(fields) = older.as_object_mut() {
                fields.remove("repository");
            }
            execute(older).await
        }
        result => result,
    }
}

/// A Studio before level 49 names only the topic in its refusal. Level 49 names both fields.
fn refuses_repository(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CapabilityError>()
        .is_some_and(|refused| {
            refused.status == reqwest::StatusCode::BAD_REQUEST
                && refused.message.contains("Pass an optional topic string")
                && !refused.message.contains("repository")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::SetupHelpQuery;
    use serde_json::json;
    use std::sync::Mutex;

    /// The refusals of Studio at levels 49, 48 and earlier.
    const CURRENT: &str = "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, source, or telemetry), and with telemetry an optional repository name.";
    const OLDER: [&str; 2] = [
        "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, source, or telemetry).",
        "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, or source).",
    ];

    /// Sends what the model wrote, as the tool does, to a Studio that refuses `repository` with
    /// `refusal`, or takes it. Returns every request and the result.
    async fn sent(
        input: Value,
        refusal: Option<(u16, &str)>,
    ) -> (Vec<Value>, anyhow::Result<Value>) {
        let query: SetupHelpQuery = serde_json::from_value(input).unwrap();
        let requests = Mutex::new(Vec::new());
        let result = read(serde_json::to_value(query).unwrap(), |args| {
            requests.lock().unwrap().push(args.clone());
            async move {
                match refusal {
                    Some((status, message)) if args.get("repository").is_some() => {
                        Err(CapabilityError {
                            capability: "workspace.setup_help".into(),
                            status: reqwest::StatusCode::from_u16(status).unwrap(),
                            message: message.into(),
                            code: None,
                            retryable: None,
                        }
                        .into())
                    }
                    _ => Ok(json!({"answer": "guide"})),
                }
            }
        })
        .await;
        (requests.into_inner().unwrap(), result)
    }

    #[tokio::test]
    async fn a_named_repository_is_sent() {
        let named = json!({"topic": "telemetry", "repository": "acme/checkout"});
        let (requests, result) = sent(named.clone(), None).await;
        assert_eq!(requests, [named]);
        assert_eq!(result.unwrap()["answer"], "guide");
    }

    #[tokio::test]
    async fn no_repository_is_sent_when_none_was_named() {
        for input in [
            json!({"topic": "telemetry"}),
            json!({"topic": "telemetry", "repository": null}),
        ] {
            let (requests, _) = sent(input, None).await;
            assert_eq!(requests, [json!({"topic": "telemetry"})]);
        }
    }

    #[tokio::test]
    async fn an_older_studio_answers_without_the_repository() {
        for refusal in OLDER {
            let named = json!({"topic": "telemetry", "repository": "acme/checkout"});
            let (requests, result) = sent(named.clone(), Some((400, refusal))).await;
            assert_eq!(requests, [named, json!({"topic": "telemetry"})]);
            assert_eq!(result.unwrap(), json!({"answer": "guide"}));
        }
    }

    #[tokio::test]
    async fn another_refusal_is_returned_not_retried() {
        for refusal in [(400, CURRENT), (403, OLDER[0])] {
            let named = json!({"topic": "telemetry", "repository": "acme/checkout"});
            let (requests, result) = sent(named, Some(refusal)).await;
            assert_eq!(requests.len(), 1, "{refusal:?}");
            assert!(result.is_err(), "{refusal:?}");
        }
    }
}
