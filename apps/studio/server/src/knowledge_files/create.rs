//! One new document from a person's own agent, without a Chief turn: the current
//! snapshot plus the new file, published through the same checks as every publication
//! (`publish`: edit authority, OKF validation, and proposals only, ADR 0007). The caller's
//! exact bytes are stored, less any key only a decision writes (`strip_decision`); nothing
//! retypes them.
use super::*;

/// Head changes between reading the snapshot and publishing it are retried this often.
const ATTEMPTS: usize = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    operation_id: String,
    path: String,
    content: String,
    /// A thread the member can read, which the new document goes on (`thread.rs`).
    #[serde(default)]
    thread_id: Option<Uuid>,
}

/// The document's stable ID: its frontmatter `id` when that is a UUID, so a document that
/// names itself keeps that identity, otherwise one derived from the operation.
fn document_id(content: &str, project: Uuid, operation: &str) -> Uuid {
    okf::split(content)
        .ok()
        .and_then(|(metadata, _)| {
            metadata
                .get("id")
                .and_then(|id| id.as_str())
                .and_then(|id| Uuid::parse_str(id.trim()).ok())
        })
        .unwrap_or_else(|| {
            let hash = Sha256::digest(format!("knowledge.create:{project}:{operation}"));
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&hash[..16]);
            uuid::Builder::from_random_bytes(bytes).into_uuid()
        })
}

fn receipt(id: Uuid, path: &str, revision: Uuid) -> Value {
    json!({"documentId":id,"path":path,"revision":revision})
}

/// Who publishes: a person's agent or Chief must give a lesson a topic; a delivery sandbox,
/// which cannot name keys yet, publishes its lesson without one when its thread has none.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Author {
    Member,
    DeliverySandbox,
}

pub(super) async fn create(
    state: &AppState,
    grant: &Authority<'_>,
    input: Create,
    storage: &Storage,
    author: Author,
) -> AppResult<Value> {
    let Some(thread) = input.thread_id else {
        return publish_new(state, grant, input, storage, author).await;
    };
    // Refused before anything is published when the thread can't be read. A retry with the
    // same key finds its document and puts it on the thread then.
    super::thread::readable_thread(state, grant, thread).await?;
    let mut receipt = publish_new(state, grant, input, storage, author).await?;
    let id = serde_json::from_value(receipt["documentId"].clone()).map_err(anyhow::Error::from)?;
    receipt["thread"] = super::thread::attach(state, grant, thread, id).await?;
    Ok(receipt)
}

async fn publish_new(
    state: &AppState,
    grant: &Authority<'_>,
    input: Create,
    storage: &Storage,
    author: Author,
) -> AppResult<Value> {
    authorize(state, grant, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let id = document_id(&input.content, grant.project_id, &input.operation_id);
    let new = strip_decision(
        &[],
        File {
            id,
            path: input.path.clone(),
            content: input.content.clone(),
        },
    )?;
    validate(std::slice::from_ref(&new))?;
    for _ in 0..ATTEMPTS {
        let head = head(state, grant.project_id).await?;
        let base = match head {
            Some(head) => {
                load_unchecked(state, grant.project_id, Some(head), storage)
                    .await?
                    .files
            }
            None => Vec::new(),
        };
        let (new, topic) = with_topic(state, &base, input.thread_id, new.clone(), author).await?;
        if let Some((existing, path, content, _)) = base.iter().find(|f| f.1 == input.path) {
            // A retry of this same create finds its own document already published.
            if *content == new.content
                && let Some(head) = head
            {
                return Ok(with_receipt(receipt(*existing, path, head), &topic));
            }
            return Err(AppError::Conflict(format!(
                "{path} already exists as document {existing}. Revise it instead of publishing a copy: read knowledge/{existing}, then fix wording or the title with create knowledge/{existing}/amendments?key=<key>&revision=<revision>, or make a real change with create knowledge/{existing}/revisions?key=<key>&revision=<revision> and its full new text. Nothing changed."
            )));
        }
        if base.iter().any(|f| f.0 == id) {
            return Err(AppError::Conflict(
                "Another document already uses this frontmatter id; give the new document its own id.".into(),
            ));
        }
        let mut files: Vec<File> = base
            .into_iter()
            .map(|(id, path, content, _)| File { id, path, content })
            .collect();
        files.push(new.clone());
        let publication = Publish {
            operation_id: input.operation_id.clone(),
            expected_revision: head,
            files: Some(files),
            changed: None,
            removed: None,
            topic_optional: author == Author::DeliverySandbox,
        };
        match publish(state, grant, publication, storage).await {
            Ok(published) => {
                let revision = serde_json::from_value(published["revision"].clone())
                    .map_err(anyhow::Error::from)?;
                let channel = if state.authz.external_grant_id().is_some() {
                    "agent"
                } else {
                    "browser"
                };
                tracing::info!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.first_work",
                    channel,
                    work_kind = "knowledge_created",
                    user_id = %grant.actor_id,
                    org_id = %grant.org_id,
                    project_id = %grant.project_id,
                    document_id = %id,
                    outcome = "ok",
                    "knowledge document created"
                );
                return Ok(with_receipt(receipt(id, &input.path, revision), &topic));
            }
            // Someone published between our read and our write: rebuild on the new head.
            Err(AppError::Conflict(message))
                if message.starts_with("Published knowledge changed") =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Err(AppError::Conflict(
        "Knowledge changed while publishing. Reload the page and try again.".into(),
    ))
}

/// The new document with a lesson's topic filled from its thread (decision 73f6eecd), and that
/// topic. A lesson that has keys, or a document that is no lesson, is unchanged. A member's
/// lesson with no topic to take is refused; a delivery sandbox's goes on without one.
async fn with_topic(
    state: &AppState,
    base: &[(Uuid, String, String, ObjectRef)],
    thread: Option<Uuid>,
    new: File,
    author: Author,
) -> AppResult<(File, Option<topics::Topic>)> {
    if !topics::lacks_topic(&new.path, &new.content) {
        return Ok((new, None));
    }
    let topic = match thread {
        Some(thread) => {
            let graph = super::graph::Graph::build(
                Uuid::nil(),
                base.iter()
                    .map(|(id, path, content, _)| (*id, path.clone(), content.clone()))
                    .collect(),
            );
            let scope = topics::thread_scope(state, &graph, thread).await?;
            topics::of_thread(
                &graph,
                &scope.seeds,
                &scope.text,
                &topics::lesson_text(&new.content),
            )
        }
        None => None,
    };
    match topic {
        Some(topic) => {
            let content = topics::with_keys(&new.content, &topic.keys)?;
            Ok((File { content, ..new }, Some(topic)))
        }
        None if author == Author::DeliverySandbox => {
            if let Ok(concept) = okf::parse(&new.content) {
                let (paths, _, commands) = super::lesson_index::extract_triggers(&concept);
                let mut inferred: Vec<String> = Vec::new();
                for key in paths
                    .into_iter()
                    .filter_map(|p| {
                        p.split('/')
                            .nth(1)
                            .or_else(|| p.split('/').next())
                            .map(str::to_owned)
                    })
                    .chain(
                        commands
                            .into_iter()
                            .filter_map(|c| c.split_whitespace().next().map(str::to_owned)),
                    )
                {
                    if inferred.len() < 3 && !key.is_empty() && !inferred.contains(&key) {
                        inferred.push(key);
                    }
                }
                if !inferred.is_empty() {
                    let topic = topics::Topic {
                        keys: inferred,
                        from: "triggers",
                    };
                    let content = topics::with_keys(&new.content, &topic.keys)?;
                    return Ok((File { content, ..new }, Some(topic)));
                }
            }
            Ok((new, None))
        }
        None => Err(topics::missing(
            &okf::parse(&new.content)
                .map(|c| c.title)
                .unwrap_or_default(),
            thread.is_some(),
        )),
    }
}

/// The receipt, saying which topic was filled in and from where, so the author can correct it.
fn with_receipt(mut receipt: Value, topic: &Option<topics::Topic>) -> Value {
    if let Some(topic) = topic {
        receipt["topic"] = topic.receipt();
    }
    receipt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_keeps_its_own_id_or_gets_a_stable_one() {
        let project = Uuid::new_v4();
        let named = Uuid::new_v4();
        let content = format!("---\nid: {named}\ntype: scope\ntitle: A\n---\nBody\n");
        assert_eq!(document_id(&content, project, "k1"), named);
        let unnamed = "---\ntype: scope\ntitle: A\n---\nBody\n";
        let first = document_id(unnamed, project, "k1");
        assert_eq!(
            first,
            document_id(unnamed, project, "k1"),
            "retries keep the id"
        );
        assert_ne!(first, document_id(unnamed, project, "k2"));
        assert_ne!(first, document_id(unnamed, Uuid::new_v4(), "k1"));
    }
}
