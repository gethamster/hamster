//! `workspace_setup_help`: setup links and steps, for the repository and application the person
//! named.
//!
//! `repository` is served from `studio-agent-api` level 49, `newApplication` from level 55. A
//! Studio from before refuses each as an unknown field (400), so on that refusal the agent asks
//! again without it. That Studio then answers as it always did.
use crate::client::CapabilityError;
use serde_json::Value;
use std::future::Future;

/// Each later field with the words a Studio that takes it has in its refusal, newest first.
const ADDED: [(&str, &str); 2] = [
    ("newApplication", "new application"),
    ("repository", "repository name"),
];

/// Reads the guide with `execute`, falling back to the older form on an older Studio.
pub(crate) async fn read<F, Fut>(mut args: Value, execute: F) -> anyhow::Result<Value>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    loop {
        let error = match execute(args.clone()).await {
            Ok(guide) => return Ok(guide),
            Err(error) => error,
        };
        let refused = ADDED
            .iter()
            .find(|(field, words)| args.get(field).is_some() && refuses(&error, words));
        let (Some((field, _)), Some(fields)) = (refused, args.as_object_mut()) else {
            return Err(error);
        };
        fields.remove(*field);
    }
}

/// A Studio names in its refusal every field it takes.
fn refuses(error: &anyhow::Error, words: &str) -> bool {
    error
        .downcast_ref::<CapabilityError>()
        .is_some_and(|refused| {
            refused.status == reqwest::StatusCode::BAD_REQUEST
                && refused.message.contains("Pass an optional topic string")
                && !refused.message.contains(words)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::SetupHelpQuery;
    use serde_json::json;
    use std::sync::Mutex;

    /// The refusals of Studio at levels 55, 49, 48 and earlier.
    const CURRENT: &str = "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, source, or telemetry), and with telemetry an optional repository name and new application (name, environment).";
    const REPOSITORY: &str = "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, source, or telemetry), and with telemetry an optional repository name.";
    const OLDER: [&str; 2] = [
        "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, source, or telemetry).",
        "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, or source).",
    ];

    /// Sends what the model wrote, as the tool does, to a Studio that refuses the fields its
    /// `refusal` does not name, or takes them all. Returns every request and the result.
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
                    Some((status, message))
                        if status != 400
                            || message == CURRENT
                            || ADDED.iter().any(|(field, words)| {
                                args.get(field).is_some() && !message.contains(words)
                            }) =>
                    {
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
    async fn an_older_studio_answers_without_the_new_application() {
        let asked = json!({"topic": "telemetry", "repository": "acme/shop",
            "newApplication": {"name": "shop-worker", "environment": "production"}});
        let repository = json!({"topic": "telemetry", "repository": "acme/shop"});
        let topic = json!({"topic": "telemetry"});
        for (refusal, requests) in [
            (None, vec![asked.clone()]),
            (Some(REPOSITORY), vec![asked.clone(), repository.clone()]),
            (Some(OLDER[0]), vec![asked.clone(), repository, topic]),
        ] {
            let (sent, result) = sent(asked.clone(), refusal.map(|text| (400, text))).await;
            assert_eq!(sent, requests);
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
