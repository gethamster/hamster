use super::visibility;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub async fn project_thread(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let row=sqlx::query("SELECT r.org_id,r.project_id,r.version,r.data,r.created_at,r.updated_at,t.*,p.name AS project_name FROM resources r JOIN workspace_threads t ON t.id=r.id LEFT JOIN projects p ON p.id=r.project_id WHERE r.id=$1").bind(id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let org: Uuid = row.get("org_id");
    state.authz.check(actor, org, id, "read").await?;
    let pins = sqlx::query_scalar::<_, Uuid>(
        "SELECT resource_id FROM workspace_pins WHERE user_id=$1 AND thread_id=$2",
    )
    .bind(actor)
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let phase: String = row.get("phase");
    let brief: String = row.get("brief");
    let members=sqlx::query("SELECT u.id,u.name,m.role FROM workspace_thread_members m JOIN users u ON u.id=m.user_id WHERE m.thread_id=$1 ORDER BY CASE m.role WHEN 'owner' THEN 0 ELSE 1 END,u.name,u.id").bind(id).fetch_all(&state.pool).await?;
    let members=members.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"role":r.get::<String,_>("role")})).collect::<Vec<_>>();
    let links = sqlx::query(
        "SELECT id,label,url FROM workspace_links WHERE thread_id=$1 ORDER BY created_at,id",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let links=links.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"label":r.get::<String,_>("label"),"url":r.get::<String,_>("url")})).collect::<Vec<_>>();
    let message_rows=sqlx::query("SELECT m.id,m.author_id,m.text,m.context_id,m.provenance,m.created_at,m.operation_id,u.name FROM workspace_messages m JOIN users u ON u.id=m.author_id WHERE thread_id=$1 ORDER BY m.created_at,m.id LIMIT 1000").bind(id).fetch_all(&state.pool).await?;
    let mut files = super::attachments::by_message(state, id).await?;
    let mut undelivered = undelivered_messages(state, org, actor, id).await?;
    let discussion_rows=sqlx::query("SELECT d.id,d.title,d.handoff,r.parent_id FROM workspace_discussions d JOIN resources r ON r.id=d.id WHERE d.thread_id=$1 ORDER BY d.created_at,d.id").bind(id).fetch_all(&state.pool).await?;
    let (evidence, sources) = visibility::run_sources(state, id).await?;
    // The forwarded messages' sources, discussions and execution sources the detail names
    // are read-checked together under the thread's organization, as the list checks them.
    let mut named: Vec<Uuid> = Vec::new();
    named.extend(message_rows.iter().filter_map(|r| {
        visibility::forward_source(r.get::<Value, _>("provenance")["sourceId"].as_str())
    }));
    named.extend(discussion_rows.iter().map(|r| r.get::<Uuid, _>("id")));
    named.extend(sources.iter().flatten().flatten());
    let readable =
        visibility::readable(state, actor, named.into_iter().map(|named| (org, named))).await?;
    let mut messages = Vec::new();
    let mut context_messages = std::collections::HashMap::<Uuid, Vec<Value>>::new();
    for r in message_rows {
        let provenance = r.get::<Value, _>("provenance");
        if visibility::forward_hidden(provenance["sourceId"].as_str(), &readable) {
            continue;
        }
        let mut item = message(&r);
        if r.get::<Uuid, _>("author_id") == actor
            && let Some(retry) = undelivered.remove(&r.get::<String, _>("operation_id"))
        {
            item["undelivered"] = retry;
        }
        if let Some(files) = files.remove(&r.get::<Uuid, _>("id")) {
            item["attachments"] = json!(files);
        }
        if let Some(context) = r.get::<Option<Uuid>, _>("context_id") {
            context_messages.entry(context).or_default().push(item)
        } else {
            messages.push(item)
        }
    }
    let refs=sqlx::query("SELECT document_id,kind,created_at FROM workspace_artifacts WHERE thread_id=$1 ORDER BY created_at,document_id").bind(id).fetch_all(&state.pool).await?;
    let mut artifacts = Vec::new();
    for reference in refs {
        let doc_id: Uuid = reference.get("document_id");
        match crate::knowledge_files::artifacts::project(state, actor, doc_id).await {
            Ok(mut doc) => {
                let reviews=sqlx::query("SELECT id,checkpoint_id,document_version,reviewer_id,requested_by,status,comment,created_at,decided_at FROM workspace_reviews WHERE document_id=$1 ORDER BY created_at,id").bind(doc_id).fetch_all(&state.pool).await?;
                let current = doc["version"].as_i64().unwrap_or(1);
                let reviews = reviews.iter().map(review).collect::<Vec<_>>();
                let (reviews, status) = current_reviews(reviews, current);
                doc["id"] = json!(doc_id);
                doc["documentId"] = json!(doc_id);
                doc["threadId"] = json!(id);
                doc["kind"] = json!(crate::knowledge_files::artifacts::kind_of(
                    &reference.get::<String, _>("kind")
                ));
                doc["reviews"] = json!(reviews);
                doc["status"] = json!(status);
                doc["revision"] = json!(row.get::<i32, _>("revision"));
                doc["at"] = json!(reference.get::<chrono::DateTime<chrono::Utc>, _>("created_at"));
                // Who put it on the thread (`knowledge_files/thread.rs`) and its latest
                // acceptance, for the thread page's timeline.
                let story = sqlx::query("SELECT t.name AS attached_by,t.created_at AS attached_at,t.data->>'publishedAt' AS published_at,t.data->>'publishedBy' AS published_by,a.accepted_at,u.name AS accepted_by FROM (SELECT 1) one LEFT JOIN LATERAL (SELECT tu.name,e.created_at,e.data FROM audit_events e JOIN users tu ON tu.id=e.actor_id WHERE e.org_id=$1 AND e.resource_id=$2 AND e.action=$3 AND e.data->>'threadId'=$4 ORDER BY e.id LIMIT 1) t ON true LEFT JOIN LATERAL (SELECT accepted_at,actor_id FROM knowledge_file_acceptances WHERE file_id=$2 AND action='accept' ORDER BY accepted_at DESC LIMIT 1) a ON true LEFT JOIN users u ON u.id=a.actor_id")
                    .bind(org)
                    .bind(doc_id)
                    .bind(crate::knowledge_files::thread::ATTACHED)
                    .bind(id.to_string())
                    .fetch_one(&state.pool)
                    .await?;
                doc["attachedBy"] = json!(story.get::<Option<String>, _>("attached_by"));
                // A document put on the thread is dated by its own history: when and by whom it
                // was first published, and separately when it was put here (`attachedAt`). The
                // attach event keeps the first (`knowledge_files::thread::ATTACHED`); one put
                // here before it did is filled once at start (`keep_first_publications`).
                let attached_at =
                    story.get::<Option<chrono::DateTime<chrono::Utc>>, _>("attached_at");
                if let Some(attached_at) = attached_at {
                    let first = story
                        .get::<Option<String>, _>("published_at")
                        .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
                        .map(|at| {
                            (
                                at.with_timezone(&chrono::Utc),
                                story
                                    .get::<Option<String>, _>("published_by")
                                    .unwrap_or_default(),
                            )
                        });
                    doc["attachedAt"] = json!(attached_at);
                    if let Some((at, by)) = first {
                        doc["publishedAt"] = json!(at);
                        doc["publishedBy"] = if by.is_empty() {
                            Value::Null
                        } else {
                            json!(by)
                        };
                    }
                }
                doc["acceptedAt"] =
                    json!(story.get::<Option<chrono::DateTime<chrono::Utc>>, _>("accepted_at"));
                doc["acceptedBy"] = json!(story.get::<Option<String>, _>("accepted_by"));
                doc["messages"] = json!(context_messages.remove(&doc_id).unwrap_or_default());
                doc["producer"] = json!("Studio");
                doc["pinned"] = json!(pins.contains(&doc_id));
                // Reviewed versions are exact knowledge revisions of the same file.
                let reviewed=sqlx::query("SELECT checkpoint_id,document_version,min(created_at) AS at FROM workspace_reviews WHERE document_id=$1 GROUP BY checkpoint_id,document_version ORDER BY min(created_at),checkpoint_id").bind(doc_id).fetch_all(&state.pool).await?;
                let mut versions = Vec::new();
                for r in reviewed {
                    let revision: Uuid = r.get("checkpoint_id");
                    let Ok(body) =
                        crate::knowledge_files::artifacts::body_at(state, doc_id, revision).await
                    else {
                        continue;
                    };
                    versions.push(json!({"id":revision,"checkpointId":revision,"revision":revision,"version":r.get::<i64,_>("document_version"),"title":doc["title"],"body":body,"at":r.get::<chrono::DateTime<chrono::Utc>,_>("at")}));
                }
                doc["versions"] = json!(versions);
                let review_events=sqlx::query("SELECT id,actor_id,data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action='document_review' ORDER BY id").bind(org).bind(doc_id).fetch_all(&state.pool).await?;
                doc["reviewEvents"] = json!(review_events.into_iter().map(|event|{
                    let data:Value=event.get("data");
                    json!({"id":format!("review-event:{}",event.get::<i64,_>("id")),"reviewerId":event.get::<Option<Uuid>,_>("actor_id"),"version":data["version"],"status":data["decision"],"comment":data["comment"],"at":event.get::<chrono::DateTime<chrono::Utc>,_>("created_at")})
                }).collect::<Vec<_>>());
                let conversation: Option<Uuid> =
                    sqlx::query_scalar("SELECT id FROM agent_conversations WHERE thread_id=$1")
                        .bind(doc_id)
                        .fetch_optional(&state.pool)
                        .await?;
                doc["conversationId"] = json!(conversation);
                artifacts.push(doc);
            }
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    let mut discussions = Vec::new();
    for r in discussion_rows {
        let context: Uuid = r.get("id");
        if readable.contains(&context) {
            let conversation: Option<Uuid> =
                sqlx::query_scalar("SELECT id FROM agent_conversations WHERE thread_id=$1")
                    .bind(context)
                    .fetch_optional(&state.pool)
                    .await?;
            discussions.push(json!({"id":context,"ownerId":id,"parentId":r.get::<Option<Uuid>,_>("parent_id"),"title":r.get::<String,_>("title"),"handoff":r.get::<String,_>("handoff"),"object":null,"recordIds":[],"messages":context_messages.remove(&context).unwrap_or_default(),"conversationId":conversation,"pinned":pins.contains(&context)}));
        }
    }
    let policy: String = row.get("release_policy");
    let mut result = json!({"id":id,"orgId":org,"projectId":row.get::<Option<Uuid>,_>("project_id"),"version":row.get::<i64,_>("version"),"runId":row.get::<Option<String>,_>("run_id"),"title":row.get::<String,_>("title"),"brief":brief,"phase":phase,"revision":row.get::<i32,_>("revision"),"approvedRevision":null,"feedback":"","project":row.get::<Option<String>,_>("project_name").unwrap_or_else(||"Workspace".into()),"summary":brief.chars().take(100).collect::<String>(),"age":"","members":members,"messages":messages,"records":{"artifacts":artifacts,"prototypes":[],"approvals":[],"releases":[],"events":[],"migrated":false},"jobs":{"context":links,"artifacts":[],"build":row.get::<Value,_>("build_config"),"secondApprover":"","signoffs":[],"documentDrafts":[]},"lifecycle":{"currentVersionId":"","versions":[],"questions":[],"reviews":[],"findings":[],"release":{"versionId":"","policy":policy,"status":"awaiting-approval","requiredReviewerIds":[]},"events":[]}});
    result["viewerId"] = json!(actor);
    result["pinned"] = json!(pins.contains(&id));
    result["discussions"] = json!(discussions);
    // Who is working on it from a local session (`join.rs`), beside `members`.
    result["localSessions"] = json!(super::join::local_sessions(&state.pool, org, id).await?);
    // What happened around it, attributed (`thread_conversation`), and whether the viewer follows it.
    {
        let mut conn = state.pool.acquire().await?;
        result["conversation"] =
            json!(crate::thread_conversation::thread_entries(&mut conn, id, None, 200).await?);
        result["following"] =
            crate::thread_conversation::subscription(&mut conn, id, actor).await?;
    }
    // The images and videos shown on its timeline (`media/composer.rs`).
    result["media"] = json!(crate::media::thread_media(state, id).await?);
    // Where the thread started: the conversation with Chief that opened it.
    result["origin"] = origin(state, actor, org, id).await?;
    let data: Value = row.get("data");
    if data["backend"].is_object() {
        result["backend"] = data["backend"].clone();
    }
    let source_access = visibility::sources_readable(sources.as_ref(), &readable);
    // External availability must not prevent access to durable human work.
    if source_access {
        result["executionArtifactVersions"] = evidence.as_ref().map_or_else(
            || json!([]),
            |evidence| evidence["artifactVersions"].clone(),
        );
        match crate::integrations::project_thread(state, actor, id).await {
            Ok(patch) => {
                if let Some(object) = patch.as_object() {
                    for (key, value) in object {
                        if key == "backend" {
                            merge_backend_projection(&mut result["backend"], value)
                        } else {
                            result[key] = value.clone();
                        }
                    }
                }
            }
            Err(error) => {
                result["backend"] = json!({"status":"unavailable","error":match error{AppError::Unavailable(s)=>s,_=>"Connected services are unavailable.".into()}})
            }
        }
    } else {
        result["backend"] = json!({"status":"restricted","error":"Source artifacts for this execution are restricted."});
        result["lifecycle"]["questions"] = json!([]);
    }
    if let Some(context) = result["backend"]["contextAgent"]["resourceId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        && state
            .authz
            .check(actor, org, context, "read")
            .await
            .is_err()
        && let Some(backend) = result["backend"].as_object_mut()
    {
        backend.remove("contextAgent");
    }
    // The live refresh may outlast a grant change. Use one fresh evaluation for both
    // the read gate and the action permissions displayed to the viewer.
    let permissions = state
        .authz
        .permissions(
            actor,
            org,
            id,
            &[
                "read",
                "edit",
                "comment",
                "manage_access",
                "review",
                "approve",
                "execute",
                "release",
            ],
        )
        .await?;
    if !permissions.allows("read") {
        return Err(AppError::Forbidden);
    }
    result["permissions"] = json!(permissions);
    if !source_access {
        result["permissions"]["execute"] = json!(false);
        result["permissions"]["release"] = json!(false);
    }
    if source_access {
        // Owning projection discovers and persists new Horde questions above.
        // Read them after that refresh so the first response can act on them.
        result["lifecycle"]["questions"] = project_questions(state, id).await?;
        project_delivery(state, actor, org, id, &mut result).await?;
    }
    let phase = result["phase"].as_str().unwrap_or("discovery");
    // The questions projected above, so none without source access.
    let asked = result["lifecycle"]["questions"]
        .as_array()
        .is_some_and(|questions| {
            questions
                .iter()
                .any(|q| q["status"] == "open" && q["assigneeId"] == json!(actor))
        });
    // The status takes this detail's source access and questions rather than reading them
    // again. The refresh above can rewrite the evidence only by moving pending inputs' sources
    // into its current ones (`prepare_inputs`), so the sources checked above still cover it.
    // It words its attention from this refreshed phase and status, once, and the detail's
    // stage and state are that attention's. Activity independently reads authoritative
    // work/environment identity and redacts it when execution sources are unreadable.
    let view = crate::team_work::ExecutionView {
        source_access,
        asked,
        phase,
        execution: result["backend"]["summary"]["status"].as_str(),
    };
    let mut team_work = crate::team_work::status_with(state, actor, org, id, Some(view)).await?;
    if let Some(project) = row.get::<Option<Uuid>, _>("project_id") {
        crate::team_work::add_source_changes(state, actor, org, project, id, &mut team_work).await;
    }
    crate::team_work::add_spend(state, id, &mut team_work).await;
    result["stage"] = team_work["attention"]["stage"].clone();
    result["state"] = team_work["attention"]["state"].clone();
    result["knowledgeProposals"] =
        crate::knowledge_files::acceptance::proposals(state, actor, org, id).await?;
    result["teamWork"] = team_work;
    if let Some(project) = row.get::<Option<Uuid>, _>("project_id")
        && state.authz.check(actor, org, project, "read").await.is_ok()
    {
        // Follows: what the thread really follows (`knowledge_files::guidance`). The flat
        // list keeps the current panel working; `guidance` is the data the panel reads.
        match crate::knowledge_files::guidance::for_thread(state, actor, org, project, id).await {
            Ok(Some(guidance)) => {
                result["acceptedKnowledge"] =
                    json!(crate::knowledge_files::guidance::records(&guidance));
                result["guidance"] = guidance;
            }
            Ok(None) => result["acceptedKnowledge"] = json!([]),
            Err(error) => {
                tracing::warn!(thread = %id, error = %error, "the thread's guidance could not be read; Follows is left out");
            }
        }
        if let Some(incident) =
            crate::signal_discovery::incident_for_thread(state, org, project, id).await?
        {
            result["signalIncidentId"] = json!(incident);
        }
    }
    // Close and Reopen (`lifecycle.rs`): who may, and the thread this one follows from.
    let owner = result["members"].as_array().is_some_and(|m| {
        m.iter()
            .any(|m| m["role"] == "owner" && m["id"] == json!(actor))
    });
    let admin = match row.get::<Option<Uuid>, _>("project_id") {
        Some(project) if !owner => state
            .authz
            .check(actor, org, project, "manage_access")
            .await
            .is_ok(),
        _ => false,
    };
    result["closure"] = json!({"canClose": owner || admin});
    result["followsFrom"] = super::lifecycle::follows_from(state, actor, id).await?;
    Ok(result)
}

async fn project_questions(state: &AppState, id: Uuid) -> AppResult<Value> {
    let questions=sqlx::query("SELECT id,version_id,text,assignee_id,answer,status,evidence,created_at FROM workspace_questions WHERE thread_id=$1 ORDER BY created_at,id").bind(id).fetch_all(&state.pool).await?;
    let questions=questions.into_iter().map(|row|{
        let evidence:Value=row.get("evidence");
        json!({"id":row.get::<Uuid,_>("id"),"versionId":row.get::<Option<String>,_>("version_id"),"text":row.get::<String,_>("text"),"assigneeId":row.get::<Option<Uuid>,_>("assignee_id"),"answer":row.get::<Option<String>,_>("answer"),"status":row.get::<String,_>("status"),"evidence":evidence["evidence"].as_str().or_else(||evidence["context"].as_str()).unwrap_or(""),"receipt":evidence,"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")})
    }).collect::<Vec<_>>();
    Ok(json!(questions))
}

/// The viewer's own thread messages that Chief did not receive, by operation ID. Each
/// value is the original command, which the viewer resends unchanged to retry it.
/// Only the author can resend: the command is keyed by its actor.
async fn undelivered_messages(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
) -> AppResult<std::collections::HashMap<String, Value>> {
    let rows = sqlx::query("SELECT operation_id,request FROM commands WHERE org_id=$1 AND actor_id=$2 AND state=$3 AND result IS NULL AND kind IN ('external:message','external:forward_message') AND request->>'threadId'=$4")
        .bind(org)
        .bind(actor)
        .bind(super::commands::UNDELIVERED)
        .bind(thread.to_string())
        .fetch_all(&state.pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let operation: String = row.get("operation_id");
            let request: Value = row.get("request");
            let retry = json!({"operationId":operation,"expectedVersion":request["expectedVersion"],"action":request["action"],"payload":request["payload"]});
            (operation, retry)
        })
        .collect())
}

fn merge_object(target: &mut Value, patch: &Value) {
    if !target.is_object() {
        *target = json!({});
    }
    if let Some(object) = patch.as_object() {
        for (key, value) in object {
            target[key] = value.clone();
        }
    }
}

/// Saved command receipts remain durable; read-owned evidence must be refreshed
/// or absent. A sparse refresh must never resurrect an older accepted revision.
fn merge_backend_projection(target: &mut Value, patch: &Value) {
    if let Some(fields) = target.as_object_mut() {
        for field in [
            "summary",
            "checkpoint",
            "mergeCheckpoint",
            "preview",
            "acceptance",
            "acceptanceEligible",
            "changes",
            "release",
            "findings",
            "inputsPending",
            "sourceStatus",
            "signalsStatus",
        ] {
            fields.remove(field);
        }
    }
    merge_object(target, patch);
}

fn artifact_ids(versions: &Value) -> Vec<Value> {
    versions
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|version| version.get("documentId").cloned())
        .collect()
}

/// Cache service-issued immutable preview identities for the UI's revision history.
/// The cache is presentation evidence; it does not authorize promotion.
async fn project_delivery(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    result: &mut Value,
) -> AppResult<()> {
    let backend = result["backend"].clone();
    let checkpoint = &backend["checkpoint"];
    let preview = &backend["preview"];
    if let (Some(preview_id), Some(validation), Some(commit)) = (
        preview["preview_id"].as_str(),
        preview["validation_id"].as_str(),
        preview["commit_sha"].as_str(),
    ) && preview["state"] == "ready"
        && checkpoint["payload"]["validation_id"] == validation
        && checkpoint["payload"]["commit_sha"] == commit
    {
        let mut tx = state.pool.begin().await?;
        let stored = sqlx::query("SELECT data,version FROM resources WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let mut data: Value = stored.get("data");
        let mut versions = data["backendVersions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // A slower response must not append older evidence after a concurrent refresh.
        if result["version"].as_i64() == Some(stored.get::<i64, _>("version"))
            && !versions.iter().any(|v| v["previewId"] == preview_id)
        {
            let number = versions.len() + 1;
            let checks=checkpoint["payload"]["passed_checks"].as_array().cloned().unwrap_or_default().into_iter().enumerate().map(|(index,check)|json!({"id":format!("{validation}:{index}"),"label":check.as_str().or_else(||check["name"].as_str()).unwrap_or("Validated checkpoint check"),"status":"passed","evidence":check.as_str().or_else(||check["evidence"].as_str()).unwrap_or(""),"receipt":check})).collect::<Vec<_>>();
            let changes = if backend["changes"]["head_sha"] == commit {
                backend["changes"]["files"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            versions.push(json!({"id":validation,"number":number,"description":result["title"],"at":chrono::Utc::now(),"commit":commit,"previewId":preview_id,"artifactDigest":preview["artifact_digest"],"artifactVersions":result["executionArtifactVersions"],"brief":result["executionBrief"],"changes":changes,"preview":{"status":"ready","url":preview["url"],"checks":checks}}));
            data["backendVersions"] = json!(versions);
            sqlx::query(
                "UPDATE resources SET data=$2,version=version+1,updated_at=now() WHERE id=$1",
            )
            .bind(id)
            .bind(data)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", id).await;
    }
    let data: Value = sqlx::query_scalar("SELECT data FROM resources WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    let stored_versions = data["backendVersions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // Every historical revision retains its own source audience after later edits. These are
    // read after the live refresh above may have appended one, and checked then, so a source
    // that became unreadable during that slow read hides its versions in this response.
    let documents = stored_versions
        .iter()
        .filter_map(visibility::version_documents)
        .flatten()
        .map(|document| (org, document));
    let readable = visibility::readable(state, actor, documents).await?;
    let (mut versions, restricted_versions): (Vec<Value>, Vec<Value>) = stored_versions
        .into_iter()
        .partition(|version| visibility::version_visible(version, &readable));
    for version in &mut versions {
        if version["commit"] == backend["changes"]["head_sha"] {
            version["changes"] = backend["changes"]["files"].clone();
        }
    }
    let visible_findings = backend["findings"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|finding| {
            !restricted_versions.iter().any(|version| {
                finding["source_ref"].as_str()
                    == Some(&format!(
                        "studio:{id}:checkpoint:{}",
                        version["id"].as_str().unwrap_or("")
                    ))
                    || (finding["commit_sha"].is_string()
                        && finding["commit_sha"] == version["commit"])
            })
        })
        .collect::<Vec<_>>();
    result["backend"]["findings"] = json!(visible_findings);
    for (key, validation_key) in [
        ("acceptance", "validation_id"),
        ("release", "validation_id"),
    ] {
        let evidence = if key == "acceptance" {
            &backend[key]["payload"]
        } else {
            &backend[key]
        };
        if restricted_versions
            .iter()
            .any(|version| version["id"] == evidence[validation_key])
        {
            result["backend"]
                .as_object_mut()
                .map(|object| object.remove(key));
        }
    }
    let findings=visible_findings.into_iter().map(|finding|{
        let merge_validation = backend["mergeCheckpoint"]["payload"]["validation_id"].as_str();
        let released_merge_source = merge_validation.is_some_and(|validation| finding["source_ref"].as_str() == Some(&format!("studio:{id}:checkpoint:{validation}")));
        let version = if released_merge_source {
            versions.iter().find(|version| version["id"] == backend["checkpoint"]["payload"]["validation_id"] && version["commit"] == backend["checkpoint"]["payload"]["commit_sha"] && version["artifactDigest"] == backend["preview"]["artifact_digest"])
        } else {
            versions.iter().find(|version|finding["source_ref"].as_str()==Some(&format!("studio:{id}:checkpoint:{}",version["id"].as_str().unwrap_or(""))) || finding["commit_sha"]==version["commit"])
        };
        let resolutions=finding["resolutions"].as_array().cloned().unwrap_or_default();
        json!({"id":finding["id"],"versionId":version.map(|v|v["id"].clone()).unwrap_or(Value::Null),"stage":"runtime","title":finding["summary"],"evidence":finding["source_ref"],"status":finding["status"],"scope":finding["scope"].as_str().unwrap_or("unknown"),"resolution":resolutions.last().and_then(|r|r["summary"].as_str()).unwrap_or(""),"at":finding["created_at"],"receipt":finding})
    }).collect::<Vec<_>>();
    result["lifecycle"]["findings"] = json!(findings);
    let selected_current = versions
        .iter()
        .find(|version| {
            version["id"] == backend["checkpoint"]["payload"]["validation_id"]
                && version["commit"] == backend["checkpoint"]["payload"]["commit_sha"]
                && version["artifactDigest"] == backend["preview"]["artifact_digest"]
        })
        .or_else(|| versions.last());
    if let Some(current) = selected_current {
        result["revision"] = current["number"].clone();
        result["lifecycle"]["currentVersionId"] = current["id"].clone();
        result["lifecycle"]["versions"] = json!(versions);
        result["lifecycle"]["release"]["versionId"] = current["id"].clone();
        let release = &backend["release"];
        let current_release = release["commit_sha"] == current["commit"]
            && release["validation_id"] == current["id"]
            && release["artifact_digest"] == current["artifactDigest"]
            && backend["checkpoint"]["payload"]["commit_sha"] == current["commit"]
            && backend["checkpoint"]["payload"]["validation_id"] == current["id"]
            && backend["preview"]["artifact_digest"] == current["artifactDigest"]
            && backend["inputsPending"] == false;
        result["lifecycle"]["release"]["status"] = json!(match release["state"]
            .as_str()
            .filter(|_| current_release)
        {
            Some("succeeded") => "verified",
            Some("failed") => "recovery-required",
            Some("running") | Some("pending") => "deploying",
            _ => "awaiting-approval",
        });
        if !current_release && backend["acceptanceEligible"] == true {
            result["lifecycle"]["release"]["status"] =
                json!(if result["lifecycle"]["release"]["policy"] == "hold" {
                    "held"
                } else {
                    "ready"
                });
        }
        if current_release && release["state"] == "failed" {
            result["lifecycle"]["release"]["evidence"] = json!(
                release["error"]
                    .as_str()
                    .or_else(|| release["failure_reason"].as_str())
                    .unwrap_or("Release failed.")
            );
        }
        // The fresh owning integration decides phase. Historical versions and
        // release receipts cannot override a newer or unresolved Run revision.
        result["records"]["prototypes"]=json!(versions.iter().map(|v|json!({"id":v["previewId"],"threadId":id,"title":result["title"],"revision":v["number"],"versionId":v["id"],"url":v["preview"]["url"],"commit":v["commit"],"artifactDigest":v["artifactDigest"],"changes":v["changes"],"brief":v["brief"],"artifactIds":artifact_ids(&v["artifactVersions"]),"artifactVersions":v["artifactVersions"],"at":v["at"]})).collect::<Vec<_>>());
        if let Some(acceptance) = backend["acceptance"].get("payload")
            && let Some(accepted) = versions.iter().find(|version| {
                version["id"] == acceptance["validation_id"]
                    && version["commit"] == acceptance["commit_sha"]
                    && version["artifactDigest"] == acceptance["artifact_digest"]
            })
        {
            result["lifecycle"]["reviews"]=json!(acceptance["approval_decisions"].as_array().cloned().unwrap_or_default().into_iter().enumerate().map(|(i,a)|json!({"id":format!("{}:{i}",acceptance["validation_id"]),"versionId":acceptance["validation_id"],"actorId":a["reviewer_id"],"decision":"approved","comment":"","at":acceptance["accepted_at"]})).collect::<Vec<_>>());
            result["records"]["approvals"] = json!([{"id":backend["acceptance"]["operationId"],"threadId":id,"title":result["title"],"revision":accepted["number"],"prototypeId":accepted["previewId"],"artifactIds":artifact_ids(&acceptance["artifact_versions"]),"artifactVersions":acceptance["artifact_versions"],"status":"approved","approvedBy":acceptance["actor_id"],"approvedAt":acceptance["accepted_at"],"at":acceptance["accepted_at"]}]);
        }
        if release["state"] == "succeeded"
            && let Some(released) = versions.iter().find(|version| {
                version["commit"] == release["commit_sha"]
                    && version["id"] == release["validation_id"]
                    && version["artifactDigest"] == release["artifact_digest"]
            })
        {
            result["records"]["releases"] = json!([{"id":release["idempotency_key"],"threadId":id,"title":result["title"],"revision":released["number"],"prototypeId":released["previewId"],"artifactIds":artifact_ids(&released["artifactVersions"]),"artifactVersions":released["artifactVersions"],"environment":"Local","at":release["updated_at"],"receipt":release}]);
        }
    }
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    result["version"] = json!(version);
    Ok(())
}

/// Only server-side integrations call this after verifying downstream receipts.
pub async fn record_backend_state(pool: &sqlx::PgPool, id: Uuid, patch: &Value) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT id FROM workspace_threads WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Some(run) = patch["runId"].as_str() {
        sqlx::query("UPDATE workspace_threads SET run_id=$2 WHERE id=$1")
            .bind(id)
            .bind(run)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(phase) = patch["phase"].as_str() {
        if !["discovery", "building", "prototype", "review", "released"].contains(&phase) {
            return Err(AppError::Invalid("Invalid backend phase.".into()));
        }
        sqlx::query("UPDATE workspace_threads SET phase=$2 WHERE id=$1")
            .bind(id)
            .bind(phase)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(revision) = patch["revision"].as_i64() {
        let revision = i32::try_from(revision)
            .map_err(|_| AppError::Invalid("Invalid backend revision.".into()))?;
        sqlx::query("UPDATE workspace_threads SET revision=GREATEST(revision,$2) WHERE id=$1")
            .bind(id)
            .bind(revision)
            .execute(&mut *tx)
            .await?;
    }
    let backend = patch.get("backend").cloned().unwrap_or_else(|| json!({}));
    sqlx::query("UPDATE resources SET version=version+1,updated_at=now(),data=jsonb_set(data,'{backend}',COALESCE(data->'backend','{}'::jsonb) || $2) WHERE id=$1").bind(id).bind(backend).execute(&mut *tx).await?;
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(pool, "thread", id).await;
    Ok(())
}

/// A thread message as people read it: its identity, author, text and time, the operation ID of
/// the command that stored it, with its provenance (a forward's source, destination and
/// delivery) as fields of its own.
pub(super) fn message(row: &sqlx::postgres::PgRow) -> Value {
    let mut item = json!({"id":row.get::<Uuid,_>("id"),"authorId":row.get::<Uuid,_>("author_id"),"author":row.get::<String,_>("name"),"text":row.get::<String,_>("text"),"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),"operationId":row.get::<String,_>("operation_id")});
    if let Some(provenance) = row.get::<Value, _>("provenance").as_object() {
        for (key, value) in provenance {
            item[key] = value.clone();
        }
    }
    item
}

/// A `workspace_reviews` row as an artifact lists it.
pub(super) fn review(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"reviewerId":row.get::<Uuid,_>("reviewer_id"),"requestedBy":row.get::<Uuid,_>("requested_by"),"checkpointId":row.get::<Uuid,_>("checkpoint_id"),"version":row.get::<i64,_>("document_version"),"status":row.get::<String,_>("status"),"comment":row.get::<String,_>("comment"),"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),"decidedAt":row.get::<Option<chrono::DateTime<chrono::Utc>>,_>("decided_at")})
}

/// An artifact's reviews of its current version, and the status they give it: approved once
/// every review that wasn't cancelled approved it, pending while any is open, else a draft.
pub(super) fn current_reviews(reviews: Vec<Value>, current: i64) -> (Vec<Value>, &'static str) {
    let reviews: Vec<Value> = reviews
        .into_iter()
        .filter(|r| r["version"] == current)
        .collect();
    let active: Vec<&Value> = reviews
        .iter()
        .filter(|r| r["status"] != "cancelled")
        .collect();
    let status = if active.is_empty() {
        "draft"
    } else if active.iter().all(|r| r["status"] == "approved") {
        "approved"
    } else {
        "pending"
    };
    (reviews, status)
}

/// The threads among `threads` with an open execution question assigned to `viewer`, read in
/// one statement for any number of threads. A thread's detail decides the same from the
/// questions it projects.
pub(crate) async fn open_questions(
    state: &AppState,
    viewer: Uuid,
    threads: &[Uuid],
) -> AppResult<std::collections::HashSet<Uuid>> {
    open_questions_in_tx(&state.pool, viewer, threads).await
}

pub(super) async fn open_questions_in_tx<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    viewer: Uuid,
    threads: &[Uuid],
) -> AppResult<std::collections::HashSet<Uuid>> {
    Ok(sqlx::query_scalar("SELECT DISTINCT thread_id FROM workspace_questions WHERE thread_id=ANY($1) AND status='open' AND assignee_id=$2")
        .bind(threads).bind(viewer).fetch_all(executor).await?.into_iter().collect())
}

/// A thread's team-work attention (none without team work) with the stage and state a person
/// sees for the thread, from `lifecycle`. A thread's status and the thread list both give this.
pub(crate) fn thread_attention(
    attention: Option<Value>,
    phase: &str,
    execution: Option<&str>,
    source_access: bool,
    asked: bool,
) -> Value {
    let mut attention = attention.unwrap_or_else(|| json!({"waitingFor": null}));
    let (stage, state) = lifecycle(phase, execution, &attention, source_access, asked);
    let (stage, state) = (stage.to_owned(), state.to_owned());
    // Every reader maps this key to its own words; none matches on the stage text.
    attention["key"] = json!(state_key(stage.as_str(), state.as_str()));
    attention["stage"] = json!(stage);
    attention["state"] = json!(state);
    attention
}

/// A machine key for a thread's state: `done`, `done_no_change` (completed with no change merged),
/// `stopped`, `in_progress`, `open` or `needs_you`. Stages are display words and may change.
pub(crate) fn state_key(stage: &str, state: &str) -> &'static str {
    match (state, stage) {
        ("Done", "Execution complete") => "done_no_change",
        ("Done", "Execution stopped") => "stopped",
        ("Done", _) => "done",
        ("Working", _) => "in_progress",
        ("Open", _) => "open",
        _ => "needs_you",
    }
}

/// The state of a thread that waits for nobody and has no work under way.
pub(crate) const OPEN: &str = "Open";

/// The stage and state a person sees for a thread, from its phase, its execution's status, its
/// team work's attention and whether an open execution question is assigned to the viewer
/// (`asked`). A viewer who can't read the execution's sources sees neither its outcome, its
/// progress nor its questions. The thread list and a thread's status both use it, so one
/// thread gives one answer to every viewer.
pub(crate) fn lifecycle<'a>(
    phase: &str,
    execution: Option<&str>,
    attention: &'a Value,
    source_access: bool,
    asked: bool,
) -> (&'a str, &'a str) {
    if !source_access {
        return ("Execution access restricted", "Needs you");
    }
    if asked {
        return ("Question for you", "Needs you");
    }
    match execution {
        Some("failed") => ("Execution failed", "Needs you"),
        Some("paused") => ("Execution paused", "Needs you"),
        Some("cancelled") => ("Execution cancelled", "Needs you"),
        Some("blocked" | "uncertain") => ("Execution needs attention", "Needs you"),
        _ => match phase {
            "building" => ("Execution in progress", "Working"),
            "prototype" => ("Review the preview", "Needs you"),
            "review" => ("Release review", "Needs you"),
            "released" => ("Released", "Done"),
            // Delegated team work keeps the discovery phase; its own attention says whether
            // it is in progress or what it is waiting for. A thread with neither team work nor
            // outside work (a quiet record thread) waits for nobody: it is open.
            _ => match (attention["stage"].as_str(), attention["state"].as_str()) {
                (Some(stage), Some(state)) => (stage, state),
                _ => ("Shape the idea", OPEN),
            },
        },
    }
}

/// The conversation with Chief that opened thread `thread`, when it was opened from one:
/// delivery work names it in `team_delegations`, a record-only thread in its `thread.origin`
/// audit event (`team_work.rs` `record_only`). Gives when, by whom, and the conversation's id
/// only when `actor` may read it: a conversation with Chief is its member's own.
async fn origin(state: &AppState, actor: Uuid, org: Uuid, thread: Uuid) -> AppResult<Value> {
    let row = sqlx::query("SELECT o.conversation_id,o.created_at,u.name FROM (SELECT conversation_id,created_at FROM team_delegations WHERE thread_id=$1 UNION ALL SELECT (data->>'conversationId')::uuid,created_at FROM audit_events WHERE org_id=$2 AND resource_id=$1 AND action='thread.origin') o LEFT JOIN agent_conversations c ON c.id=o.conversation_id AND c.org_id=$2 LEFT JOIN users u ON u.id=c.creator_id ORDER BY o.created_at LIMIT 1")
        .bind(thread)
        .bind(org)
        .fetch_optional(&state.pool)
        .await?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let conversation: Uuid = row.get("conversation_id");
    let readable = state
        .authz
        .check(actor, org, conversation, "read")
        .await
        .is_ok();
    Ok(json!({
        "conversationId": readable.then_some(conversation),
        "at": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
        "by": row.get::<Option<String>, _>("name"),
    }))
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn lifecycle_orders_access_then_question_then_execution_then_phase_then_team_work() {
        let waiting = json!({"stage":"Waiting on you: answer a question","state":"Needs you"});
        let none = Value::Null;
        let restricted = ("Execution access restricted", "Needs you");
        let question = ("Question for you", "Needs you");
        // Phase, execution status, team work's attention, source access and whether an open
        // question is the viewer's, then the answer.
        type Case<'a> = (
            &'a str,
            Option<&'a str>,
            &'a Value,
            bool,
            bool,
            (&'a str, &'a str),
        );
        let cases: &[Case] = &[
            // A viewer without source access sees neither outcome, progress nor questions.
            ("building", Some("failed"), &none, false, false, restricted),
            ("discovery", None, &waiting, false, false, restricted),
            ("prototype", None, &none, false, true, restricted),
            // The viewer's open question comes before the execution's outcome and the phase.
            ("building", Some("failed"), &none, true, true, question),
            ("prototype", Some("running"), &none, true, true, question),
            ("discovery", None, &waiting, true, true, question),
            // An execution's outcome comes before the phase.
            (
                "building",
                Some("failed"),
                &none,
                true,
                false,
                ("Execution failed", "Needs you"),
            ),
            (
                "released",
                Some("paused"),
                &none,
                true,
                false,
                ("Execution paused", "Needs you"),
            ),
            (
                "building",
                Some("cancelled"),
                &none,
                true,
                false,
                ("Execution cancelled", "Needs you"),
            ),
            (
                "building",
                Some("blocked"),
                &none,
                true,
                false,
                ("Execution needs attention", "Needs you"),
            ),
            (
                "building",
                Some("uncertain"),
                &none,
                true,
                false,
                ("Execution needs attention", "Needs you"),
            ),
            // A running or finished execution leaves the phase to decide.
            (
                "building",
                Some("running"),
                &waiting,
                true,
                false,
                ("Execution in progress", "Working"),
            ),
            (
                "prototype",
                None,
                &none,
                true,
                false,
                ("Review the preview", "Needs you"),
            ),
            (
                "review",
                None,
                &none,
                true,
                false,
                ("Release review", "Needs you"),
            ),
            (
                "released",
                Some("succeeded"),
                &none,
                true,
                false,
                ("Released", "Done"),
            ),
            // In discovery, team work's attention decides; without it the thread is open and
            // waits for nobody (Foundry, 24 November 2026: record threads read "Needs you").
            (
                "discovery",
                None,
                &waiting,
                true,
                false,
                ("Waiting on you: answer a question", "Needs you"),
            ),
            (
                "discovery",
                None,
                &none,
                true,
                false,
                ("Shape the idea", "Open"),
            ),
            (
                "discovery",
                None,
                &json!({"stage":"Working"}),
                true,
                false,
                ("Shape the idea", "Open"),
            ),
            // Foundry's record thread with a local session: outside attention says in progress.
            (
                "discovery",
                None,
                &json!({"stage":"In progress","state":"Working","waitingFor":null}),
                true,
                false,
                ("In progress", "Working"),
            ),
        ];
        for (phase, execution, attention, access, asked, expected) in cases {
            assert_eq!(
                lifecycle(phase, *execution, attention, *access, *asked),
                *expected,
                "{phase} {execution:?} {attention} access={access} asked={asked}"
            );
        }
    }
}
