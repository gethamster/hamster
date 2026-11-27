//! Draft-tree checkpoints for a Chief working copy in the team workspace.
//! A draft tree's durable identity is its Chief conversation (ADR 0007), not the
//! sandbox or harness session: a replacement or woken workspace rebuilds each tree
//! from exact versions, and one member's separate conversations never mix.
//! Publication stays separate.
//!
//! A tree is saved and restored either whole (`files`) or as its changes against the base
//! revision (`changed` and `removed`). The changes keep each request small whatever the
//! size of the corpus: a whole tree of a few hundred documents is already over the 2 MiB
//! request limit. The stored manifest always lists the whole tree.
use super::*;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    action: String,
    operation_id: String,
    base_revision: Option<Uuid>,
    /// The whole tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<Vec<File>>,
    /// Changes against `base_revision`: files added or replaced by stable ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changed: Option<Vec<File>>,
    /// Changes against `base_revision`: stable IDs removed from the base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removed: Option<Vec<Uuid>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: Uuid,
    path: String,
    object: ObjectRef,
}

pub(super) async fn execute(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    let project = context
        .project_id
        .ok_or_else(|| invalid("Select a project for filesystem knowledge."))?;
    let authority = Authority {
        actor_id: context.actor_id,
        org_id: context.organization_id,
        project_id: project,
        grant: None,
        native: Some(context),
    };
    match args["action"].as_str() {
        Some("save") => {
            authorize(state, &authority, "edit").await?;
            let input: Save = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Invalid draft checkpoint."))?;
            let normal = |files: Option<Vec<File>>| {
                files.map(|files| files.into_iter().map(normalize::file).collect())
            };
            let input = Save {
                files: normal(input.files),
                changed: normal(input.changed),
                ..input
            };
            crate::integrations::operations::validate_operation(&input.operation_id)?;
            let fingerprint = digest(&serde_json::to_vec(&input).map_err(anyhow::Error::from)?);
            if let Some(row) = sqlx::query("SELECT id,request_sha256,file_count FROM knowledge_draft_checkpoints WHERE conversation_id=$1 AND operation_id=$2")
                .bind(conversation).bind(&input.operation_id).fetch_optional(&state.pool).await?
            {
                if row.get::<String, _>("request_sha256") != fingerprint {
                    return Err(AppError::Conflict("This checkpoint operation already saved other content.".into()));
                }
                return Ok(json!({"checkpointId":row.get::<Uuid,_>("id"),"files":row.get::<i32,_>("file_count"),"replayed":true}));
            }
            let base = match input.base_revision {
                Some(revision) if input.files.is_none() => {
                    load_unchecked(state, project, Some(revision), storage)
                        .await?
                        .files
                }
                _ => Vec::new(),
            };
            let tree = proposed_files(
                &base,
                input.files.clone(),
                input.changed.clone(),
                input.removed.clone(),
                input.base_revision.is_some(),
            )?;
            if !tree.is_empty() {
                validate(&tree)?;
            }
            let id = Uuid::new_v4();
            let prefix = format!("projects/{project}/drafts/{conversation}/{id}");
            let mut entries = Vec::new();
            for file in tree {
                // A file unchanged from the base keeps the base's stored object.
                let unchanged = base
                    .iter()
                    .find(|b| b.0 == file.id && b.1 == file.path && b.2 == file.content)
                    .map(|b| b.3.clone());
                let object = match unchanged {
                    Some(object) => object,
                    None => {
                        storage
                            .put(
                                &format!("{prefix}/{}.md", file.id),
                                file.content.into_bytes(),
                            )
                            .await?
                    }
                };
                entries.push(Entry {
                    id: file.id,
                    path: file.path,
                    object,
                });
            }
            let body = serde_json::to_vec(&json!({"conversation":conversation,"baseRevision":input.base_revision,"files":entries}))
                .map_err(anyhow::Error::from)?;
            let manifest = storage
                .put(&format!("{prefix}/manifest.json"), body)
                .await?;
            // Objects are uploaded before the receipt; an interrupted save leaves no
            // visible checkpoint, and a retry under the same operation saves anew.
            sqlx::query("INSERT INTO knowledge_draft_checkpoints(id,project_id,conversation_id,actor_id,operation_id,request_sha256,base_revision,manifest,file_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (conversation_id,operation_id) DO NOTHING")
                .bind(id).bind(project).bind(conversation).bind(context.actor_id).bind(&input.operation_id)
                .bind(&fingerprint).bind(input.base_revision).bind(serde_json::to_value(&manifest).map_err(anyhow::Error::from)?)
                .bind(i32::try_from(entries.len()).unwrap_or(i32::MAX)).execute(&state.pool).await?;
            Ok(
                json!({"checkpointId":id,"treeId":conversation,"files":entries.len(),"replayed":false,"manifestSha256":digest_ref(&manifest)}),
            )
        }
        Some("restore") => {
            authorize(state, &authority, "read").await?;
            let Some(row) = sqlx::query("SELECT id,manifest,base_revision,created_at,conversation_id FROM knowledge_draft_checkpoints WHERE project_id=$1 AND conversation_id=$2 AND actor_id=$3 ORDER BY created_at DESC LIMIT 1")
                .bind(project).bind(conversation).bind(context.actor_id).fetch_optional(&state.pool).await?
            else {
                return Ok(json!({"checkpoint":null,"treeId":conversation}));
            };
            let manifest: ObjectRef =
                serde_json::from_value(row.get("manifest")).map_err(anyhow::Error::from)?;
            let body: Value = serde_json::from_slice(&storage.read(&manifest).await?)
                .map_err(anyhow::Error::from)?;
            let entries: Vec<Entry> =
                serde_json::from_value(body["files"].clone()).map_err(anyhow::Error::from)?;
            let base_revision: Option<Uuid> = row.get("base_revision");
            // `changes`: answer with the tree's changes against its base, so the reply stays
            // small; the agent reads the base revision in pages.
            let base = match base_revision {
                Some(revision) if args["changes"] == true => Some(
                    manifest_at(state, project, Some(revision), storage)
                        .await?
                        .1
                        .files,
                ),
                _ => None,
            };
            let (entries, removed) = match &base {
                Some(base) => changes(base, entries),
                None => (entries, Vec::new()),
            };
            let mut files = Vec::new();
            for entry in entries {
                match authorize_file(state, &authority, entry.id, "read").await {
                    Ok(()) => {}
                    Err(AppError::Forbidden | AppError::NotFound) => continue,
                    Err(error) => return Err(error),
                }
                let content = String::from_utf8(storage.read(&entry.object).await?)
                    .map_err(|_| invalid("Draft checkpoint is not UTF-8."))?;
                files.push(json!({"id":entry.id,"path":entry.path,"content":content}));
            }
            let mut restored = json!({"checkpoint":row.get::<Uuid,_>("id"),"treeId":conversation,"baseRevision":base_revision,
                "savedAt":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")});
            if base.is_some() {
                restored["changed"] = json!(files);
                restored["removed"] = json!(removed);
            } else {
                restored["files"] = json!(files);
            }
            Ok(restored)
        }
        _ => Err(invalid("Draft action must be save or restore.")),
    }
}

/// The entries that differ from the base manifest (by path or bytes), and the base IDs the
/// tree no longer holds.
fn changes(base: &[ManifestFile], entries: Vec<Entry>) -> (Vec<Entry>, Vec<Uuid>) {
    let removed = base
        .iter()
        .filter(|b| !entries.iter().any(|e| e.id == b.id))
        .map(|b| b.id)
        .collect();
    let changed = entries
        .into_iter()
        .filter(|e| {
            !base
                .iter()
                .any(|b| b.id == e.id && b.path == e.path && b.object.sha256() == e.object.sha256())
        })
        .collect();
    (changed, removed)
}

fn digest_ref(object: &ObjectRef) -> String {
    digest(&serde_json::to_vec(object).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(sha256: &str) -> ObjectRef {
        serde_json::from_value(json!({"store":"s","key":"k","version":"v","sha256":sha256}))
            .expect("object reference")
    }

    /// A restore asked for changes names what differs from the base and what is gone.
    #[test]
    fn a_restored_draft_is_its_changes_against_the_base() {
        let (kept, edited, moved, gone, added) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let base = [
            (kept, "a.md", "1"),
            (edited, "b.md", "2"),
            (moved, "c.md", "3"),
            (gone, "d.md", "4"),
        ]
        .map(|(id, path, sha)| ManifestFile {
            id,
            path: path.into(),
            object: object(sha),
        });
        let entry = |id, path: &str, sha| Entry {
            id,
            path: path.into(),
            object: object(sha),
        };
        let tree = vec![
            entry(kept, "a.md", "1"),
            entry(edited, "b.md", "2b"),
            entry(moved, "x/c.md", "3"),
            entry(added, "e.md", "5"),
        ];
        let (changed, removed) = changes(&base, tree);
        let changed: Vec<Uuid> = changed.iter().map(|e| e.id).collect();
        assert_eq!(changed, vec![edited, moved, added]);
        assert_eq!(removed, vec![gone]);
    }
}
