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

pub(super) async fn create(
    state: &AppState,
    grant: &Authority<'_>,
    input: Create,
    storage: &Storage,
) -> AppResult<Value> {
    let Some(thread) = input.thread_id else {
        return publish_new(state, grant, input, storage).await;
    };
    // Refused before anything is published when the thread can't be read. A retry with the
    // same key finds its document and puts it on the thread then.
    super::thread::readable_thread(state, grant, thread).await?;
    let mut receipt = publish_new(state, grant, input, storage).await?;
    let id = serde_json::from_value(receipt["documentId"].clone()).map_err(anyhow::Error::from)?;
    receipt["thread"] = super::thread::attach(state, grant, thread, id).await?;
    Ok(receipt)
}

async fn publish_new(
    state: &AppState,
    grant: &Authority<'_>,
    input: Create,
    storage: &Storage,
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
        if let Some((existing, path, content, _)) = base.iter().find(|f| f.1 == input.path) {
            // A retry of this same create finds its own document already published.
            if *content == new.content
                && let Some(head) = head
            {
                return Ok(receipt(*existing, path, head));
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
                return Ok(receipt(id, &input.path, revision));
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
