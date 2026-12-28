use super::visibility;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use futures::stream::{self, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

struct AttachStory {
    attached_by: String,
    attached_at: chrono::DateTime<chrono::Utc>,
    published_at: Option<String>,
    published_by: Option<String>,
}

const THREAD_ACTIONS: [&str; 8] = [
    "read",
    "edit",
    "comment",
    "manage_access",
    "review",
    "approve",
    "execute",
    "release",
];

pub async fn project_thread(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    studio_identity::authz::ensure_request_cache(project_thread_inner(state, actor, id)).await
}

pub(super) struct ThreadStamp {
    pub org: Uuid,
    pub key: [u8; 32],
    pub own_writes: i64,
}

/// Computes a private per-viewer invalidation key for `GET /api/v1/threads/:id`
/// in one read-only SQL query before running the full 15+-query + S3/RPC projection.
///
/// Returns `Ok(None)` (forcing the full projection + body-hash ETag) whenever a thread has
/// live remote state or delegated work (`backend_runs`, provisioned Signals backend,
/// `team_work`, `team_deliveries`, or an org GitHub installation) whose response can change
/// without mutating local rows or whose `teamWork.activity.observedAt` is intentionally part
/// of the ETag. The stamp includes hidden activity and must never be sent to the client.
pub(super) async fn thread_fast_stamp(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<Option<ThreadStamp>> {
    let row = sqlx::query(
        r#"SELECT
            r.org_id,
            -- Keep read-after-write invalidation for the viewer's own changes
            -- and decisions, even before Source or guidance can project them.
            (SELECT count(*) FROM source_submissions WHERE thread_id = r.id AND requested_by = $2)
            + (SELECT count(*) FROM knowledge_file_acceptances WHERE thread_id = r.id AND actor_id = $2)
            AS own_writes,
            CASE
                WHEN EXISTS(SELECT 1 FROM backend_runs WHERE thread_id = r.id)
                  OR (p.backend_tenant_id IS NOT NULL AND p.backend_project_id IS NOT NULL)
                  OR EXISTS(SELECT 1 FROM team_work WHERE thread_id = r.id)
                  OR EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id = r.id)
                  OR EXISTS(SELECT 1 FROM github_installations WHERE org_id = r.org_id)
                THEN NULL
                ELSE concat_ws('|',
                r.version::text,
                extract(epoch FROM r.updated_at)::text,
                COALESCE(r.project_id::text, ''),
                md5(r.data::text),
                t.title,
                md5(t.brief),
                t.phase,
                t.revision::text,
                t.release_policy,
                COALESCE(t.run_id, ''),
                COALESCE(t.follows_from::text, ''),
                md5(t.build_config::text),
                COALESCE(p.name, ''),
                COALESCE(extract(epoch FROM p.archived_at)::text, ''),
                o.auth_revision::text,
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(bit_xor(hash_record_extended(ROW(id, resource_id, subject_type, subject_id, effect, role_id), 0))::text, '0')
                    FROM authz_grants
                    WHERE org_id = r.org_id AND (expires_at IS NULL OR expires_at > now())
                ), ''),
                COALESCE((
                    SELECT m.kind || ':' || m.active::text
                    FROM memberships m
                    WHERE m.org_id = r.org_id AND m.user_id = $2
                ), ''),
                (SELECT count(*)::text FROM authz_roles WHERE org_id = r.org_id),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(string_agg(resource_id::text, ',' ORDER BY resource_id), '')
                    FROM workspace_pins
                    WHERE user_id = $2 AND thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || md5(COALESCE(string_agg(m.user_id::text || ':' || m.role || ':' || u.name, ',' ORDER BY m.user_id), ''))
                    FROM workspace_thread_members m
                    JOIN users u ON u.id = m.user_id
                    WHERE m.thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '') || ':' || COALESCE(max(id::text), '')
                    FROM workspace_links
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '') || ':' || COALESCE(max(id::text), '') || ':' || COALESCE(sum(length(text))::text, '0')
                    FROM workspace_messages
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '')
                    FROM workspace_attachments
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '')
                    FROM commands
                    WHERE org_id = r.org_id AND actor_id = $2 AND state = $3 AND result IS NULL
                      AND kind IN ('external:message', 'external:forward_message')
                      AND request->>'threadId' = r.id::text
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(rd.updated_at))::text, '') || ':' || COALESCE(bit_xor(hash_record_extended(ROW(rd.id, rd.parent_id, rd.version), 0))::text, '')
                    FROM workspace_discussions d
                    JOIN resources rd ON rd.id = d.id
                    WHERE d.thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(a.created_at))::text, '') || ':' || COALESCE(extract(epoch FROM max(ra.updated_at))::text, '') || ':' || COALESCE(bit_xor(hash_record_extended(ROW(ra.id, ra.parent_id, ra.version), 0))::text, '')
                    FROM workspace_artifacts a
                    JOIN resources ra ON ra.id = a.document_id
                    WHERE a.thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '') || ':' || COALESCE(extract(epoch FROM max(decided_at))::text, '') || ':' || md5(COALESCE(string_agg(id::text || ':' || status, ',' ORDER BY id), ''))
                    FROM workspace_reviews
                    WHERE thread_id = r.id
                       OR document_id IN (SELECT document_id FROM workspace_artifacts WHERE thread_id = r.id)
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(accepted_at))::text, '')
                    FROM knowledge_file_acceptances
                    WHERE thread_id = r.id
                       OR project_id = r.project_id
                       OR file_id IN (SELECT document_id FROM workspace_artifacts WHERE thread_id = r.id)
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || md5(COALESCE(string_agg(file_id::text || ':' || revision::text || ':' || applicability, ',' ORDER BY file_id), ''))
                    FROM knowledge_file_proposals
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT revision::text
                    FROM knowledge_file_heads
                    WHERE project_id = r.project_id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(max(id)::text, '')
                    FROM audit_events
                    WHERE org_id = r.org_id
                      AND (
                          resource_id = r.id
                          OR resource_id IN (SELECT document_id FROM workspace_artifacts WHERE thread_id = r.id)
                      )
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '')
                    FROM agent_conversations
                    WHERE thread_id = r.id
                       OR thread_id IN (SELECT document_id FROM workspace_artifacts WHERE thread_id = r.id)
                       OR thread_id IN (SELECT id FROM workspace_discussions WHERE thread_id = r.id)
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '') || ':' || COALESCE(max(id::text), '')
                    FROM thread_activity
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(GREATEST(placed_at, renewed_at, ended_at, expires_at)))::text, '')
                    FROM release_holds
                    WHERE thread_id = r.id AND (ended_at IS NULL OR ended_at > now() - interval '1 day')
                ), ''),
                COALESCE((
                    SELECT subscribed::text || ':' || reason || ':' || extract(epoch FROM updated_at)::text
                    FROM thread_subscriptions
                    WHERE thread_id = r.id AND member_id = $2
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(created_at))::text, '') || ':' || md5(COALESCE(string_agg(id::text || ':' || status || ':' || COALESCE(answer, ''), ',' ORDER BY id), ''))
                    FROM workspace_questions
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(a.attached_at))::text, '') || ':' || COALESCE(extract(epoch FROM max(a.removed_at))::text, '') || ':' || COALESCE(extract(epoch FROM max(m.ready_at))::text, '') || ':' || md5(COALESCE(string_agg(a.id::text || ':' || m.state || ':' || COALESCE(a.removed_at::text, ''), ',' ORDER BY a.id), ''))
                    FROM media_attachments a
                    JOIN media m ON m.id = a.media_id
                    WHERE (a.target_kind = 'thread' AND a.target_id = r.id::text)
                       OR (a.target_kind = 'change' AND a.target_id IN (SELECT 'submission:' || s.id::text FROM source_submissions s WHERE s.thread_id = r.id))
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(extract(epoch FROM max(updated_at))::text, '') || ':' || md5(COALESCE(string_agg(id::text || ':' || state || ':' || head_sha || ':' || COALESCE(description, ''), ',' ORDER BY id), ''))
                    FROM source_submissions
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT state || ':' || COALESCE(reason, '') || ':' || COALESCE(note, '') || ':' || extract(epoch FROM set_at)::text
                    FROM thread_closures
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT count(*)::text || ':' || COALESCE(max(incident_id::text), '')
                    FROM signals_discovery_jobs
                    WHERE thread_id = r.id
                ), ''),
                COALESCE((
                    SELECT f.title
                    FROM workspace_threads f
                    WHERE f.id = t.follows_from
                ), '')
            )
            END AS stamp
        FROM resources r
        JOIN workspace_threads t ON t.id = r.id
        JOIN organizations o ON o.id = r.org_id
        LEFT JOIN projects p ON p.id = r.project_id AND p.org_id = r.org_id
        WHERE r.id = $1"#,
    )
    .bind(id)
    .bind(actor)
    .bind(super::commands::UNDELIVERED)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;

    let Some(stamp): Option<String> = row.get("stamp") else {
        return Ok(None);
    };
    let org: Uuid = row.get("org_id");
    let mut hasher = Sha256::new();
    hasher.update(org.as_bytes());
    hasher.update(actor.as_bytes());
    hasher.update(b":");
    hasher.update(id.as_bytes());
    hasher.update(b":");
    hasher.update(stamp.as_bytes());
    let own_writes: i64 = row.get("own_writes");
    hasher.update(own_writes.to_be_bytes());
    Ok(Some(ThreadStamp {
        org,
        key: hasher.finalize().into(),
        own_writes,
    }))
}

async fn project_thread_inner(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let row = sqlx::query("SELECT r.org_id,r.project_id,r.version,r.data,r.created_at,r.updated_at,t.*,p.name AS project_name,(p.backend_tenant_id IS NOT NULL AND p.backend_project_id IS NOT NULL) AS backend_provisioned,(SELECT id FROM agent_conversations WHERE thread_id=r.id ORDER BY created_at,id LIMIT 1) AS thread_conversation_id,(SELECT evidence FROM backend_runs WHERE thread_id=r.id LIMIT 1) AS backend_run_evidence FROM resources r JOIN workspace_threads t ON t.id=r.id LEFT JOIN projects p ON p.id=r.project_id AND p.org_id=r.org_id WHERE r.id=$1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    let org: Uuid = row.get("org_id");
    let project_id: Option<Uuid> = row.get("project_id");
    let thread_version: i64 = row.get("version");
    let thread_data: Value = row.get("data");
    let backend_provisioned: bool = row.get("backend_provisioned");
    let thread_conversation_id: Option<Uuid> = row.get("thread_conversation_id");
    let evidence: Option<Value> = row.get("backend_run_evidence");
    let sources = evidence
        .as_ref()
        .map(crate::integrations::source_resource_ids);
    // Evaluate read + action permissions once up front; only re-evaluate after a
    // live remote backend refresh that could outlast a grant change.
    let mut permissions = state
        .authz
        .permissions(actor, org, id, &THREAD_ACTIONS)
        .await?;
    if !permissions.allows("read") {
        return Err(AppError::Forbidden);
    }

    // Acquire a single read connection for the core thread metadata queries so we
    // avoid ~12 sequential pool acquires per poll, and drop it before calling
    // downstream helpers that acquire from `state.pool`.
    let (
        (
            pins,
            members,
            links,
            message_rows,
            mut undelivered,
            discussion_rows,
            refs,
            conversation_entries,
            following,
            origin_row,
            initial_questions,
            readable,
        ),
        mut files,
    ) = tokio::try_join!(
        Box::pin(async {
            let mut conn = state.pool.acquire().await?;
            let pins = sqlx::query_scalar::<_, Uuid>(
                "SELECT resource_id FROM workspace_pins WHERE user_id=$1 AND thread_id=$2",
            )
            .bind(actor)
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
            let members = sqlx::query("SELECT u.id,u.name,m.role FROM workspace_thread_members m JOIN users u ON u.id=m.user_id WHERE m.thread_id=$1 ORDER BY CASE m.role WHEN 'owner' THEN 0 ELSE 1 END,u.name,u.id")
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
            let members = members
                .into_iter()
                .map(|r| {
                    json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"role":r.get::<String,_>("role")})
                })
                .collect::<Vec<_>>();
            let links = sqlx::query(
                "SELECT id,label,url FROM workspace_links WHERE thread_id=$1 ORDER BY created_at,id",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await?;
            let links = links
                .into_iter()
                .map(|r| {
                    json!({"id":r.get::<Uuid,_>("id"),"label":r.get::<String,_>("label"),"url":r.get::<String,_>("url")})
                })
                .collect::<Vec<_>>();
            let message_rows = sqlx::query("SELECT m.id,m.author_id,m.text,m.context_id,m.provenance,m.created_at,m.operation_id,u.name FROM workspace_messages m JOIN users u ON u.id=m.author_id WHERE thread_id=$1 ORDER BY m.created_at,m.id LIMIT 1000")
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
            let undelivered = undelivered_messages(&mut *conn, org, actor, id).await?;
            let discussion_rows = sqlx::query("SELECT d.id,d.title,d.handoff,r.parent_id FROM workspace_discussions d JOIN resources r ON r.id=d.id WHERE d.thread_id=$1 ORDER BY d.created_at,d.id")
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
            let refs = sqlx::query("SELECT document_id,kind,created_at FROM workspace_artifacts WHERE thread_id=$1 ORDER BY created_at,document_id")
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
            let conversation_entries =
                crate::thread_conversation::thread_entries(&mut conn, id, None, 200).await?;
            let following = crate::thread_conversation::subscription(&mut conn, id, actor).await?;
            let origin_row = thread_origin(&mut conn, org, id).await?;
            let initial_questions = if evidence.is_none() {
                Some(project_questions(&mut *conn, id).await?)
            } else {
                None
            };
            // The forwarded messages' sources, discussions and execution sources the detail names
            // are read-checked together under the thread's organization, as the list checks them.
            let mut named: Vec<Uuid> = Vec::new();
            named.extend(message_rows.iter().filter_map(|r| {
                visibility::forward_source(r.get::<Value, _>("provenance")["sourceId"].as_str())
            }));
            named.extend(discussion_rows.iter().map(|r| r.get::<Uuid, _>("id")));
            named.extend(sources.iter().flatten().flatten());
            // So are the documents its conversation entries name (`thread_conversation::readers`).
            let about = crate::thread_conversation::readers::documents(&conversation_entries);
            if !about.is_empty() {
                named.extend(about.iter().copied().chain(project_id));
            }
            let readable = if named.is_empty() {
                std::collections::HashSet::new()
            } else {
                visibility::readable_in_tx(
                    state,
                    &mut conn,
                    actor,
                    named.into_iter().map(|named| (org, named)),
                )
                .await?
            };
            let allowed = crate::thread_conversation::readers::settled(
                &mut conn, &about, project_id, &readable,
            )
            .await;
            let conversation_entries =
                crate::thread_conversation::readers::keep(conversation_entries, &allowed);
            Ok::<_, AppError>((
                pins,
                members,
                links,
                message_rows,
                undelivered,
                discussion_rows,
                refs,
                conversation_entries,
                following,
                origin_row,
                initial_questions,
                readable,
            ))
        }),
        Box::pin(super::attachments::by_message(state, id)),
    )?;

    let phase: String = row.get("phase");
    let brief: String = row.get("brief");
    let mut messages = Vec::new();
    let mut context_messages = HashMap::<Uuid, Vec<Value>>::new();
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

    // Project linked artifacts with bounded concurrency (preserving `refs` order)
    // so S3 + DB reads overlap without starving the connection pool.
    let artifact_results: Vec<_> = stream::iter(refs.into_iter().map(|reference| {
        let doc_id: Uuid = reference.get("document_id");
        let kind: String = reference.get("kind");
        let created_at: chrono::DateTime<chrono::Utc> = reference.get("created_at");
        async move {
            match crate::knowledge_files::artifacts::project(state, actor, doc_id).await {
                Ok(doc) => Ok(Some((doc_id, kind, created_at, doc))),
                Err(AppError::Forbidden | AppError::NotFound) => Ok(None),
                Err(error) => Err(error),
            }
        }
    }))
    .buffered(4)
    .collect()
    .await;
    let mut projected_artifacts = Vec::with_capacity(artifact_results.len());
    for item in artifact_results {
        if let Some(projected) = item? {
            projected_artifacts.push(projected);
        }
    }
    let doc_ids: Vec<Uuid> = projected_artifacts
        .iter()
        .map(|(doc_id, _, _, _)| *doc_id)
        .collect();
    let readable_discussion_ids: Vec<Uuid> = discussion_rows
        .iter()
        .map(|r| r.get::<Uuid, _>("id"))
        .filter(|context| readable.contains(context))
        .collect();
    let mut conv_target_ids: Vec<Uuid> =
        Vec::with_capacity(doc_ids.len() + readable_discussion_ids.len());
    conv_target_ids.extend(&doc_ids);
    conv_target_ids.extend(&readable_discussion_ids);

    // Batch all per-artifact reviews, reviewed versions, attach/review audit events,
    // acceptances, and artifact+discussion agent_conversations into single ANY($1)
    // queries on one connection.
    let mut reviews_by_doc: HashMap<Uuid, Vec<Value>> = HashMap::new();
    let mut reviewed_versions_by_doc: HashMap<
        Uuid,
        BTreeMap<(Uuid, i64), chrono::DateTime<chrono::Utc>>,
    > = HashMap::new();
    let mut attach_by_doc: HashMap<Uuid, AttachStory> = HashMap::new();
    let mut review_events_by_doc: HashMap<Uuid, Vec<Value>> = HashMap::new();
    let mut acceptance_by_doc: HashMap<Uuid, (chrono::DateTime<chrono::Utc>, Option<String>)> =
        HashMap::new();
    let mut conversations_by_target: HashMap<Uuid, Uuid> = HashMap::new();

    if !doc_ids.is_empty() || !conv_target_ids.is_empty() {
        let mut conn = state.pool.acquire().await?;
        if !doc_ids.is_empty() {
            let review_rows = sqlx::query(
                "SELECT document_id,id,checkpoint_id,document_version,reviewer_id,requested_by,status,comment,created_at,decided_at \
                 FROM workspace_reviews \
                 WHERE document_id=ANY($1) \
                 ORDER BY document_id,created_at,id",
            )
            .bind(&doc_ids)
            .fetch_all(&mut *conn)
            .await?;
            for r in &review_rows {
                let doc_id: Uuid = r.get("document_id");
                reviews_by_doc.entry(doc_id).or_default().push(review(r));
                let checkpoint_id: Uuid = r.get("checkpoint_id");
                let doc_ver: i64 = r.get("document_version");
                let created_at: chrono::DateTime<chrono::Utc> = r.get("created_at");
                reviewed_versions_by_doc
                    .entry(doc_id)
                    .or_default()
                    .entry((checkpoint_id, doc_ver))
                    .and_modify(|min_at| {
                        if created_at < *min_at {
                            *min_at = created_at;
                        }
                    })
                    .or_insert(created_at);
            }

            let audit_rows = sqlx::query(
                "SELECT e.resource_id,e.id,e.action,e.actor_id,e.data,e.created_at,tu.name AS actor_name \
                 FROM audit_events e \
                 LEFT JOIN users tu ON tu.id=e.actor_id \
                 WHERE e.org_id=$1 \
                   AND e.resource_id=ANY($2) \
                   AND ((e.action=$3 AND e.data->>'threadId'=$4) OR e.action='document_review') \
                 ORDER BY e.resource_id,e.id",
            )
            .bind(org)
            .bind(&doc_ids)
            .bind(crate::knowledge_files::thread::ATTACHED)
            .bind(id.to_string())
            .fetch_all(&mut *conn)
            .await?;
            for event in audit_rows {
                let doc_id: Uuid = event.get("resource_id");
                let action: String = event.get("action");
                let data: Value = event.get("data");
                if action == crate::knowledge_files::thread::ATTACHED {
                    if let Some(actor_name) = event.get::<Option<String>, _>("actor_name") {
                        attach_by_doc.entry(doc_id).or_insert_with(|| AttachStory {
                            attached_by: actor_name,
                            attached_at: event
                                .get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                            published_at: data["publishedAt"].as_str().map(str::to_owned),
                            published_by: data["publishedBy"].as_str().map(str::to_owned),
                        });
                    }
                } else if action == "document_review" {
                    review_events_by_doc.entry(doc_id).or_default().push(json!({
                        "id": format!("review-event:{}", event.get::<i64, _>("id")),
                        "reviewerId": event.get::<Option<Uuid>, _>("actor_id"),
                        "version": data["version"],
                        "status": data["decision"],
                        "comment": data["comment"],
                        "at": event.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
                    }));
                }
            }

            let acceptance_rows = sqlx::query(
                "SELECT DISTINCT ON (a.file_id) a.file_id,a.accepted_at,u.name AS accepted_by \
                 FROM knowledge_file_acceptances a \
                 LEFT JOIN users u ON u.id=a.actor_id \
                 WHERE a.file_id=ANY($1) AND a.action='accept' \
                 ORDER BY a.file_id,a.accepted_at DESC",
            )
            .bind(&doc_ids)
            .fetch_all(&mut *conn)
            .await?;
            for acc in acceptance_rows {
                acceptance_by_doc.insert(
                    acc.get::<Uuid, _>("file_id"),
                    (
                        acc.get::<chrono::DateTime<chrono::Utc>, _>("accepted_at"),
                        acc.get::<Option<String>, _>("accepted_by"),
                    ),
                );
            }
        }

        if !conv_target_ids.is_empty() {
            let conv_rows = sqlx::query(
                "SELECT DISTINCT ON (thread_id) thread_id,id \
                 FROM agent_conversations \
                 WHERE thread_id=ANY($1) \
                 ORDER BY thread_id,created_at,id",
            )
            .bind(&conv_target_ids)
            .fetch_all(&mut *conn)
            .await?;
            for c in conv_rows {
                conversations_by_target
                    .insert(c.get::<Uuid, _>("thread_id"), c.get::<Uuid, _>("id"));
            }
        }
    }

    let mut artifacts = Vec::with_capacity(projected_artifacts.len());
    let thread_revision = row.get::<i32, _>("revision");
    for (doc_id, kind, created_at, mut doc) in projected_artifacts {
        let current = doc["version"].as_i64().unwrap_or(1);
        let reviews = reviews_by_doc.remove(&doc_id).unwrap_or_default();
        let (reviews, status) = current_reviews(reviews, current);
        doc["id"] = json!(doc_id);
        doc["documentId"] = json!(doc_id);
        doc["threadId"] = json!(id);
        doc["kind"] = json!(crate::knowledge_files::artifacts::kind_of(&kind));
        doc["reviews"] = json!(reviews);
        doc["status"] = json!(status);
        doc["revision"] = json!(thread_revision);
        doc["at"] = json!(created_at);
        // Who put it on the thread (`knowledge_files/thread.rs`) and its latest
        // acceptance, for the thread page's timeline.
        if let Some(story) = attach_by_doc.remove(&doc_id) {
            doc["attachedBy"] = json!(story.attached_by);
            // A document put on the thread is dated by its own history: when and by whom it
            // was first published, and separately when it was put here (`attachedAt`). The
            // attach event keeps the first (`knowledge_files::thread::ATTACHED`); one put
            // here before it did is filled once at start (`keep_first_publications`).
            doc["attachedAt"] = json!(story.attached_at);
            let first = story
                .published_at
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
                .map(|at| {
                    (
                        at.with_timezone(&chrono::Utc),
                        story.published_by.unwrap_or_default(),
                    )
                });
            if let Some((at, by)) = first {
                doc["publishedAt"] = json!(at);
                doc["publishedBy"] = if by.is_empty() {
                    Value::Null
                } else {
                    json!(by)
                };
            }
        } else {
            doc["attachedBy"] = Value::Null;
        }
        let (accepted_at, accepted_by) = acceptance_by_doc
            .remove(&doc_id)
            .map_or((None, None), |(at, by)| (Some(at), by));
        doc["acceptedAt"] = json!(accepted_at);
        doc["acceptedBy"] = json!(accepted_by);
        doc["messages"] = json!(context_messages.remove(&doc_id).unwrap_or_default());
        doc["producer"] = json!("Studio");
        doc["pinned"] = json!(pins.contains(&doc_id));
        // Reviewed versions are exact knowledge revisions of the same file.
        // Historical `versions[].body` is not rendered on the thread detail poll path
        // (the web UI fetches historical revisions lazily via the knowledge versions API),
        // so reuse the already-loaded body for the current version and emit `null` for
        // unfetched historical revisions instead of `""` or per-revision S3 fetches.
        let mut reviewed: Vec<(Uuid, i64, chrono::DateTime<chrono::Utc>)> =
            reviewed_versions_by_doc
                .remove(&doc_id)
                .unwrap_or_default()
                .into_iter()
                .map(|((cp, ver), at)| (cp, ver, at))
                .collect();
        reviewed.sort_by_key(|(cp, _, at)| (*at, *cp));
        doc["versions"] = json!(project_artifact_versions(&doc, current, reviewed));
        doc["reviewEvents"] = json!(review_events_by_doc.remove(&doc_id).unwrap_or_default());
        doc["conversationId"] = json!(conversations_by_target.get(&doc_id).copied());
        artifacts.push(doc);
    }

    let mut discussions = Vec::new();
    for r in discussion_rows {
        let context: Uuid = r.get("id");
        if readable.contains(&context) {
            let conversation = conversations_by_target.get(&context).copied();
            discussions.push(json!({"id":context,"ownerId":id,"parentId":r.get::<Option<Uuid>,_>("parent_id"),"title":r.get::<String,_>("title"),"handoff":r.get::<String,_>("handoff"),"object":null,"recordIds":[],"messages":context_messages.remove(&context).unwrap_or_default(),"conversationId":conversation,"pinned":pins.contains(&context)}));
        }
    }

    let policy: String = row.get("release_policy");
    let mut result = json!({"id":id,"orgId":org,"projectId":project_id,"version":thread_version,"runId":row.get::<Option<String>,_>("run_id"),"title":row.get::<String,_>("title"),"brief":brief,"phase":phase,"revision":thread_revision,"approvedRevision":null,"feedback":"","project":row.get::<Option<String>,_>("project_name").unwrap_or_else(||"Workspace".into()),"summary":brief.chars().take(100).collect::<String>(),"age":"","members":members,"messages":messages,"records":{"artifacts":artifacts,"prototypes":[],"approvals":[],"releases":[],"events":[],"migrated":false},"jobs":{"context":links,"artifacts":[],"build":row.get::<Value,_>("build_config"),"secondApprover":"","signoffs":[],"documentDrafts":[]},"lifecycle":{"currentVersionId":"","versions":[],"questions":[],"reviews":[],"findings":[],"release":{"versionId":"","policy":policy,"status":"awaiting-approval","requiredReviewerIds":[]},"events":[]}});
    result["viewerId"] = json!(actor);
    result["pinned"] = json!(pins.contains(&id));
    result["discussions"] = json!(discussions);
    // What happened around it, attributed (`thread_conversation`), and whether the viewer follows it.
    result["conversation"] = json!(conversation_entries);
    result["following"] = following;
    // Holds placed from it that are in force (`thread_holds`); absent when it holds nothing.
    let holds = crate::managed_releases::thread_holds::in_force_on_thread(state, id).await?;
    if !holds.is_empty() {
        result["holds"] = json!(holds);
    }
    // Its list of remaining work with who claimed what (`thread_conversation::remaining`);
    // absent unless its "more coming" line is a list.
    {
        let mut conn = state.pool.acquire().await?;
        if let Some(list) = crate::thread_conversation::remaining::list(&mut conn, org, id).await? {
            result["moreComing"] = list.json();
        }
    }
    if thread_data["backend"].is_object() {
        result["backend"] = thread_data["backend"].clone();
    }
    let source_access = visibility::sources_readable(sources.as_ref(), &readable);
    let mut remote_refreshed = false;
    // External availability must not prevent access to durable human work.
    if source_access {
        result["executionArtifactVersions"] = evidence.as_ref().map_or_else(
            || json!([]),
            |evidence| evidence["artifactVersions"].clone(),
        );
        if evidence.is_some() || backend_provisioned {
            remote_refreshed = true;
        }
        // The backend projection rechecks access after its own waits: keep it uncached.
        let preloaded = crate::integrations::PreloadedThread {
            conversation_id: thread_conversation_id,
            backend_run_evidence: evidence.clone(),
            backend_provisioned,
        };
        match studio_identity::authz::without_request_cache(
            crate::integrations::project_thread_with_preloaded(state, actor, id, Some(preloaded)),
        )
        .await
        {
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
    if remote_refreshed {
        // The live refresh may outlast a grant change. Clear any request-scoped cache
        // and use one fresh evaluation for both the read gate and the action permissions
        // displayed to the viewer.
        studio_identity::authz::invalidate_request_cache();
        permissions = state
            .authz
            .permissions(actor, org, id, &THREAD_ACTIONS)
            .await?;
        if !permissions.allows("read") {
            return Err(AppError::Forbidden);
        }
    }
    result["permissions"] = json!(permissions);
    if !source_access {
        result["permissions"]["execute"] = json!(false);
        result["permissions"]["release"] = json!(false);
    }
    if source_access {
        // Owning projection discovers and persists new Horde questions above.
        // Read them after that refresh so the first response can act on them.
        result["lifecycle"]["questions"] = match initial_questions {
            Some(questions) => questions,
            None => project_questions(&state.pool, id).await?,
        };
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
    let owner = result["members"].as_array().is_some_and(|m| {
        m.iter()
            .any(|m| m["role"] == "owner" && m["id"] == json!(actor))
    });

    // Run independent secondary projections concurrently instead of stacking them
    // sequentially on the critical path. Box each future so `project_thread`'s
    // stack frame stays small in debug builds.
    let origin_fut = Box::pin(readable_origin(state, actor, org, origin_row));
    let local_sessions_fut = Box::pin(super::join::local_sessions(&state.pool, org, id));
    let media_fut = Box::pin(async {
        let items = crate::media::thread_media(state, actor, org, id).await?;
        if items.is_empty() {
            return Ok::<_, AppError>((items, Vec::new()));
        }
        let ids: Vec<Uuid> = items
            .iter()
            .filter_map(|item| item["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()))
            .collect();
        let evidence = match crate::media::change_evidence(state, &ids).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(thread = %id, ?error, "could not read which changes hold the thread's media; omitting changes");
                Vec::new()
            }
        };
        Ok((items, evidence))
    });
    let proposals_fut = Box::pin(crate::knowledge_files::acceptance::proposals(
        state, actor, org, id,
    ));
    let follows_from_fut = Box::pin(super::lifecycle::follows_from(state, actor, id));
    let team_work_fut = Box::pin(async {
        let mut team_work =
            crate::team_work::status_with(state, actor, org, id, Some(view)).await?;
        if let Some(project) = project_id {
            crate::team_work::add_source_changes(state, actor, org, project, id, &mut team_work)
                .await;
        }
        Ok::<_, AppError>(team_work)
    });
    let project_extras_fut = Box::pin(async {
        let Some(project) = project_id else {
            return Ok::<_, AppError>((None, None, false));
        };
        let project_perms = if owner {
            let can_read = state.authz.check(actor, org, project, "read").await.is_ok();
            (can_read, false)
        } else {
            let perms = state
                .authz
                .permissions(actor, org, project, &["read", "manage_access"])
                .await?;
            (perms.allows("read"), perms.allows("manage_access"))
        };
        let (guidance_res, incident) = if project_perms.0 {
            let (g, inc) = tokio::join!(
                Box::pin(crate::knowledge_files::guidance::for_thread(
                    state, actor, org, project, id
                )),
                Box::pin(crate::signal_discovery::incident_for_thread(
                    state, org, project, id
                )),
            );
            (Some(g), inc?)
        } else {
            (None, None)
        };
        Ok((guidance_res, incident, project_perms.1))
    });

    let (
        origin_val,
        local_sessions,
        (mut media, media_evidence),
        proposals,
        follows_from,
        team_work,
        (guidance_res, signal_incident, admin),
    ) = tokio::try_join!(
        origin_fut,
        local_sessions_fut,
        media_fut,
        proposals_fut,
        follows_from_fut,
        team_work_fut,
        project_extras_fut,
    )?;

    attach_visible_change_evidence(&mut media, &media_evidence, &team_work);
    result["localSessions"] = json!(local_sessions);
    result["media"] = json!(media);
    result["origin"] = origin_val;
    result["stage"] = team_work["attention"]["stage"].clone();
    result["state"] = team_work["attention"]["state"].clone();
    result["knowledgeProposals"] = proposals;
    result["teamWork"] = team_work;
    if let Some(guidance_res) = guidance_res {
        // Follows: what the thread really follows (`knowledge_files::guidance`). The flat
        // list keeps the current panel working; `guidance` is the data the panel reads.
        match guidance_res {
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
    }
    if let Some(incident) = signal_incident {
        result["signalIncidentId"] = json!(incident);
    }
    // Close and Reopen (`lifecycle.rs`): who may, and the thread this one follows from.
    result["closure"] = json!({"canClose": owner || admin});
    result["followsFrom"] = follows_from;
    Ok(result)
}

/// Attach live change-evidence links (`changes: [{ changeId, headSha }]`) onto each projected
/// thread media item, filtered strictly to change IDs already present in `team_work["sourceChanges"]`
/// so viewers without access to a change never see unauthorized, foreign, or hidden change IDs.
fn attach_visible_change_evidence(
    media: &mut [Value],
    evidence: &[(Uuid, String, Option<String>)],
    team_work: &Value,
) {
    if media.is_empty() || evidence.is_empty() {
        return;
    }
    let visible_changes: HashSet<&str> = team_work["sourceChanges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|change| change["id"].as_str())
        .collect();
    if visible_changes.is_empty() {
        return;
    }
    let mut by_media: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for (media_id, change_id, head_sha) in evidence {
        if !visible_changes.contains(change_id.as_str()) {
            continue;
        }
        by_media
            .entry(*media_id)
            .or_default()
            .push(json!({"changeId": change_id, "headSha": head_sha}));
    }
    for item in media.iter_mut() {
        let Some(media_id) = item["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else {
            continue;
        };
        if let Some(changes) = by_media.get(&media_id)
            && !changes.is_empty()
        {
            item["changes"] = json!(changes);
        }
    }
}

async fn project_questions<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    id: Uuid,
) -> AppResult<Value> {
    let questions = sqlx::query("SELECT id,version_id,text,assignee_id,answer,status,evidence,created_at FROM workspace_questions WHERE thread_id=$1 ORDER BY created_at,id")
        .bind(id)
        .fetch_all(executor)
        .await?;
    let questions = questions
        .into_iter()
        .map(|row| {
            let evidence: Value = row.get("evidence");
            json!({"id":row.get::<Uuid,_>("id"),"versionId":row.get::<Option<String>,_>("version_id"),"text":row.get::<String,_>("text"),"assigneeId":row.get::<Option<Uuid>,_>("assignee_id"),"answer":row.get::<Option<String>,_>("answer"),"status":row.get::<String,_>("status"),"evidence":evidence["evidence"].as_str().or_else(||evidence["context"].as_str()).unwrap_or(""),"receipt":evidence,"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")})
        })
        .collect::<Vec<_>>();
    Ok(json!(questions))
}

/// The viewer's own thread messages that Chief did not receive, by operation ID. Each
/// value is the original command, which the viewer resends unchanged to retry it.
/// Only the author can resend: the command is keyed by its actor.
async fn undelivered_messages<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
) -> AppResult<HashMap<String, Value>> {
    let rows = sqlx::query("SELECT operation_id,request FROM commands WHERE org_id=$1 AND actor_id=$2 AND state=$3 AND result IS NULL AND kind IN ('external:message','external:forward_message') AND request->>'threadId'=$4")
        .bind(org)
        .bind(actor)
        .bind(super::commands::UNDELIVERED)
        .bind(thread.to_string())
        .fetch_all(executor)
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

/// Build the `versions` array for a projected artifact.
/// Reuses the already-loaded `doc["body"]` for the current revision (matching
/// `knowledgeRevision`, or falling back to `doc_ver == current_version` when
/// `knowledgeRevision` is missing) and emits `null` for unfetched historical
/// revisions so consumers never misread an unfetched body as an empty deletion.
fn project_artifact_versions(
    doc: &Value,
    current_version: i64,
    reviewed: Vec<(Uuid, i64, chrono::DateTime<chrono::Utc>)>,
) -> Vec<Value> {
    let current_rev = doc["knowledgeRevision"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok());
    reviewed
        .into_iter()
        .map(|(revision, doc_ver, at)| {
            let is_current = match current_rev {
                Some(rev) => revision == rev,
                None => doc_ver == current_version,
            };
            let body = if is_current && !doc["body"].is_null() {
                doc["body"].clone()
            } else {
                Value::Null
            };
            json!({
                "id": revision,
                "checkpointId": revision,
                "revision": revision,
                "version": doc_ver,
                "title": doc["title"],
                "body": body,
                "at": at,
            })
        })
        .collect()
}

/// Cache service-issued immutable preview identities for the UI's revision history.
/// The cache is presentation evidence; it does not authorize promotion.
pub(super) async fn project_delivery(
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
        let version: i64 = stored.get("version");
        let mut versions = data["backendVersions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        // A slower response must not append older evidence after a concurrent refresh.
        if result["version"].as_i64() == Some(version)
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
            .bind(&data)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", id).await;
    }
    // Always re-read `resources.data` and `version` after the live refresh so a poll
    // never returns a stale `version` or `backendVersions` written concurrently.
    let stored = sqlx::query("SELECT data,version FROM resources WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    let data: Value = stored.get("data");
    let version: i64 = stored.get("version");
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
    result["version"] = json!(version);
    Ok(())
}

/// Only server-side integrations call this after verifying downstream receipts.
///
/// The receipt of a message in a discussion, or on a document, comes alone as
/// `backend.contextAgent`. When some readers of the thread can't read that place, it leaves
/// nothing on the thread, whose version, time and stored state they all share. The message and
/// its command still hold it.
pub async fn record_backend_state(
    state: &AppState,
    org: Uuid,
    id: Uuid,
    patch: &Value,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    if let Some(context) = patch["backend"]["contextAgent"]["resourceId"]
        .as_str()
        .and_then(|context| Uuid::parse_str(context).ok())
        && !state
            .authz
            .audience_is_subset_in_tx(&mut tx, org, context, id)
            .await?
    {
        return Ok(());
    }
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
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", id).await;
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

/// The conversation with Chief that opened a thread: which one, when, and whose it was.
pub(crate) struct Origin {
    pub conversation: Uuid,
    pub at: chrono::DateTime<chrono::Utc>,
    pub by: Option<String>,
}

/// The conversation with Chief that opened thread `thread`, when it was opened from one:
/// delivery work names it in `team_delegations`, a record-only thread in its `thread.origin`
/// audit event (`team_work.rs` `record_only`).
pub(crate) async fn thread_origin(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Option<Origin>> {
    let row = sqlx::query("SELECT o.conversation_id,o.created_at,u.name FROM (SELECT conversation_id,created_at FROM team_delegations WHERE thread_id=$1 UNION ALL SELECT (data->>'conversationId')::uuid,created_at FROM audit_events WHERE org_id=$2 AND resource_id=$1 AND action='thread.origin') o LEFT JOIN agent_conversations c ON c.id=o.conversation_id AND c.org_id=$2 LEFT JOIN users u ON u.id=c.creator_id ORDER BY o.created_at LIMIT 1")
        .bind(thread)
        .bind(org)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|row| Origin {
        conversation: row.get("conversation_id"),
        at: row.get("created_at"),
        by: row.get("name"),
    }))
}

/// The thread's origin as its page shows it: when, by whom, and the conversation's id only
/// when `actor` may read it: a conversation with Chief is its member's own.
async fn readable_origin(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    origin: Option<Origin>,
) -> AppResult<Value> {
    let Some(origin) = origin else {
        return Ok(Value::Null);
    };
    let readable = state
        .authz
        .check(actor, org, origin.conversation, "read")
        .await
        .is_ok();
    Ok(json!({
        "conversationId": readable.then_some(origin.conversation),
        "at": origin.at,
        "by": origin.by,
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

    #[test]
    fn project_artifact_versions_uses_null_for_historical_and_handles_missing_knowledge_revision() {
        let rev1 = Uuid::new_v4();
        let rev2 = Uuid::new_v4();
        let rev3 = Uuid::new_v4();
        let t1 = chrono::Utc::now();
        let t2 = t1 + chrono::Duration::seconds(1);
        let t3 = t1 + chrono::Duration::seconds(2);
        let reviewed = vec![(rev1, 1, t1), (rev2, 2, t2), (rev3, 3, t3)];

        // Normal case: `knowledgeRevision` present matches rev3; older versions get `null` (never `""`).
        let doc_with_rev = json!({
            "title": "Design Doc",
            "knowledgeRevision": rev3,
            "body": "Current v3 body",
        });
        let versions = project_artifact_versions(&doc_with_rev, 3, reviewed.clone());
        assert_eq!(versions.len(), 3);
        assert!(versions[0]["body"].is_null());
        assert!(versions[1]["body"].is_null());
        assert_eq!(versions[2]["body"], json!("Current v3 body"));

        // Fallback case: `knowledgeRevision` missing/null still preserves the current version's body
        // via `doc_ver == current_version`, and keeps historical versions `null`.
        let doc_without_rev = json!({
            "title": "Design Doc",
            "body": "Current v3 body",
        });
        let fallback_versions = project_artifact_versions(&doc_without_rev, 3, reviewed);
        assert_eq!(fallback_versions.len(), 3);
        assert!(fallback_versions[0]["body"].is_null());
        assert!(fallback_versions[1]["body"].is_null());
        assert_eq!(fallback_versions[2]["body"], json!("Current v3 body"));
    }

    #[test]
    fn attach_visible_change_evidence_filters_to_source_changes_and_preserves_order() {
        let m1 = Uuid::new_v4();
        let m2 = Uuid::new_v4();
        let m3 = Uuid::new_v4();
        let mut media = vec![
            json!({"id": m1, "caption": "Before"}),
            json!({"id": m2, "caption": "After"}),
            json!({"id": m3, "caption": "Unlinked"}),
        ];
        let evidence = vec![
            (m1, "chg-visible-1".to_string(), Some("aaa111".to_string())),
            (
                m1,
                "chg-hidden-foreign".to_string(),
                Some("bbb222".to_string()),
            ),
            (m1, "chg-visible-2".to_string(), None),
            (
                m2,
                "chg-hidden-foreign".to_string(),
                Some("ccc333".to_string()),
            ),
        ];
        let team_work = json!({
            "sourceChanges": [
                {"id": "chg-visible-1", "state": "merged"},
                {"id": "chg-visible-2", "state": "pending"},
            ]
        });

        attach_visible_change_evidence(&mut media, &evidence, &team_work);

        assert_eq!(
            media[0]["changes"],
            json!([
                {"changeId": "chg-visible-1", "headSha": "aaa111"},
                {"changeId": "chg-visible-2", "headSha": null},
            ])
        );
        assert!(media[1].get("changes").is_none());
        assert!(media[2].get("changes").is_none());

        // When viewer lacks source_access (sourceChanges absent/empty), nothing is attached.
        let mut restricted_media = vec![json!({"id": m1, "caption": "Before"})];
        attach_visible_change_evidence(&mut restricted_media, &evidence, &json!({}));
        assert!(restricted_media[0].get("changes").is_none());
    }
}
