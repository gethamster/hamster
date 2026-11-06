//! Draft-tree checkpoints for a Chief working copy in the team workspace.
//! A draft tree's durable identity is its Chief conversation (ADR 0007), not the
//! sandbox or harness session: a replacement or woken workspace rebuilds each tree
//! from exact versions, and one member's separate conversations never mix.
//! Publication stays separate.
use super::*;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    action: String,
    operation_id: String,
    base_revision: Option<Uuid>,
    files: Vec<File>,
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
            let input = Save {
                files: input.files.into_iter().map(normalize::file).collect(),
                ..input
            };
            crate::integrations::operations::validate_operation(&input.operation_id)?;
            if !input.files.is_empty() {
                validate(&input.files)?;
            }
            let fingerprint = digest(&serde_json::to_vec(&input).map_err(anyhow::Error::from)?);
            if let Some(row) = sqlx::query("SELECT id,request_sha256,file_count FROM knowledge_draft_checkpoints WHERE conversation_id=$1 AND operation_id=$2")
                .bind(conversation).bind(&input.operation_id).fetch_optional(&state.pool).await?
            {
                if row.get::<String, _>("request_sha256") != fingerprint {
                    return Err(AppError::Conflict("This checkpoint operation already saved other content.".into()));
                }
                return Ok(json!({"checkpointId":row.get::<Uuid,_>("id"),"files":row.get::<i32,_>("file_count"),"replayed":true}));
            }
            let id = Uuid::new_v4();
            let prefix = format!("projects/{project}/drafts/{conversation}/{id}");
            let mut entries = Vec::new();
            for file in &input.files {
                let object = storage
                    .put(
                        &format!("{prefix}/{}.md", file.id),
                        file.content.clone().into_bytes(),
                    )
                    .await?;
                entries.push(Entry {
                    id: file.id,
                    path: file.path.clone(),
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
            Ok(
                json!({"checkpoint":row.get::<Uuid,_>("id"),"treeId":conversation,"baseRevision":row.get::<Option<Uuid>,_>("base_revision"),
                "savedAt":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),"files":files}),
            )
        }
        _ => Err(invalid("Draft action must be save or restore.")),
    }
}

fn digest_ref(object: &ObjectRef) -> String {
    digest(&serde_json::to_vec(object).unwrap_or_default())
}
