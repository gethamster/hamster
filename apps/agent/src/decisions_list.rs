//! `decisions_list`: the decision overview, with a word filter and full items when asked.
//!
//! `detail` and `q` are served from `studio-agent-api` level 44. A Studio from before refuses
//! both as unknown fields (400 with the sentence below), so the agent sends them only to a
//! Studio that takes them: on that refusal it reads the overview without them, once, and tells
//! the model the filter or full items were not available.
use crate::client::CapabilityError;
use serde_json::{Value, json};
use std::future::Future;

/// What a Studio before level 44 answers an overview read with an unknown field.
const OLDER_STUDIO_REFUSAL: &str = "Provide an optional group, limit, offset and snapshot.";

/// The fields a Studio before level 44 does not take.
const NEWER_FIELDS: [&str; 2] = ["detail", "q"];

/// Reads the overview with `execute`, falling back to the older form on an older Studio.
pub(crate) async fn read<F, Fut>(args: Value, execute: F) -> anyhow::Result<Value>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    let asked: Vec<&str> = NEWER_FIELDS
        .into_iter()
        .filter(|field| args.get(*field).is_some_and(|value| !value.is_null()))
        .collect();
    if asked.is_empty() {
        return execute(args).await;
    }
    match execute(args.clone()).await {
        Err(error) if refuses_newer_fields(&error) => {
            let mut older = args;
            if let Some(fields) = older.as_object_mut() {
                for field in NEWER_FIELDS {
                    fields.remove(field);
                }
            }
            let mut result = execute(older).await?;
            result["notice"] = json!(format!(
                "This Hamster does not support {} on the decision overview yet, so this is the \
                 overview without it. To find a decision by topic, read the decision files under \
                 knowledge/published/decisions/ instead.",
                asked.join(" or ")
            ));
            Ok(result)
        }
        result => result,
    }
}

fn refuses_newer_fields(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CapabilityError>()
        .is_some_and(|refused| {
            refused.status == reqwest::StatusCode::BAD_REQUEST
                && refused.message.contains(OLDER_STUDIO_REFUSAL)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn refusal(message: &str) -> anyhow::Error {
        CapabilityError {
            capability: "collaboration.decisions".into(),
            status: reqwest::StatusCode::BAD_REQUEST,
            message: message.into(),
            code: None,
            retryable: None,
        }
        .into()
    }

    /// A Studio before level 44: refuses `detail` and `q`, answers the older form.
    async fn older_studio(args: Value, sent: &Mutex<Vec<Value>>) -> anyhow::Result<Value> {
        sent.lock().unwrap().push(args.clone());
        if args.get("detail").is_some() || args.get("q").is_some() {
            Err(refusal(OLDER_STUDIO_REFUSAL))
        } else {
            Ok(json!({"mine": {"items": []}}))
        }
    }

    #[tokio::test]
    async fn an_older_studio_gets_the_older_form_once_and_the_model_hears_why() {
        let sent = Mutex::new(Vec::new());
        let result = read(
            json!({"q": "slack cards", "detail": "full", "limit": 5}),
            |args| older_studio(args, &sent),
        )
        .await
        .unwrap();
        let sent = sent.into_inner().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1], json!({"limit": 5}));
        assert!(result["notice"].as_str().unwrap().contains("detail or q"));
        assert!(result["mine"].is_object());
    }

    #[tokio::test]
    async fn a_read_without_the_newer_fields_is_sent_once_as_it_is() {
        let sent = Mutex::new(Vec::new());
        let result = read(json!({"group": "recent"}), |args| older_studio(args, &sent))
            .await
            .unwrap();
        assert_eq!(sent.into_inner().unwrap(), vec![json!({"group": "recent"})]);
        assert!(result.get("notice").is_none());
    }

    #[tokio::test]
    async fn a_current_studio_refusal_is_returned_not_retried() {
        let calls = Mutex::new(0);
        let error = read(json!({"q": "a"}), |_| {
            *calls.lock().unwrap() += 1;
            async {
                Err(refusal(
                    "Give q at least one word of two or more letters or digits.",
                ))
            }
        })
        .await
        .unwrap_err();
        assert_eq!(*calls.lock().unwrap(), 1);
        assert!(
            error.to_string().contains("at least one word")
                || format!("{error:?}").contains("at least one word")
        );
    }
}
