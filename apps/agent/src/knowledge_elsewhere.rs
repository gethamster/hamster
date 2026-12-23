//! Knowledge documents that are not in the conversation's own project.
//!
//! `search` finds knowledge in every project the readers may see, so a path or ID the model
//! holds can belong to another project than the one `knowledge_files` mirrors. A read looks
//! those up through `projects.read`, which checks access in Studio. `projects.read` takes a
//! `path`, and no `projectId`, from `studio-agent-api` level 48. A Studio from before answers
//! 400, and the document is reported as not found, as it was then.
use crate::client::CapabilityError;
use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use std::future::Future;

const CONCURRENCY: usize = 4;

/// Shown with documents of other projects: this conversation's drafts hold only its own.
const NOTE: &str = "These documents belong to another project, named with each one. Cite the \
                    project. Do not edit them from here.";
const MISSING_NOTE: &str = "No document was found for these. Do not read the same ones again. \
                            Use search with a query to find the current path or ID.";

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Elsewhere {
    pub(crate) files: Vec<Value>,
    pub(crate) missing: Vec<String>,
}

impl Elsewhere {
    /// Adds what was found, and what was not, to a read's result.
    pub(crate) fn add_to(self, result: &mut Value) {
        if !self.files.is_empty() {
            result["otherProjects"] = json!({"note": NOTE, "files": self.files});
        }
        if !self.missing.is_empty() {
            result["missing"] = json!({"note": MISSING_NOTE, "paths": self.missing});
        }
    }
}

/// Looks up each key, a path or an ID, with `read`. A document of `home` stays missing: the
/// caller already looked there, so its draft removed the document. A failure other than "not
/// found" is returned as the failure it is.
pub(crate) async fn find<F, Fut>(
    keys: Vec<String>,
    home: &str,
    read: F,
) -> anyhow::Result<Elsewhere>
where
    F: Fn(Value) -> Fut,
    Fut: Future<Output = anyhow::Result<Value>>,
{
    let read = &read;
    let found: Vec<(String, Option<Value>)> = futures::stream::iter(keys)
        .map(|key| async move {
            let mut args = json!({"kind": "knowledge"});
            let field = if key.parse::<uuid::Uuid>().is_ok() {
                "id"
            } else {
                "path"
            };
            args[field] = json!(key);
            match read(args).await {
                Ok(found) if found["project"]["id"] == home => Ok((key, None)),
                Ok(found) => Ok((key, Some(document(&found)))),
                Err(error) if not_found(&error) => Ok((key, None)),
                Err(error) => Err(error),
            }
        })
        .buffered(CONCURRENCY)
        .try_collect()
        .await?;
    let mut elsewhere = Elsewhere::default();
    for (key, file) in found {
        match file {
            Some(file) => elsewhere.files.push(file),
            None => elsewhere.missing.push(key),
        }
    }
    Ok(elsewhere)
}

fn not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CapabilityError>()
        .is_some_and(|refused| {
            matches!(
                refused.status,
                reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::BAD_REQUEST
            )
        })
}

/// The fields a home document has, with its project and link. Studio's card and history stay out.
fn document(found: &Value) -> Value {
    let from = &found["document"];
    let mut file = json!({
        "id": from["id"],
        "path": from["path"],
        "content": from["content"],
        "project": found["project"],
    });
    if let Some(url) = from.get("studioUrl").or_else(|| found.get("studioUrl")) {
        file["studioUrl"] = url.clone();
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const LESSON: &str = "0b7f3f5e-3f0e-4a39-9a53-0e6b0f3f2d10";

    fn refusal(status: u16) -> anyhow::Error {
        CapabilityError {
            capability: "projects.read".into(),
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            message: "refused".into(),
            code: None,
            retryable: None,
        }
        .into()
    }

    #[tokio::test]
    async fn a_path_or_id_of_another_project_is_read_with_its_project() {
        let sent = Mutex::new(Vec::new());
        let found = find(
            vec![
                "lessons/slack.md".into(),
                LESSON.into(),
                "lessons/gone.md".into(),
            ],
            "home",
            |args| {
                sent.lock().unwrap().push(args.clone());
                async move {
                    if args["path"] == "lessons/gone.md" {
                        return Err(refusal(404));
                    }
                    Ok(json!({
                        "document": {"id": LESSON, "path": "lessons/slack.md", "content": "# Slack",
                            "studioUrl": "http://studio.test/k", "history": ["long"]},
                        "project": {"id": "p", "name": "System"},
                        "card": {"large": true}
                    }))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            sent.into_inner().unwrap(),
            [
                json!({"kind": "knowledge", "path": "lessons/slack.md"}),
                json!({"kind": "knowledge", "id": LESSON}),
                json!({"kind": "knowledge", "path": "lessons/gone.md"}),
            ]
        );
        assert_eq!(found.missing, ["lessons/gone.md"]);
        assert_eq!(found.files.len(), 2);
        assert_eq!(
            found.files[0],
            json!({"id": LESSON, "path": "lessons/slack.md", "content": "# Slack",
                "project": {"id": "p", "name": "System"}, "studioUrl": "http://studio.test/k"})
        );
        let mut result = json!({"files": []});
        found.add_to(&mut result);
        assert_eq!(
            result["otherProjects"]["files"].as_array().unwrap().len(),
            2
        );
        assert_eq!(result["missing"]["paths"], json!(["lessons/gone.md"]));
    }

    #[tokio::test]
    async fn a_studio_from_before_reports_the_document_as_not_found() {
        let found = find(vec!["lessons/slack.md".into()], "home", |_| async {
            Err(refusal(400))
        })
        .await
        .unwrap();
        assert_eq!(found.missing, ["lessons/slack.md"]);
    }

    #[tokio::test]
    async fn a_real_failure_is_returned_and_not_called_missing() {
        for status in [401, 403, 500, 503] {
            let error = find(vec!["lessons/slack.md".into()], "home", |_| async move {
                Err(refusal(status))
            })
            .await
            .unwrap_err();
            assert_eq!(
                error.downcast_ref::<CapabilityError>().unwrap().status,
                status
            );
        }
    }

    #[tokio::test]
    async fn a_document_the_draft_removed_is_not_brought_back_from_home() {
        let found = find(vec![LESSON.into()], "home", |_| async {
            Ok(json!({"document": {"id": LESSON}, "project": {"id": "home", "name": "Platform"}}))
        })
        .await
        .unwrap();
        assert_eq!(found.files, Vec::<Value>::new());
        assert_eq!(found.missing, [LESSON]);
    }

    #[test]
    fn a_read_with_nothing_missing_is_unchanged() {
        let mut result = json!({"files": [1]});
        Elsewhere::default().add_to(&mut result);
        assert_eq!(result, json!({"files": [1]}));
    }
}
