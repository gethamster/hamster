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
        let Some(proj) = project else {
            return Ok(false);
        };
        if Some(proj) == ctx.project_id {
            return Ok(false);
        }
        if self.allowed.is_none() {
            self.allowed = Some(AllowedProjects::load_in_conn(conn, state, ctx).await?);
        }
        let allowed = self.allowed.as_ref().expect("allowed projects loaded");
        if !allowed.contains(proj) {
            return Ok(false);
        }
        if allowed.fallback() && Some(proj) != allowed.home() {
            let permitted =
                permitted_by_all_active_members(&mut *conn, ctx.organization_id, &[id], "read")
                    .await?;
            if !permitted.contains(&id) {
                return Ok(false);
            }
        }
        let (proj_state, proj_ctx) = match self.states.entry(proj) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert((
                allowed.state_for(state, proj)?,
                allowed.context_for(ctx, proj)?,
            )),
        };
        knowledge::valid_source(proj_state, conn, proj_ctx, id).await
    }

    /// Whether [`Self::valid_source`] says yes for every one of `ids`.
    ///
    /// Callers hold the organization's row, which every guarded change waits for, so the
    /// sources derived from no other are checked together. A derived source, and one the
    /// caller's own scope does not show, is checked alone.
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
        let accessible = knowledge::accessible_among(state, conn, ctx, &plain).await?;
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
    let Some(entries) = snapshot.as_array().filter(|entries| entries.len() <= 250) else {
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
    let Some(entries) = snapshot.as_array().filter(|entries| entries.len() <= 250) else {
        return Ok(false);
    };
    let mut scope = SourceScope::new();
    for entry in entries {
        let Some(id) = entry["sourceId"].as_str().and_then(|id| id.parse().ok()) else {
            return Ok(false);
        };
        if !scope.valid_source(state, tx, context, id).await? {
            return Ok(false);
        }
    }
    Ok(true)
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
    if ids.len() > 250 {
        return Err(AppError::Invalid(
            "Narrow the continuation source context.".into(),
        ));
    }
    let mut scope = SourceScope::new();
    let mut drifted = false;
    let mut result = vec![];
    for id in ids {
        let source = sqlx::query("SELECT version,org_id FROM resources WHERE id=$1 FOR SHARE")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(source) = source else { continue };
        if source.get::<Uuid, _>("org_id") != context.organization_id
            || !scope.valid_source(state, conn, context, id).await?
        {
            return Err(AppError::Forbidden);
        }
        let current_version: i64 = source.get("version");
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
