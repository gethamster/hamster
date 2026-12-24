//! Durable source ceilings survive browser closes and permission changes.
use super::{ExecutionContext, knowledge};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
mod retained;

/// Most records in one result. A conversation has no limit of its own: see [`capture`].
const SOURCE_LIMIT: usize = 250;

/// Record IDs a result names, the way a context source is captured from it.
pub(crate) fn references(value: &Value, ids: &mut std::collections::BTreeSet<Uuid>) {
    match value {
        Value::Array(items) => {
            for item in items {
                references(item, ids)
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                if [
                    "id",
                    "documentId",
                    "resourceId",
                    "sourceId",
                    "sourceResourceId",
                    "threadId",
                    "targetId",
                ]
                .contains(&key.as_str())
                    && let Some(id) = value.as_str().and_then(|s| s.parse().ok())
                {
                    ids.insert(id);
                }
                references(value, ids);
            }
        }
        _ => {}
    }
}

pub async fn capture(
    state: &AppState,
    context: &ExecutionContext,
    result: &Value,
) -> AppResult<()> {
    let Some(conversation) = context.conversation_id else {
        return Ok(());
    };
    let mut ids = std::collections::BTreeSet::new();
    references(result, &mut ids);
    if ids.len() > SOURCE_LIMIT {
        return Err(AppError::Invalid(format!(
            "This result cites {} records. One call can cite at most {SOURCE_LIMIT}. Ask for fewer records, for example one document, a smaller page or a narrower search.",
            ids.len()
        )));
    }
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let delegated = delegated_contexts(state, context, &ids).await?;
    let mut tx = state.pool.begin().await?;
    // One read of every cited record and one batched access check per person for the plain
    // ones; only knowledge records walk their provenance one at a time. Checking each record
    // alone re-proved a linked admin grant per record: seconds per call for a member whose
    // role another admin granted (Foundry, 2026-11-30).
    let rows = sqlx::query("SELECT r.id,r.org_id,r.version,EXISTS(SELECT 1 FROM intelligence_records k WHERE k.resource_id=r.id) AS derived FROM resources r WHERE r.id=ANY($1)")
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
    if rows
        .iter()
        .any(|row| row.get::<Uuid, _>("org_id") != context.organization_id)
    {
        return Err(AppError::Forbidden);
    }
    let plain: Vec<Uuid> = rows
        .iter()
        .filter(|row| !row.get::<bool, _>("derived"))
        .map(|row| row.get("id"))
        .collect();
    if !all_accessible(state, &mut tx, context, &plain, &delegated).await? {
        return Err(AppError::Forbidden);
    }
    for row in &rows {
        let resource: Uuid = row.get("id");
        if row.get::<bool, _>("derived")
            && !knowledge::source_visible(state, &mut tx, context, resource).await?
        {
            let Some(scoped) = delegated.get(&resource) else {
                return Err(AppError::Forbidden);
            };
            let (routed, ctx) = scoped.as_ref();
            if !knowledge::source_visible(routed, &mut tx, ctx, resource).await? {
                return Err(AppError::Forbidden);
            }
        }
    }
    // The conversation keeps every record it has read, however many: `revalidate` checks each
    // one again on every call, so a person who loses access to an old record loses the
    // conversation that quotes it. Forgetting the oldest would drop that check, and refusing
    // the call left a long conversation with no working tool.
    let (recorded, versions): (Vec<Uuid>, Vec<i64>) = rows
        .iter()
        .map(|row| (row.get::<Uuid, _>("id"), row.get::<i64, _>("version")))
        .unzip();
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) SELECT $1,$2,s.id,s.version,$5,$6 FROM unnest($3::uuid[],$4::bigint[]) AS s(id,version) ON CONFLICT(conversation_id,source_id) DO UPDATE SET source_version=excluded.source_version,actor_id=excluded.actor_id,policy_revision=excluded.policy_revision,observed_at=now()")
        .bind(context.organization_id)
        .bind(conversation)
        .bind(&recorded)
        .bind(&versions)
        .bind(context.actor_id)
        .bind(context.policy_revision)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Whether everything the conversation has read may still be shown. Nothing it returned before
/// goes out until this succeeds.
pub async fn revalidate(state: &AppState, context: &ExecutionContext) -> AppResult<()> {
    let Some(conversation) = context.conversation_id else {
        return Ok(());
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT source_id FROM intelligence_context_sources WHERE conversation_id=$1 AND org_id=$2",
    )
    .bind(conversation)
    .bind(context.organization_id)
    .fetch_all(&state.pool)
    .await?;
    if ids.is_empty() {
        let mut tx = state.pool.begin().await?;
        super::research::revalidate(state, &mut tx, context, conversation).await?;
        tx.commit().await?;
        return Ok(());
    }
    let ordinary = retained::ordinary(state, context).await?;
    let delegated = delegated_contexts(state, context, &ids).await?;
    let mut tx = state.pool.begin().await?;
    let readable = all_readable(state, &mut tx, context, ids, ordinary, &delegated).await?;
    // Last, because it holds the organization's row until the commit, and every guarded change
    // of the organization waits meanwhile. It also refuses when an access rule changed since
    // `context` was built, so also while the records above were read; the caller then tries
    // again under the current rules, which is why its answer comes first.
    super::research::revalidate(state, &mut tx, context, conversation).await?;
    tx.commit().await?;
    if readable {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

/// Whether the conversation may still show every one of `ids`, asked for all of them together:
/// one metadata lookup, then one access check for the records with nothing behind them and one
/// for the others with every step behind them.
async fn all_readable(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    ids: Vec<Uuid>,
    ordinary: bool,
    delegated: &DelegatedContexts,
) -> AppResult<bool> {
    let rows = sqlx::query(
        "SELECT r.id,k.resource_id IS NOT NULL AS knowledge,(k.source_resource_id IS NOT NULL OR k.supersedes_id IS NOT NULL) AS has_ancestry,COALESCE(k.tombstoned_at IS NOT NULL,false) AS deleted,EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AS superseded FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=ANY($1) AND r.org_id=$2",
    )
    .bind(&ids)
    .bind(context.organization_id)
    .fetch_all(&mut *tx)
    .await?;
    let meta: std::collections::HashMap<Uuid, (bool, bool, bool, bool)> = rows
        .into_iter()
        .map(|row| {
            (
                row.get::<Uuid, _>("id"),
                (
                    row.get::<bool, _>("knowledge"),
                    row.get::<bool, _>("has_ancestry"),
                    row.get::<bool, _>("deleted"),
                    row.get::<bool, _>("superseded"),
                ),
            )
        })
        .collect();
    let mut plain = Vec::with_capacity(ids.len());
    let mut derived = Vec::new();
    for resource in ids {
        if ordinary {
            let Some(&(_, has_ancestry, deleted, superseded)) = meta.get(&resource) else {
                return Ok(false);
            };
            if deleted || superseded {
                return Ok(false);
            }
            if has_ancestry {
                derived.push(resource);
            } else {
                plain.push(resource);
            }
        } else if meta
            .get(&resource)
            .is_some_and(|&(knowledge, _, _, _)| knowledge)
        {
            derived.push(resource);
        } else {
            plain.push(resource);
        }
    }
    if !all_accessible(state, tx, context, &plain, delegated).await? {
        return Ok(false);
    }
    let readable = derived_readable(state, tx, context, &derived, ordinary).await?;
    // Those of another project, with the view that may read them there.
    let mut routed = std::collections::HashMap::new();
    for resource in derived.into_iter().filter(|id| !readable.contains(id)) {
        let Some(scoped) = delegated.get(&resource) else {
            return Ok(false);
        };
        routed
            .entry(std::sync::Arc::as_ptr(scoped) as usize)
            .or_insert_with(|| (scoped, Vec::new()))
            .1
            .push(resource);
    }
    for (scoped, group) in routed.into_values() {
        let (state, context) = scoped.as_ref();
        let readable = derived_readable(state, tx, context, &group, ordinary).await?;
        if !group.iter().all(|id| readable.contains(id)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Those of `derived` that may still be shown, given what they were derived from.
async fn derived_readable(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    derived: &[Uuid],
    ordinary: bool,
) -> AppResult<std::collections::HashSet<Uuid>> {
    if derived.is_empty() {
        Ok(std::collections::HashSet::new())
    } else if ordinary {
        retained::readable_among(state, tx, context, derived).await
    } else {
        knowledge::source_visible_among(state, tx, context, derived).await
    }
}

type DelegatedContexts =
    std::collections::HashMap<Uuid, std::sync::Arc<(AppState, ExecutionContext)>>;

// Resolve live delivery scopes before opening the source transaction: grant refresh and
// audience checks acquire their own connections. Source checks below use only that transaction.
// The prepared authorization views still enforce live grants and permissions on each query.
async fn delegated_contexts(
    state: &AppState,
    context: &ExecutionContext,
    resources: &[Uuid],
) -> AppResult<DelegatedContexts> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT source.id,source.project_id FROM resources source \
         JOIN resources thread ON thread.project_id=source.project_id AND thread.org_id=source.org_id \
         JOIN team_delegations d ON d.thread_id=thread.id \
         WHERE source.id=ANY($1) AND source.org_id=$2 AND d.conversation_id=$3 \
         AND source.project_id IS DISTINCT FROM $4"
    ).bind(resources).bind(context.organization_id).bind(context.conversation_id).bind(context.project_id)
        .fetch_all(&state.pool).await?;
    let mut projects = std::collections::BTreeMap::<Uuid, Vec<Uuid>>::new();
    for (resource, project) in rows {
        projects.entry(project).or_default().push(resource);
    }
    let mut scopes = DelegatedContexts::new();
    for resources in projects.values() {
        let scoped =
            match crate::team_work::delegated_source_context(state, context, resources[0]).await {
                Ok(scoped) => std::sync::Arc::new(scoped),
                Err(AppError::Forbidden | AppError::NotFound | AppError::Unauthorized) => continue,
                Err(error) => return Err(error),
            };
        for resource in resources {
            scopes.insert(*resource, scoped.clone());
        }
    }
    // Also widen cited resources in other projects that belong to `AllowedProjects` for this
    // conversation (e.g. hits returned by `projects.search` or `projects.read` under a Slack grant).
    let remaining: Vec<Uuid> = resources
        .iter()
        .copied()
        .filter(|id| !scopes.contains_key(id))
        .collect();
    if !remaining.is_empty() {
        let cross_rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT id, project_id FROM resources \
             WHERE id = ANY($1) AND org_id = $2 \
               AND project_id IS NOT NULL \
               AND project_id IS DISTINCT FROM $3",
        )
        .bind(&remaining)
        .bind(context.organization_id)
        .bind(context.project_id)
        .fetch_all(&state.pool)
        .await?;
        if !cross_rows.is_empty() {
            let allowed = super::projects::AllowedProjects::load(state, context).await?;
            let mut by_project = std::collections::BTreeMap::<Uuid, Vec<Uuid>>::new();
            for (resource, project) in cross_rows {
                if allowed.contains(project) {
                    by_project.entry(project).or_default().push(resource);
                }
            }
            for (project, project_resources) in by_project {
                let Ok(proj_state) = allowed.state_for(state, project) else {
                    continue;
                };
                let Ok(proj_ctx) = allowed.context_for(context, project) else {
                    continue;
                };
                let scoped = std::sync::Arc::new((proj_state, proj_ctx));
                for resource in project_resources {
                    scopes.insert(resource, scoped.clone());
                }
            }
        }
    }
    Ok(scopes)
}

async fn all_accessible(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    resources: &[Uuid],
    delegated: &DelegatedContexts,
) -> AppResult<bool> {
    if knowledge::all_accessible(state, tx, context, resources).await? {
        return Ok(true);
    }
    let rows: Vec<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id,project_id FROM resources WHERE id=ANY($1) AND org_id=$2")
            .bind(resources)
            .bind(context.organization_id)
            .fetch_all(&mut *tx)
            .await?;
    if rows.len() != resources.len() {
        return Ok(false);
    }
    let mut projects = std::collections::BTreeMap::<Option<Uuid>, Vec<Uuid>>::new();
    for (id, project) in rows {
        projects.entry(project).or_default().push(id);
    }
    for resources in projects.values() {
        if knowledge::all_accessible(state, tx, context, resources).await? {
            continue;
        }
        let Some(scoped) = delegated.get(&resources[0]) else {
            return Ok(false);
        };
        let (routed, ctx) = scoped.as_ref();
        if !knowledge::all_accessible(routed, tx, ctx, resources).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub async fn revalidate_conversation(
    state: &AppState,
    actor: Uuid,
    conversation: Uuid,
) -> AppResult<()> {
    let row =
        sqlx::query("SELECT org_id,thread_id,project_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let mut context =
        super::browser_context(state, actor, row.get("org_id"), row.get("thread_id")).await?;
    context.conversation_id = Some(conversation);
    context.project_id = context.project_id.or(row.get("project_id"));
    revalidate(state, &context).await
}

#[cfg(test)]
mod retained_smoke;
