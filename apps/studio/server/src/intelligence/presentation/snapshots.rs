//! Frozen source ceilings reused by decisions and native input callbacks.
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::{
        ExecutionContext, knowledge,
        projects::{AllowedProjects, permitted_by_all_active_members},
    },
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use uuid::Uuid;

/// Outcome of capturing a source snapshot against already-observed conversation versions.
pub(in crate::intelligence) enum CapturedSnapshot {
    /// Every cited resource still matches its observed version (or was not yet observed).
    Current(Value),
    /// At least one already-observed resource's version advanced mid-run; the snapshot retains
    /// the observed versions (never stamping unseen newer versions).
    Drifted(Value),
}

/// Lazy cross-project source validator that stays strictly on the caller's open connection so
/// callers holding `FOR SHARE` / `FOR UPDATE` locks never acquire a second pool connection.
pub(super) struct SourceScope {
    allowed: Option<AllowedProjects>,
    states: BTreeMap<Uuid, (AppState, ExecutionContext)>,
}

impl SourceScope {
    pub(super) fn new() -> Self {
        Self {
            allowed: None,
            states: BTreeMap::new(),
        }
    }

    pub(super) async fn valid_source(
        &mut self,
        state: &AppState,
        conn: &mut PgConnection,
        ctx: &ExecutionContext,
        id: Uuid,
    ) -> AppResult<bool> {
        if knowledge::valid_source(state, conn, ctx, id).await? {
            return Ok(true);
        }
        if state.authz.external_grant_id().is_none() {
            return Ok(false);
        }
        let project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1 AND org_id=$2")
                .bind(id)
                .bind(ctx.organization_id)
                .fetch_optional(&mut *conn)
                .await?
                .flatten();
        let Some((routed, scoped)) = self.routed(state, conn, ctx, project, &[id]).await? else {
            return Ok(false);
        };
        knowledge::valid_source(routed, conn, scoped, id).await
    }

    /// The view that may read `ids`, sources of `project`, when that is another project the
    /// conversation is allowed; `None` when it may not.
    async fn routed(
        &mut self,
        state: &AppState,
        conn: &mut PgConnection,
        ctx: &ExecutionContext,
        project: Option<Uuid>,
        ids: &[Uuid],
    ) -> AppResult<Option<&(AppState, ExecutionContext)>> {
        let Some(proj) = project else {
            return Ok(None);
        };
        if state.authz.external_grant_id().is_none() || Some(proj) == ctx.project_id {
            return Ok(None);
        }
        if self.allowed.is_none() {
            self.allowed = Some(AllowedProjects::load_in_conn(conn, state, ctx).await?);
        }
        let allowed = self.allowed.as_ref().expect("allowed projects loaded");
        if !allowed.contains(proj) {
            return Ok(None);
        }
        if allowed.fallback() && Some(proj) != allowed.home() {
            let permitted =
                permitted_by_all_active_members(&mut *conn, ctx.organization_id, ids, "read")
                    .await?;
            if !ids.iter().all(|id| permitted.contains(id)) {
                return Ok(None);
            }
        }
        Ok(Some(match self.states.entry(proj) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert((
                allowed.state_for(state, proj)?,
                allowed.context_for(ctx, proj)?,
            )),
        }))
    }

    /// Whether [`Self::valid_source`] says yes for every one of `ids`.
    ///
    /// The sources derived from no other are checked together, those of another project with
    /// that project's view, so a long conversation costs about as much as a short one. A
    /// derived source, and one that is not shown together with the others, is checked alone. A
    /// caller that decides on the answer holds the organization's row, which every change of
    /// access waits for.
    pub(super) async fn valid_sources(
        &mut self,
        state: &AppState,
        conn: &mut PgConnection,
        ctx: &ExecutionContext,
        ids: &[Uuid],
    ) -> AppResult<bool> {
        let derived: HashSet<Uuid> = sqlx::query_scalar(
            "SELECT resource_id FROM intelligence_records WHERE resource_id=ANY($1)",
        )
        .bind(ids)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .collect();
        let plain: Vec<Uuid> = ids
            .iter()
            .copied()
            .filter(|id| !derived.contains(id))
            .collect();
        let mut accessible = knowledge::accessible_among(state, conn, ctx, &plain).await?;
        if accessible.len() < plain.len() && state.authz.external_grant_id().is_some() {
            let elsewhere: Vec<Uuid> = plain
                .into_iter()
                .filter(|id| !accessible.contains(id))
                .collect();
            let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
                "SELECT id,project_id FROM resources WHERE id=ANY($1) AND org_id=$2",
            )
            .bind(&elsewhere)
            .bind(ctx.organization_id)
            .fetch_all(&mut *conn)
            .await?;
            let mut projects = BTreeMap::<Option<Uuid>, Vec<Uuid>>::new();
            for (id, project) in rows {
                projects.entry(project).or_default().push(id);
            }
            for (project, group) in projects {
                if let Some((routed, scoped)) =
                    self.routed(state, conn, ctx, project, &group).await?
                {
                    accessible
                        .extend(knowledge::accessible_among(routed, conn, scoped, &group).await?);
                }
            }
        }
        for &id in ids {
            if !accessible.contains(&id) && !self.valid_source(state, conn, ctx, id).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub(crate) async fn snapshot_valid(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    snapshot: &Value,
) -> AppResult<bool> {
    let Some(entries) = snapshot.as_array() else {
        return Ok(false);
    };
    let mut expected = Vec::with_capacity(entries.len());
    for entry in entries {
        let (Some(id), Some(version)) = (
            entry["sourceId"]
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok()),
            entry["sourceVersion"].as_i64(),
        ) else {
            return Ok(false);
        };
        expected.push((id, version));
    }
    let ids: Vec<Uuid> = expected.iter().map(|&(id, _)| id).collect();
    if !SourceScope::new()
        .valid_sources(state, conn, context, &ids)
        .await?
    {
        return Ok(false);
    }
    let current: HashMap<Uuid, i64> = sqlx::query_as(
        "SELECT id,version FROM resources WHERE id=ANY($1) AND org_id=$2 ORDER BY id FOR SHARE",
    )
    .bind(&ids)
    .bind(context.organization_id)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    Ok(expected
        .iter()
        .all(|(id, version)| current.get(id) == Some(version)))
}

pub(crate) async fn snapshot_readable(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    context: &ExecutionContext,
    snapshot: &Value,
) -> AppResult<bool> {
    let Some(entries) = snapshot.as_array() else {
        return Ok(false);
    };
    let ids: Option<Vec<Uuid>> = entries
        .iter()
        .map(|entry| entry["sourceId"].as_str()?.parse().ok())
        .collect();
    let Some(ids) = ids else {
        return Ok(false);
    };
    SourceScope::new()
        .valid_sources(state, tx, context, &ids)
        .await
}

/// Freeze source identities from the invocation and its already-observed conversation ceiling,
/// distinguishing mid-run version drift from authorization failure while never stamping an
/// unseen newer version.
pub(super) async fn capture_source_snapshot_checked(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    arguments: &Value,
) -> AppResult<CapturedSnapshot> {
    let mut ids = BTreeSet::new();
    source_ids(arguments, &mut ids);
    let mut expected = BTreeMap::new();
    if let Some(conversation) = context.conversation_id {
        let known=sqlx::query("SELECT source_id,source_version FROM intelligence_context_sources WHERE org_id=$1 AND conversation_id=$2").bind(context.organization_id).bind(conversation).fetch_all(&mut *conn).await?;
        for row in known {
            let id: Uuid = row.get("source_id");
            ids.insert(id);
            expected.insert(id, row.get::<i64, _>("source_version"));
        }
    }
    // Hold every source before checking it, in one order, so that none changes in between.
    let held: Vec<(Uuid, i64, Uuid)> = sqlx::query_as(
        "SELECT id,version,org_id FROM resources WHERE id=ANY($1) ORDER BY id FOR SHARE",
    )
    .bind(ids.into_iter().collect::<Vec<Uuid>>())
    .fetch_all(&mut *conn)
    .await?;
    let sources: Vec<Uuid> = held.iter().map(|&(id, _, _)| id).collect();
    if held
        .iter()
        .any(|&(_, _, organization)| organization != context.organization_id)
        || !SourceScope::new()
            .valid_sources(state, conn, context, &sources)
            .await?
    {
        return Err(AppError::Forbidden);
    }
    let mut drifted = false;
    let mut result = vec![];
    for (id, current_version, _) in held {
        let recorded_version = match expected.get(&id) {
            Some(&observed) if observed != current_version => {
                drifted = true;
                observed
            }
            _ => current_version,
        };
        result.push(json!({"sourceId":id,"sourceVersion":recorded_version}));
    }
    let snapshot = json!(result);
    Ok(if drifted {
        CapturedSnapshot::Drifted(snapshot)
    } else {
        CapturedSnapshot::Current(snapshot)
    })
}

/// Freeze source identities from the invocation and its already-observed conversation ceiling.
pub(crate) async fn capture_source_snapshot(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    arguments: &Value,
) -> AppResult<Value> {
    match capture_source_snapshot_checked(state, conn, context, arguments).await? {
        CapturedSnapshot::Current(snapshot) => Ok(snapshot),
        CapturedSnapshot::Drifted(_) => Err(AppError::Forbidden),
    }
}

fn source_ids(value: &Value, ids: &mut BTreeSet<Uuid>) {
    match value {
        Value::Array(values) => {
            for value in values {
                source_ids(value, ids);
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                if [
                    "sourceId",
                    "sourceResourceId",
                    "resourceId",
                    "documentId",
                    "targetId",
                    "threadId",
                    "id",
                ]
                .contains(&key.as_str())
                    && let Some(id) = value.as_str().and_then(|id| id.parse().ok())
                {
                    ids.insert(id);
                }
                source_ids(value, ids);
            }
        }
        _ => {}
    }
}
