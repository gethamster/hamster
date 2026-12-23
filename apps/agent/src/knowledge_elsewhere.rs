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
const SAME_PATH_NOTE: &str = "Other projects have a document at the same path. If the project is \
                              not clear, say which ones and ask. Read one by its id.";
const REFUSED_NOTE: &str = "These were not read. Correct what each reason names.";
/// What a Studio before level 48 answers to a read without `projectId` or by `path`.
const OLD_STUDIO: &str = "Provide projectId, kind (knowledge or thread), and id.";
const MISSING_NOTE: &str = "No document was found for these. Do not read the same ones again. \
                            Use search with a query to find the current path or ID.";

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Elsewhere {
    pub(crate) files: Vec<Value>,
    pub(crate) missing: Vec<String>,
    /// Keys Studio would not take, such as a path it does not allow, with its reason.
    pub(crate) refused: Vec<Value>,
    pub(crate) same_path: Vec<Value>,
}

impl Elsewhere {
    /// Adds what was found, and what was not, to a read's result.
    pub(crate) fn add_to(self, result: &mut Value) {
        if !self.files.is_empty() {
            result["otherProjects"] = json!({"note": NOTE, "files": self.files});
        }
        if !self.same_path.is_empty() {
            result["samePath"] = json!({"note": SAME_PATH_NOTE, "files": self.same_path});
        }
        if !self.refused.is_empty() {
            result["refused"] = json!({"note": REFUSED_NOTE, "files": self.refused});
        }
        if !self.missing.is_empty() {
            result["missing"] = json!({"note": MISSING_NOTE, "paths": self.missing});
        }
    }
}

/// Looks up each key, a path or an ID, with `read`. A document of `home` stays missing: the
/// caller already looked there, so its draft removed the document. A key Studio refuses is
/// reported with the reason and does not take the other documents with it. Any other failure
/// is returned as the failure it is.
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
    let found: Vec<(String, Looked)> = futures::stream::iter(keys)
        .map(|key| async move {
            let mut args = json!({"kind": "knowledge"});
            let field = if key.parse::<uuid::Uuid>().is_ok() {
                "id"
            } else {
                "path"
            };
            args[field] = json!(key);
            match read(args).await {
                Ok(found) if found["project"]["id"] == home => Ok((key, Looked::Missing)),
                Ok(found) => Ok((key, Looked::Found(found))),
                Err(error) => refusal(error).map(|looked| (key, looked)),
            }
        })
        .buffered(CONCURRENCY)
        .try_collect()
        .await?;
    let mut elsewhere = Elsewhere::default();
    for (key, file) in found {
        match file {
            Looked::Found(found) => {
                elsewhere.files.push(document(&found));
                let others = found["otherMatches"].as_array().into_iter().flatten();
                elsewhere.same_path.extend(others.cloned());
            }
            Looked::Missing => elsewhere.missing.push(key),
            Looked::Refused(reason) => elsewhere
                .refused
                .push(json!({"path": key, "reason": reason})),
        }
    }
    Ok(elsewhere)
}

enum Looked {
    Found(Value),
    Missing,
    Refused(String),
}

/// What a failed look says about the key, or the failure when it is not about the key.
fn refusal(error: anyhow::Error) -> anyhow::Result<Looked> {
    use reqwest::StatusCode;
    let Some(refused) = error.downcast_ref::<CapabilityError>() else {
        return Err(error);
    };
    match refused.status {
        StatusCode::NOT_FOUND => Ok(Looked::Missing),
        StatusCode::BAD_REQUEST if refused.message.trim() == OLD_STUDIO => Ok(Looked::Missing),
        StatusCode::BAD_REQUEST => Ok(Looked::Refused(refused.message.clone())),
        _ => Err(error),
    }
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

    fn refused(status: u16) -> anyhow::Error {
        refused_because(status, "refused")
    }

    fn refused_because(status: u16, message: &str) -> anyhow::Error {
        CapabilityError {
            capability: "projects.read".into(),
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            message: message.into(),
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
                        return Err(refused(404));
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
            Err(refused_because(400, OLD_STUDIO))
        })
        .await
        .unwrap();
        assert_eq!(found.missing, ["lessons/slack.md"]);
    }

    #[tokio::test]
    async fn a_path_studio_refuses_is_named_with_its_reason_beside_what_was_read() {
        let found = find(
            vec!["../secret.md".into(), "lessons/slack.md".into()],
            "home",
            |args| async move {
                if args["path"] == "../secret.md" {
                    return Err(refused_because(400, "Use a path inside the project."));
                }
                Ok(
                    json!({"document": {"id": LESSON, "path": "lessons/slack.md"},
                    "project": {"id": "p", "name": "System"},
                    "otherMatches": [{"id": "other", "project": {"id": "q", "name": "Website"}}]}),
                )
            },
        )
        .await
        .unwrap();
        let mut result = json!({});
        found.add_to(&mut result);
        assert_eq!(
            result["refused"]["files"],
            json!([{"path": "../secret.md", "reason": "Use a path inside the project."}])
        );
        assert!(result.get("missing").is_none());
        assert_eq!(result["otherProjects"]["files"][0]["id"], LESSON);
        assert_eq!(result["samePath"]["files"][0]["project"]["name"], "Website");
    }

    #[tokio::test]
    async fn a_real_failure_is_returned_and_not_called_missing() {
        for status in [401, 403, 500, 503] {
            let error = find(vec!["lessons/slack.md".into()], "home", |_| async move {
                Err(refused(status))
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
