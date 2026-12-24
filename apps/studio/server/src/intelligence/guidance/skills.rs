use super::super::{ExecutionContext, knowledge as store};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use std::collections::HashSet;
use uuid::Uuid;

/// Chief is the one agent that loads skills. A skill row still names it, as every row did
/// when skills could name other agents.
const CHIEF: &str = "chief";
/// The most skills one list returns.
const MOST: usize = 20;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SkillPut {
    operation_id: String,
    id: Option<Uuid>,
    parent_id: Option<Uuid>,
    name: String,
    title: String,
    description: String,
    markdown: String,
    /// An agent of an earlier release still sends the roles a skill was for. They are
    /// read and not used.
    #[serde(default)]
    roles: Vec<String>,
    enabled: bool,
    expected_version: Option<i64>,
}
fn validate(input: &SkillPut) -> AppResult<()> {
    let bytes = input.name.as_bytes();
    if !(2..=64).contains(&bytes.len())
        || !bytes[0].is_ascii_lowercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        || input.roles.len() > 7
        || input.roles.iter().any(|role| role.len() > 64)
    {
        return Err(AppError::Invalid(
            "Use a skill name of 2 to 64 lowercase letters, digits and hyphens.".into(),
        ));
    }
    for (text, max) in [
        (&input.title, 240),
        (&input.description, 1000),
        (&input.markdown, 32000),
    ] {
        if text.trim().is_empty() || text.chars().count() > max || text.contains('\0') {
            return Err(AppError::Invalid(
                "Skill title, description and instructions must be bounded text.".into(),
            ));
        }
    }
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    Ok(())
}
async fn projection(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    revision: Option<i64>,
) -> AppResult<Value> {
    let row=sqlx::query("SELECT r.id,r.parent_id,r.version,s.name,s.disabled_at,v.revision,v.title,v.description,v.markdown,v.roles,v.enabled,v.source_refs,v.source_policy_revision,v.authored_by,v.created_at FROM resources r JOIN intelligence_skills s ON s.resource_id=r.id JOIN intelligence_skill_revisions v ON v.skill_id=s.resource_id AND v.revision=coalesce($2,s.current_revision) WHERE r.id=$1").bind(id).bind(revision).fetch_optional(&mut **tx).await?.ok_or(AppError::NotFound)?;
    Ok(projected(&row))
}
/// The current revision of each of `ids`, in their order.
async fn projections(tx: &mut Transaction<'_, Postgres>, ids: &[Uuid]) -> AppResult<Vec<Value>> {
    let rows=sqlx::query("SELECT r.id,r.parent_id,r.version,s.name,s.disabled_at,v.revision,v.title,v.description,v.markdown,v.roles,v.enabled,v.source_refs,v.source_policy_revision,v.authored_by,v.created_at FROM unnest($1::uuid[]) WITH ORDINALITY wanted(id,place) JOIN resources r ON r.id=wanted.id JOIN intelligence_skills s ON s.resource_id=r.id JOIN intelligence_skill_revisions v ON v.skill_id=s.resource_id AND v.revision=s.current_revision ORDER BY wanted.place").bind(ids).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(projected).collect())
}
fn projected(row: &sqlx::postgres::PgRow) -> Value {
    json!({"id":row.get::<Uuid,_>("id"),"parentId":row.get::<Option<Uuid>,_>("parent_id"),"version":row.get::<i64,_>("version"),"revision":row.get::<i64,_>("revision"),"name":row.get::<String,_>("name"),"title":row.get::<String,_>("title"),"description":row.get::<String,_>("description"),"markdown":row.get::<String,_>("markdown"),"roles":row.get::<Vec<String>,_>("roles"),"enabled":row.get::<bool,_>("enabled")&&row.get::<Option<chrono::DateTime<chrono::Utc>>,_>("disabled_at").is_none(),"authoredBy":row.get::<Uuid,_>("authored_by"),"createdAt":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),"kind":"skill","sources":row.get::<Value,_>("source_refs"),"sourcePolicyRevision":row.get::<i64,_>("source_policy_revision")})
}
async fn source_ceiling(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    destination: Uuid,
) -> AppResult<()> {
    if let Some(conversation) = ctx.conversation_id {
        let sources:Vec<Uuid>=sqlx::query_scalar("SELECT source_id FROM intelligence_context_sources WHERE conversation_id=$1 AND org_id=$2").bind(conversation).bind(ctx.organization_id).fetch_all(&mut **tx).await?;
        for source in sources {
            if !store::valid_source(state, tx, ctx, source).await? {
                return Err(AppError::Forbidden);
            }
            state
                .authz
                .ensure_audience_subset_in_tx(tx, ctx.organization_id, source, destination)
                .await?;
        }
    }
    Ok(())
}
async fn validate_sources(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    sources: &Value,
    destination: Option<Uuid>,
) -> AppResult<()> {
    let mut queue = Vec::new();
    for source in sources.as_array().ok_or(AppError::Forbidden)? {
        queue.push((
            store::id(source, "sourceId")?,
            source["sourceVersion"]
                .as_i64()
                .ok_or(AppError::Forbidden)?,
            Vec::<Uuid>::new(),
        ));
    }
    // The bound is on provenance walked, not on how much the conversation has read.
    let most = 250 + queue.len();
    let mut checked = std::collections::BTreeMap::<Uuid, i64>::new();
    while let Some((id, version, mut path)) = queue.pop() {
        if path.len() >= 16 || path.contains(&id) || checked.len() > most {
            return Err(AppError::Forbidden);
        }
        if let Some(previous) = checked.get(&id) {
            if *previous != version {
                return Err(AppError::Forbidden);
            }
            continue;
        }
        if !store::valid_source(state, tx, ctx, id).await? {
            return Err(AppError::Forbidden);
        }
        let row = sqlx::query("SELECT version,kind FROM resources WHERE id=$1 AND org_id=$2")
            .bind(id)
            .bind(ctx.organization_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(AppError::Forbidden)?;
        if row.get::<i64, _>("version") != version {
            return Err(AppError::Conflict(
                "A skill source changed; read it again before using this revision.".into(),
            ));
        }
        if let Some(destination) = destination {
            state
                .authz
                .ensure_audience_subset_in_tx(tx, ctx.organization_id, id, destination)
                .await?;
        }
        checked.insert(id, version);
        path.push(id);
        if row.get::<String, _>("kind") == "skill" {
            let referenced = projection(tx, id, None).await?;
            for source in referenced["sources"]
                .as_array()
                .ok_or(AppError::Forbidden)?
            {
                queue.push((
                    store::id(source, "sourceId")?,
                    source["sourceVersion"]
                        .as_i64()
                        .ok_or(AppError::Forbidden)?,
                    path.clone(),
                ));
            }
        }
    }
    Ok(())
}

pub(super) async fn put(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let input: SkillPut = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Provide an instructions-only skill definition.".into()))?;
    validate(&input)?;
    if input.id.is_some() && input.expected_version.is_none() {
        return Err(AppError::Invalid(
            "Read the current skill version before revising it.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    store::guard(
        state,
        &mut tx,
        ctx,
        ctx.organization_id,
        "manage_org",
        false,
    )
    .await?;
    let parent = if let Some(id) = input.id {
        let parent:Option<Uuid>=sqlx::query_scalar("SELECT r.parent_id FROM resources r JOIN intelligence_skills s ON s.resource_id=r.id WHERE r.id=$1 AND r.org_id=$2").bind(id).bind(ctx.organization_id).fetch_optional(&mut *tx).await?.flatten();
        parent.ok_or(AppError::NotFound)?
    } else {
        input.parent_id.unwrap_or(ctx.organization_id)
    };
    if let Some(id) = input.id {
        store::guard(state, &mut tx, ctx, id, "edit", true).await?;
    } else {
        store::guard(state, &mut tx, ctx, parent, "create", true).await?;
    }
    source_ceiling(state, &mut tx, ctx, input.id.unwrap_or(parent)).await?;
    let mut source_refs = std::collections::BTreeMap::<Uuid, i64>::new();
    if let Some(id) = input.id {
        let previous = projection(&mut tx, id, None).await?;
        for source in previous["sources"].as_array().into_iter().flatten() {
            source_refs.insert(
                store::id(source, "sourceId")?,
                source["sourceVersion"]
                    .as_i64()
                    .ok_or(AppError::Forbidden)?,
            );
        }
    }
    if let Some(conversation) = ctx.conversation_id {
        let rows=sqlx::query("SELECT source_id,source_version FROM intelligence_context_sources WHERE conversation_id=$1 AND org_id=$2").bind(conversation).bind(ctx.organization_id).fetch_all(&mut *tx).await?;
        for row in rows {
            let source: Uuid = row.get("source_id");
            if Some(source) != input.id {
                source_refs.insert(source, row.get("source_version"));
            }
        }
    }
    let source_refs: Value = json!(
        source_refs
            .into_iter()
            .map(|(id, version)| json!({"sourceId":id,"sourceVersion":version}))
            .collect::<Vec<_>>()
    );
    validate_sources(
        state,
        &mut tx,
        ctx,
        &source_refs,
        Some(input.id.unwrap_or(parent)),
    )
    .await?;
    if let Some(replay) = store::receipt(&mut tx, ctx, "guidance.put", &args).await? {
        store::guard(state, &mut tx, ctx, store::id(&replay, "id")?, "read", true).await?;
        validate_sources(
            state,
            &mut tx,
            ctx,
            &replay["sources"],
            Some(input.id.unwrap_or(parent)),
        )
        .await?;
        tx.commit().await?;
        return Ok(replay);
    }
    let id = input.id.unwrap_or_else(Uuid::new_v4);
    let revision = if input.id.is_some() {
        store::expected(&mut tx, id, &args).await?;
        let old_name: String = sqlx::query_scalar(
            "SELECT name FROM intelligence_skills WHERE resource_id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if old_name != input.name {
            return Err(AppError::Invalid(
                "A skill's stable name cannot change; create another skill instead.".into(),
            ));
        }
        sqlx::query_scalar::<_,i64>("UPDATE intelligence_skills SET current_revision=current_revision+1,disabled_at=NULL WHERE resource_id=$1 RETURNING current_revision").bind(id).fetch_one(&mut *tx).await?
    } else {
        let duplicate: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM intelligence_skills WHERE org_id=$1 AND name=$2)",
        )
        .bind(ctx.organization_id)
        .bind(&input.name)
        .fetch_one(&mut *tx)
        .await?;
        if duplicate {
            return Err(AppError::Conflict("That skill name already exists.".into()));
        }
        let project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1 AND org_id=$2")
                .bind(parent)
                .bind(ctx.organization_id)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'skill',$5)").bind(id).bind(ctx.organization_id).bind(parent).bind(project).bind(ctx.actor_id).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, ctx.organization_id, id, ctx.actor_id)
            .await?;
        sqlx::query("INSERT INTO intelligence_skills(resource_id,org_id,name) VALUES($1,$2,$3)")
            .bind(id)
            .bind(ctx.organization_id)
            .bind(&input.name)
            .execute(&mut *tx)
            .await?;
        1
    };
    let source_policy_revision: i64 =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(ctx.organization_id)
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query("INSERT INTO intelligence_skill_revisions(skill_id,revision,title,description,markdown,roles,enabled,source_refs,source_policy_revision,authored_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)").bind(id).bind(revision).bind(&input.title).bind(&input.description).bind(&input.markdown).bind(vec![CHIEF]).bind(input.enabled).bind(&source_refs).bind(source_policy_revision).bind(ctx.actor_id).execute(&mut *tx).await?;
    if input.id.is_some() {
        sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    // New owner grants intentionally advance this transaction's policy revision.
    // The organization lock remains held; evaluate output using the resulting ACL.
    if !store::accessible(state, &mut tx, ctx, id).await? {
        return Err(AppError::Forbidden);
    }
    let result = projection(&mut tx, id, None).await?;
    store::finish(&mut tx, ctx, "guidance.put", &args, id, &result).await?;
    tx.commit().await?;
    Ok(result)
}
pub(super) async fn get(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let id = store::id(&args, "id")?;
    let revision = args["revision"].as_i64();
    if revision.is_some_and(|v| v <= 0) {
        return Err(AppError::Invalid("Select a valid skill revision.".into()));
    }
    let mut tx = state.pool.begin().await?;
    // Only reads, so it shares the organization's row with other checks.
    let state = &state.sharing_revision();
    store::guard(state, &mut tx, ctx, id, "read", true).await?;
    let result = projection(&mut tx, id, revision).await?;
    validate_sources(state, &mut tx, ctx, &result["sources"], None).await?;
    tx.commit().await?;
    Ok(result)
}
pub(super) async fn list(
    state: &AppState,
    ctx: &ExecutionContext,
    package: bool,
    args: Value,
) -> AppResult<Value> {
    let execution = if package {
        Some(store::text(&args, "_executionId", 256)?)
    } else {
        None
    };
    let conversation = if package {
        Some(ctx.conversation_id.ok_or(AppError::Forbidden)?)
    } else {
        None
    };
    let mut tx = state.pool.begin().await?;
    // Everything is read before the organization's row is taken, so a turn that starts holds
    // nobody up while it reads. Nothing of it leaves before the check below has passed.
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT s.resource_id FROM intelligence_skills s JOIN intelligence_skill_revisions v ON v.skill_id=s.resource_id AND v.revision=s.current_revision WHERE s.org_id=$1 AND (NOT $2 OR(s.disabled_at IS NULL AND v.enabled AND $3=ANY(v.roles))) AND authz_permission_valid($1,$4,s.resource_id,'read',false,ARRAY[]::uuid[]) ORDER BY s.name LIMIT 100").bind(ctx.organization_id).bind(package).bind(CHIEF).bind(ctx.actor_id).fetch_all(&mut *tx).await?;
    let accessible = store::accessible_among(state, &mut tx, ctx, &ids).await?;
    let ids: Vec<Uuid> = ids
        .into_iter()
        .filter(|id| accessible.contains(id))
        .collect();
    let mut items = Vec::new();
    let mut budget = 64000usize;
    'skills: for some in ids.chunks(MOST) {
        for item in projections(&mut tx, some).await? {
            match validate_sources(state, &mut tx, ctx, &item["sources"], None).await {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound | AppError::Conflict(_)) => continue,
                Err(error) => return Err(error),
            }
            let length = item["markdown"].as_str().map_or(0, str::len)
                + item["description"].as_str().map_or(0, str::len);
            if length > budget {
                continue;
            }
            budget -= length;
            items.push(item);
            if items.len() == MOST {
                break 'skills;
            }
        }
    }
    let resource = ctx.resource_id.unwrap_or(ctx.organization_id);
    if let (Some(conversation), Some(execution)) = (conversation, execution.as_ref()) {
        store::guard(state, &mut tx, ctx, resource, "read", false).await?;
        let usable = pin(&mut tx, ctx, conversation, execution, &items).await?;
        items.retain(|item| store::id(item, "id").is_ok_and(|id| usable.contains(&id)));
    } else {
        store::guard_read(state, &mut tx, ctx, resource, false).await?;
    }
    tx.commit().await?;
    Ok(json!({"items":items,"instructionsOnly":true,"executionId":execution}))
}
/// Records the revisions `execution` works with, and returns the skills it may use: one that
/// was withdrawn since it was read, or whose source has changed, is neither recorded nor
/// returned. One statement, under the organization's row.
async fn pin(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    conversation: Uuid,
    execution: &str,
    items: &[Value],
) -> AppResult<HashSet<Uuid>> {
    let mut ids = Vec::with_capacity(items.len());
    let mut revisions = Vec::with_capacity(items.len());
    for item in items {
        ids.push(store::id(item, "id")?);
        revisions.push(item["revision"].as_i64().ok_or(AppError::NotFound)?);
    }
    let usable: Vec<Uuid> = sqlx::query_scalar(
        "WITH usable AS (SELECT s.resource_id AS id,read.revision \
         FROM unnest($5::uuid[],$6::bigint[]) read(id,revision) \
         JOIN intelligence_skills s ON s.resource_id=read.id AND s.org_id=$1 \
         JOIN intelligence_skill_revisions v ON v.skill_id=s.resource_id AND v.revision=s.current_revision \
         JOIN intelligence_skill_revisions used ON used.skill_id=s.resource_id AND used.revision=read.revision \
         WHERE s.disabled_at IS NULL AND v.enabled AND $8=ANY(v.roles) \
         AND NOT EXISTS(SELECT 1 FROM jsonb_array_elements(used.source_refs) source \
           LEFT JOIN resources r ON r.id=(source->>'sourceId')::uuid AND r.org_id=$1 \
           WHERE r.version IS DISTINCT FROM (source->>'sourceVersion')::bigint)), \
         saved AS (INSERT INTO intelligence_guidance_pins(org_id,conversation_id,execution_id,skill_id,revision,actor_id,policy_revision) \
           SELECT $1::uuid,$2::uuid,$3::text,usable.id,usable.revision,$4::uuid,$7::bigint FROM usable ON CONFLICT DO NOTHING) \
         SELECT id FROM usable",
    )
    .bind(ctx.organization_id)
    .bind(conversation)
    .bind(execution)
    .bind(ctx.actor_id)
    .bind(&ids)
    .bind(&revisions)
    .bind(ctx.policy_revision)
    .bind(CHIEF)
    .fetch_all(&mut **tx)
    .await?;
    Ok(usable.into_iter().collect())
}
pub(super) async fn disable(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let id = store::id(&args, "id")?;
    let mut tx = state.pool.begin().await?;
    store::guard(
        state,
        &mut tx,
        ctx,
        ctx.organization_id,
        "manage_org",
        false,
    )
    .await?;
    store::guard(state, &mut tx, ctx, id, "edit", true).await?;
    if let Some(replay) = store::receipt(&mut tx, ctx, "guidance.delete", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    store::expected(&mut tx, id, &args).await?;
    let rows=sqlx::query("UPDATE intelligence_skills SET disabled_at=coalesce(disabled_at,now()) WHERE resource_id=$1 AND org_id=$2").bind(id).bind(ctx.organization_id).execute(&mut *tx).await?.rows_affected();
    if rows != 1 {
        return Err(AppError::NotFound);
    }
    sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let result = json!({"id":id,"disabled":true});
    store::finish(&mut tx, ctx, "guidance.delete", &args, id, &result).await?;
    tx.commit().await?;
    Ok(result)
}
pub(super) async fn people(state: &AppState, ctx: &ExecutionContext) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    // A connected client's authority is project-scoped. Its directory must
    // use that same boundary, including which teammates it can discover.
    let resource = ctx.project_id.unwrap_or(ctx.organization_id);
    store::guard_read(state, &mut tx, ctx, resource, true).await?;
    let rows=sqlx::query("SELECT u.id,u.name,u.email FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 AND m.active AND u.active AND authz_member_valid($1,u.id) AND ($2::uuid IS NULL OR authz_permission_valid($1,u.id,$2,'read',false,ARRAY[]::uuid[])) ORDER BY u.name,u.id LIMIT 200").bind(ctx.organization_id).bind(ctx.project_id).fetch_all(&mut *tx).await?;
    let items:Vec<Value>=rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"email":r.get::<Option<String>,_>("email")})).collect();
    tx.commit().await?;
    Ok(json!({"items":items}))
}
#[cfg(test)]
#[path = "skill_list_smoke.rs"]
mod skill_list_smoke;
